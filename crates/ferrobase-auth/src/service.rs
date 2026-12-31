//! [`Auth`]: the one value of the auth service. [`Auth::open`] is its one constructor (decision P9): it checks the
//! master key against the database, loads the signing keys, makes the password hasher and the throttle, and fills the
//! ended-session set from `_sessions` (spec 9.4) before the server listens. It starts the three timers of a session
//! (spec 8, 10): the trim, the write of `last_used_at`, and the reload of the keys.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    net::IpAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError, RwLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use ferrobase_config::EnvValues;
use ferrobase_data::{Clock, Database, UserId};
use ferrobase_sync::{
    auth::{SessionKind, Sockets, UserTag},
    time::{Every, Timer},
};
use serde::Serialize;
use serde_json::json;

use crate::{
    AuthError, AuthResult,
    config_secrets::Secrets,
    events::{EventFields, Source, record_in},
    generations::GenerationMap,
    keys::SigningKeys,
    mail::{Mail, MailDraft, MailKind, Mailer},
    password::Hasher,
    secrets::MasterKey,
    settings::{AuthSettings, SignInWith},
    throttle::{Throttle, Throttles},
    trim::TimerReport,
};

/// The reports that the channel of the timers keeps for a slow receiver.
const REPORTS: usize = 64;

/// The time in which a failing mail template is reported one time for each kind.
const RENDER_FAULT_WINDOW_MS: i64 = 60_000;

/// What [`Auth::open`] takes.
pub struct AuthParts {
    /// The database, after `schema::install`.
    pub db: Arc<Database>,
    /// The data directory (the capture file of mail is there).
    pub data: PathBuf,
    /// The start-time settings.
    pub settings: AuthSettings,
    /// The master key.
    pub master: MasterKey,
    /// The clock and the waits.
    pub timer: Arc<dyn Timer>,
    /// Where mail goes.
    pub mailer: Arc<dyn Mailer>,
    /// The templates of the mail of auth: the defaults, with the files of the app over them.
    pub templates: Arc<ferrobase_mail::templates::Templates>,
    /// How an end reaches the sockets.
    pub sockets: Arc<dyn Sockets>,
    /// The keys of the secrets that this server reads (the secret keys of its registry).
    pub secret_keys: Vec<String>,
    /// The full keys of the `required` lists of the installed Rust packages: a new value of one takes effect at the next
    /// start only.
    pub restart_keys: BTreeSet<String>,
    /// The keys of `secret_keys` that hold a list of items, each with the function that gives the key of the host of an
    /// item: the env gives the items as one value split on `,`, and each `set` stores one item.
    pub repeat_keys: std::collections::BTreeMap<String, crate::config_secrets::ItemKey>,
    /// The `FERROBASE_` values: the service keeps those of `secret_keys` only.
    pub env: EnvValues,
    /// The wrapped tables of the Rust packages of the binary (ruling 5 of plan mail-1b): the key check of the open sees
    /// their sealed values, and a master key rotation seals them again.
    pub package_wrapped: Vec<crate::secrets::PackageWrapped>,
    /// Whether the limits of spec 14.2 count: [`Throttles::Held`] only for a start of `ferrobase test-server` that does not
    /// turn them on (plan test-e2e, Task 5c).
    pub throttles: Throttles,
}

/// Who does an operation (decision P5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// A signed-in user.
    User {
        /// The user.
        id: UserId,
        /// The session of the request, or the id of its API token when `api_token`.
        session: String,
        /// True for a superuser.
        superuser: bool,
        /// The role.
        role: String,
        /// True when the request came with an API token (spec 22): `session` is then the token's id.
        api_token: bool,
    },
    /// The CLI, through the control socket or with no server.
    Cli {
        /// The uid of the caller.
        uid: u32,
    },
    /// The server itself (a limit, a trim, a user change of another path).
    System,
    /// A Rust package (plan mail-1b, ruling 7): the actor text `package:<name>`. It passes the act `Disable` only
    /// ([`allow`](crate::manage::allow)).
    Package {
        /// The package name.
        name: String,
    },
}

impl Actor {
    /// The actor kind of the audit rows of an op of this actor (design 4.3): `cli` for the control socket; `system` for
    /// each other actor, also a superuser's admin op over HTTP, which writes through the same system write.
    #[must_use]
    pub fn audit_kind(&self) -> ferrobase_data::ActorKind {
        match self {
            Actor::Cli { .. } => ferrobase_data::ActorKind::Cli,
            Actor::User { .. } | Actor::System | Actor::Package { .. } => ferrobase_data::ActorKind::System,
        }
    }
}

/// What a route keeps of the client of a request.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The client address.
    pub ip: IpAddr,
    /// The user agent, at most 256 characters.
    pub user_agent: &'a str,
    /// True when the request has an `Origin` (a browser): the refresh token goes in the cookie.
    pub browser: bool,
}

/// The user in a session answer (spec 12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserView {
    /// The id.
    pub id: String,
    /// The shown name.
    pub name: String,
    /// The email.
    pub email: Option<String>,
    /// The username.
    pub username: Option<String>,
    /// The role.
    pub role: String,
    /// True for a superuser.
    pub superuser: bool,
    /// True when the email was verified.
    pub email_verified: bool,
    /// The user's tag, for the `userTag` of a [`SessionAnswer`]. Never in a view: a view can be of another user.
    #[serde(skip)]
    pub(crate) tag: Option<UserTag>,
}

/// The session in a session answer (spec 12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    /// The session id.
    pub id: String,
    /// `user`, `impersonation` or `package`.
    pub kind: &'static str,
    /// True when the session used a second factor.
    pub mfa: bool,
    /// The time of the last proof of identity, in milliseconds.
    pub proved_at: i64,
    /// The package that started a session of kind `package`; null for each other kind (ruling R4).
    pub package: Option<String>,
    /// The reason that the package gave at the start; null for each other kind (ruling R4).
    pub reason: Option<String>,
}

/// A session answer (spec 12): the access token, and the refresh token for the route to put in the body or the cookie.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAnswer {
    /// The access token.
    pub access_token: String,
    /// When the access token stops working, in milliseconds.
    pub expires_at: i64,
    /// The refresh token: `None` when the answer makes no new one (a cookie refresh in the grace time).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// The user.
    pub user: UserView,
    /// The tag of the user: a client keys its kept writes by it (G147).
    pub user_tag: Option<UserTag>,
    /// The session.
    pub session: SessionView,
}

impl fmt::Debug for SessionAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionAnswer").field("user", &self.user).field("session", &self.session).finish_non_exhaustive()
    }
}

/// The purpose of a pending step (spec 19.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingPurpose {
    /// The user enters a code.
    MfaVerify,
    /// The user enrols a second factor.
    MfaEnrol,
}

/// A pending step (spec 19.1).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAnswer {
    /// The pending token.
    pub token: String,
    /// What the step is for.
    pub purpose: PendingPurpose,
    /// When the step ends, in milliseconds.
    pub expires_at: i64,
}

impl fmt::Debug for PendingAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAnswer").field("purpose", &self.purpose).field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

/// The result of a first factor: a session, or a pending step when a second factor is necessary (Task 25).
#[derive(Debug, Clone)]
pub enum SignedIn {
    /// A session (boxed: it is much larger than a pending step).
    Session(Box<SessionAnswer>),
    /// A pending step.
    Pending(PendingAnswer),
}

/// The caller of a bearer route: the claims of its access token (no database row was read), or the row of its API
/// token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The user.
    pub user: UserId,
    /// The session.
    pub session: String,
    /// The kind of the session.
    pub kind: SessionKind,
    /// The scopes of an API token (`session` is then the token's id); `None` for a session.
    pub scopes: Option<ferrobase_sync::auth::Scopes>,
}

/// A provider in R1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderView {
    /// The provider id.
    pub id: String,
    /// `oidc` or `github`.
    pub kind: String,
    /// The shown name.
    pub name: String,
}

/// The answer of R1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    /// `email` or `username`.
    pub sign_in_with: &'static str,
    /// True when OTP sign-in is on.
    pub otp: bool,
    /// The fewest characters of a password.
    pub password_min_length: u32,
    /// The enabled providers.
    pub providers: Vec<ProviderView>,
    /// True while no superuser exists.
    pub setup_required: bool,
}

/// The ended-session set (spec 9.4, D12): each ended session id, until no access token of the session can be valid.
#[derive(Default)]
pub(crate) struct EndedSet {
    /// The session id and the time after which it can be forgotten, in milliseconds.
    ids: Mutex<HashMap<String, i64>>,
}

impl EndedSet {
    pub(crate) fn add(&self, ids: impl IntoIterator<Item = (String, i64)>, now: i64) {
        let mut map = self.ids.lock().unwrap_or_else(PoisonError::into_inner);
        // Forget the ids whose access tokens all expired. A clock that went back keeps them longer, never shorter.
        map.retain(|_, until| *until > now);
        for (id, until) in ids {
            let entry = map.entry(id).or_insert(until);
            *entry = (*entry).max(until);
        }
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner).contains_key(id)
    }
}

/// The auth service.
pub struct Auth {
    pub(crate) this: Weak<Auth>,
    pub(crate) db: Arc<Database>,
    pub(crate) settings: Arc<AuthSettings>,
    /// The master key and its sub-keys behind one lock (spec 10): the rotation swaps them at once. Read it with
    /// [`Auth::master`], which holds the lock only for the copy of the `Arc`, so no caller waits on the writer while
    /// it holds the lock.
    master: RwLock<Arc<MasterKey>>,
    /// The key operations (`key.rotate`, `key.rotate_master`) run one at a time.
    pub(crate) key_ops: Mutex<()>,
    /// The wrapped tables of the Rust packages (ruling 5 of plan mail-1b), which a master key rotation seals again.
    package_wrapped: Arc<[crate::secrets::PackageWrapped]>,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) mailer: Arc<dyn Mailer>,
    pub(crate) templates: Arc<ferrobase_mail::templates::Templates>,
    /// For each kind of mail: when its render fault was last reported, and the faults since then that were left out.
    render_faults: Mutex<HashMap<&'static str, (Option<i64>, u64)>>,
    pub(crate) sockets: Arc<dyn Sockets>,
    pub(crate) keys: SigningKeys,
    pub(crate) hasher: Hasher,
    /// The last `basic_signin` event of each credential and protocol (plan dav-1a, ruling 16).
    pub(crate) basic_events: crate::basic::BasicEvents,
    /// The credential cache of the Basic verify handle (plan dav-1a, rulings 2-6).
    pub(crate) basic_cache: crate::basic::CredentialCache,
    pub(crate) throttle: Arc<Throttle>,
    pub(crate) ended: EndedSet,
    /// The `iss` of the access tokens: the origin of the public URL.
    pub(crate) issuer: String,
    /// The `aud` of the access tokens: the database id as decimal text.
    pub(crate) audience: String,
    /// The uses of access tokens that the timer did not write yet: the session id and the latest time (spec 8, D8).
    pub(crate) pending_use: Mutex<HashMap<String, i64>>,
    /// The statements that wrote `last_used_at` from [`Auth::pending_use`] so far.
    pub(crate) last_used_statements: AtomicU64,
    /// When the keys were last loaded for an unknown `kid` (spec 10).
    pub(crate) kid_reload: Mutex<crate::sessions::KidReloads>,
    /// The reports of the timers.
    pub(crate) reports: tokio::sync::broadcast::Sender<TimerReport>,
    /// The timers of [`Auth::open`]; they stop when the service is dropped.
    pub(crate) timers: Mutex<Vec<Every>>,
    /// The setup token of this start (spec 16.2).
    pub(crate) setup: crate::setup::SetupSlot,
    /// The tasks after a commit: the mails, and the lookup of R13 (spec 14.1, 15.1), in a bounded queue (review 22,
    /// item 4).
    outbox: Arc<crate::mail_queue::MailQueue>,
    /// The stored configuration secrets and the env values of their keys.
    secrets: Secrets,
    /// The ops of another part of the server, set once at its start (1e-6 ruling 21).
    extra_ops: std::sync::OnceLock<Arc<dyn crate::control::ExtraOps>>,
    /// Where the offboard steps of a user delete come from (plan offboard, F6, F7). A new generation of server code or a
    /// new start of the packages sets it again. `None`: no user delete runs (`offboard_unavailable`).
    offboard: RwLock<Option<Arc<dyn ferrobase_data::OffboardSource>>>,
    /// The keys that an admin write must not change, set once when the service is the auth of an org of a shard
    /// ([`Auth::supervise`]). Empty when unset.
    held_keys: std::sync::OnceLock<BTreeSet<String>>,
    /// The live value of `api.tokenStepUp` with the order of the write that gave it: the start value of the settings
    /// (order 0), then each stored change ([`Auth::set_token_step_up`]). No receiver reads it: it is a cell.
    pub(crate) token_step_up: tokio::sync::watch::Sender<(u64, crate::operator::TokenStepUp)>,
    /// The count of the setting writes that reached their last step in the writer: the order of each
    /// ([`Auth::operator_setting_write`]).
    pub(crate) setting_orders: Arc<AtomicU64>,
    /// The installed JS packages (R19): a package start or ensure of another package is refused inside its write. `None`
    /// until the server sets it at its start, so each start is refused until then (fail closed).
    pub(crate) installed_packages: Mutex<Option<BTreeSet<String>>>,
    data: PathBuf,
    /// The client of the provider requests (spec 20.3), made at its first use: a command of the CLI that reaches no
    /// provider makes no TLS client. A test sets one that also reaches the test provider.
    provider_http: Mutex<Option<Arc<crate::oidc::client::ProviderHttp>>>,
    /// The held step of the tests in R13: before the lookup of the address.
    #[cfg(feature = "test-support")]
    reset_lookup_hold: Mutex<Option<HeldStep>>,
    /// The gate of the tests inside `control::dispatch`.
    #[cfg(feature = "test-support")]
    control_gate: Mutex<Option<crate::control::ControlGate>>,
    /// The held step of the tests in `flush_last_used`: between the read of the uses and the write.
    #[cfg(feature = "test-support")]
    flush_hold: Mutex<Option<HeldStep>>,
    /// The held step of the tests in the effect of a user change: after the sockets close, before the write.
    #[cfg(feature = "test-support")]
    user_change_hold: Mutex<Option<HeldStep>>,
    /// The held step of the tests in an op of a user on another user: after the op's reads, before its write.
    #[cfg(feature = "test-support")]
    admin_write_hold: Mutex<Option<HeldStep>>,
    /// The held steps of the tests in R21: after the checks outside the write, before the write. One for each request.
    #[cfg(feature = "test-support")]
    setup_write_hold: Mutex<Vec<HeldStep>>,
    /// The held steps of the tests in R26 with a pending step: after the reads outside the write, before the write that
    /// counts. One for each request.
    #[cfg(feature = "test-support")]
    pending_write_hold: Mutex<Vec<HeldStep>>,
    /// The held step of the tests in R26: after the match and the hashes of the recovery codes, before the last write.
    #[cfg(feature = "test-support")]
    enrol_finish_hold: Mutex<Option<HeldStep>>,
    /// The held step of the tests in R22: in its task after the answer, before the lookup.
    #[cfg(feature = "test-support")]
    otp_lookup_hold: Mutex<Option<HeldStep>>,
    /// The gate of the tests in R22: while it is set, each task stops before the lookup until the test drops it.
    #[cfg(feature = "test-support")]
    otp_lookup_gate: Mutex<Option<Arc<HeldGate>>>,
    /// The database steps of R23, in their order, for the tests of equal work (review 27, item 1).
    #[cfg(feature = "test-support")]
    otp_steps: Mutex<Vec<&'static str>>,
    /// Set by a test: the next write of a user change fails.
    #[cfg(feature = "test-support")]
    user_change_failure: std::sync::atomic::AtomicBool,
    /// The count of the ends of sessions (`after_end`), for a test that waits for an end that it cannot hold.
    #[cfg(feature = "test-support")]
    pub(crate) session_ends: tokio::sync::watch::Sender<u64>,
    /// The candidates and the dead generations that [`Auth::bearer`] checks (G114 4.4): it reads no session row.
    pub(crate) generations: Mutex<GenerationMap>,
    /// The confirmations of a candidate that were asked for and whose write did not end yet (G114 R4), as (session,
    /// generation).
    pub(crate) pending_confirmations: Mutex<HashSet<(String, i64)>>,
    /// The held step of the tests before the next confirmation write.
    #[cfg(feature = "test-support")]
    confirmation_hold: Mutex<Option<HeldStep>>,
    /// Set by a test: the next confirmation write fails.
    #[cfg(feature = "test-support")]
    confirmation_failure: std::sync::atomic::AtomicBool,
    /// The count of the attempts of a confirmation write.
    #[cfg(feature = "test-support")]
    pub(crate) confirmation_attempts: tokio::sync::watch::Sender<u64>,
    /// Set by a test: the next confirmation write panics.
    #[cfg(feature = "test-support")]
    confirmation_panic: std::sync::atomic::AtomicBool,
    /// The runtime of [`Auth::open`], on which a confirmation write runs: a check can come from a thread with none.
    pub(crate) runtime: tokio::runtime::Handle,
    /// The times of [`Auth::open`], for [`Auth::trim`]: the wall clock and the monotonic clock of the timer.
    pub(crate) opened: (i64, std::time::Instant),
}

impl Drop for Auth {
    fn drop(&mut self) {
        // The workers stop; each mail that still waits is logged as dropped.
        self.outbox.close();
    }
}

/// A step that a test holds: the code says that it reached the step, then waits for the release.
#[cfg(feature = "test-support")]
pub(crate) struct HeldStep {
    reached: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[cfg(feature = "test-support")]
impl HeldStep {
    /// Says that the step is reached, and waits for the release (or for the test to drop it).
    pub(crate) fn wait(self) {
        let _ = self.reached.send(());
        let _ = self.release.recv();
    }
}

/// A gate that a test holds for many tasks: each task says that it reached the gate, then waits until the test drops
/// the release. A dropped release opens the gate for each task, also for a task that comes later.
#[cfg(feature = "test-support")]
pub(crate) struct HeldGate {
    reached: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

#[cfg(feature = "test-support")]
impl HeldGate {
    /// Says that the gate is reached, and waits for the release.
    fn wait(&self) {
        let _ = self.reached.lock().unwrap_or_else(PoisonError::into_inner).send(());
        let _ = self.release.lock().unwrap_or_else(PoisonError::into_inner).recv();
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth").field("issuer", &self.issuer).field("audience", &self.audience).finish_non_exhaustive()
    }
}

/// The start check of the owner role (plan mail-1b, ruling R23): when accepted users exist (`invite::active`) and none
/// of them holds the explicit owner role `role` and is enabled, one error event `owner_role_unheld`. A rename of the
/// role in the settings can leave the org with no owner, and the last-owner rule then guards nobody. The start does not
/// stop: an operator fixes the roles with the CLI. The event names the setting and the role, never a user.
///
/// The check never stops the start (ruling R25): when its read fails, it writes one error event
/// `owner_role_check_failed` (the setting and SQLite's text of this fixed statement, which holds no user value) and the
/// start goes on.
fn warn_unheld_owner_role(db: &Database, role: &str) {
    let role_value = role.to_string();
    let read = db.auth_read(move |conn| {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM users AS u WHERE \
                   EXISTS (SELECT 1 FROM _credentials AS c WHERE c.user = u.id \
                     AND (c.password IS NOT NULL OR c.lost_method_at IS NOT NULL)) \
                   OR EXISTS (SELECT 1 FROM _oauth_identities AS i WHERE i.user = u.id)) \
                 AND NOT EXISTS (SELECT 1 FROM users AS u WHERE u.role = ?1 AND u.disabled = 0 \
                   AND (EXISTS (SELECT 1 FROM _credentials AS c WHERE c.user = u.id \
                     AND (c.password IS NOT NULL OR c.lost_method_at IS NOT NULL)) \
                   OR EXISTS (SELECT 1 FROM _oauth_identities AS i WHERE i.user = u.id)))",
            [role_value],
            |row| row.get::<_, bool>(0),
        )
    });
    let unheld = match read {
        Ok(unheld) => unheld,
        Err(error) => {
            tracing::error!(
                event = "owner_role_check_failed",
                setting = "auth.firstRole",
                error = %error,
                "owner_role_check_failed: the start could not check that a user has the owner role of auth.firstRole"
            );
            return;
        }
    };
    if unheld {
        tracing::error!(
            event = "owner_role_unheld",
            setting = "auth.firstRole",
            role = %role,
            "owner_role_unheld: no accepted, enabled user has the owner role of auth.firstRole; give the role to a user \
             with `ferrobase auth set-role`, or set auth.firstRole to the role of the owners"
        );
    }
}

impl Auth {
    /// The auth service of `parts`. Call it after `schema::install`, before the server listens.
    ///
    /// # Errors
    ///
    /// `storage` when the master key does not fit the database, a signing key cannot be loaded or made, the hasher
    /// cannot be made, or the database cannot be read.
    pub fn open(parts: AuthParts) -> AuthResult<Arc<Auth>> {
        let AuthParts {
            db,
            data,
            settings,
            master,
            timer,
            mailer,
            templates,
            sockets,
            secret_keys,
            restart_keys,
            repeat_keys,
            env,
            package_wrapped,
            throttles,
        } = parts;
        let secrets = Secrets::new(secret_keys, restart_keys, repeat_keys, &env);
        drop(env);
        master.check(&db, &package_wrapped)?;
        // The last-owner triggers read the owner role of these settings (plan mail-1b, rulings R19, R20).
        db.set_owner_role(settings.owner_role.clone());
        if let Some(role) = &settings.owner_role {
            warn_unheld_owner_role(&db, role);
        }
        let clock: Arc<dyn Clock> = timer.clone();
        let keys = SigningKeys::load(&db, &master, clock)?;
        let hasher = Hasher::new(&settings)?;
        let throttle = Arc::new(Throttle::with_throttles(&settings, timer.clone(), throttles));
        let audience =
            db.database_id().map_err(|error| AuthError::storage(format!("the database id cannot be read: {error}")))?.to_string();
        let issuer = settings.public_origin();
        // A new setup token at each start while no superuser exists (spec 16.2).
        let required = db
            .auth_read(|conn| conn.query_row("SELECT NOT EXISTS (SELECT 1 FROM users WHERE superuser = 1)", [], |row| row.get(0)))
            .map_err(|error| AuthError::storage(format!("the users cannot be read: {error}")))?;
        let setup = crate::setup::SetupSlot::new(required, &settings)?;
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|error| AuthError::storage(format!("the auth service needs a runtime: {error}")))?;
        let opened = (timer.now_ms(), timer.instant());
        let token_step_up = tokio::sync::watch::Sender::new((0, settings.api_token_step_up));
        let auth = Arc::new_cyclic(|this| Auth {
            this: this.clone(),
            db,
            settings: Arc::new(settings),
            master: RwLock::new(Arc::new(master)),
            key_ops: Mutex::default(),
            package_wrapped: Arc::from(package_wrapped),
            timer,
            mailer,
            templates,
            render_faults: Mutex::default(),
            sockets,
            keys,
            hasher,
            basic_events: crate::basic::BasicEvents::default(),
            basic_cache: crate::basic::CredentialCache::default(),
            throttle,
            ended: EndedSet::default(),
            issuer,
            audience,
            pending_use: Mutex::default(),
            last_used_statements: AtomicU64::new(0),
            kid_reload: Mutex::default(),
            reports: tokio::sync::broadcast::channel(REPORTS).0,
            timers: Mutex::default(),
            setup,
            outbox: Arc::default(),
            secrets,
            extra_ops: std::sync::OnceLock::new(),
            offboard: RwLock::new(None),
            held_keys: std::sync::OnceLock::new(),
            token_step_up,
            setting_orders: Arc::default(),
            installed_packages: Mutex::default(),
            data,
            provider_http: Mutex::default(),
            #[cfg(feature = "test-support")]
            reset_lookup_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            control_gate: Mutex::default(),
            #[cfg(feature = "test-support")]
            flush_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            user_change_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            admin_write_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            setup_write_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            pending_write_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            enrol_finish_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            otp_lookup_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            otp_lookup_gate: Mutex::default(),
            #[cfg(feature = "test-support")]
            otp_steps: Mutex::default(),
            #[cfg(feature = "test-support")]
            user_change_failure: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            session_ends: tokio::sync::watch::Sender::new(0),
            generations: Mutex::default(),
            pending_confirmations: Mutex::default(),
            #[cfg(feature = "test-support")]
            confirmation_hold: Mutex::default(),
            #[cfg(feature = "test-support")]
            confirmation_failure: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            confirmation_attempts: tokio::sync::watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            confirmation_panic: std::sync::atomic::AtomicBool::new(false),
            runtime,
            opened,
        });
        // The reader of a user of the record audit log has the one rule of the reader of the auth event log.
        auth.db.attach_audit_reader(crate::events_read::audit_reader_check(auth.settings.clone()));
        crate::mail_queue::MailQueue::start_workers(&auth.outbox, &Arc::downgrade(&auth))?;
        auth.fill_ended_set()?;
        auth.fill_generations()?;
        auth.start_timers()?;
        Ok(auth)
    }

    /// Holds the next confirmation write (G114 R4) before its write. The first value says that the write reached that
    /// step; a send on the second releases it.
    #[cfg(feature = "test-support")]
    pub fn hold_confirmation(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.confirmation_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(HeldStep { reached, release });
        (reached_rx, release_tx)
    }

    /// The next confirmation write fails, as a failure of the database would.
    #[cfg(feature = "test-support")]
    pub fn fail_next_confirmation(&self) {
        self.confirmation_failure.store(true, Ordering::SeqCst);
    }

    /// The next confirmation write panics.
    #[cfg(feature = "test-support")]
    pub fn panic_next_confirmation(&self) {
        self.confirmation_panic.store(true, Ordering::SeqCst);
    }

    /// Panics once after [`Auth::panic_next_confirmation`].
    #[cfg(feature = "test-support")]
    pub(crate) fn panic_a_confirmation(&self) {
        if self.confirmation_panic.swap(false, Ordering::SeqCst) {
            std::panic::resume_unwind(Box::new("a test panicked the confirmation"));
        }
    }

    /// A watch that moves after each attempt of a confirmation write.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn confirmation_attempts_for_tests(&self) -> tokio::sync::watch::Receiver<u64> {
        self.confirmation_attempts.subscribe()
    }

    /// The held step of the confirmation write, once.
    #[cfg(feature = "test-support")]
    pub(crate) fn take_confirmation_hold(&self) -> Option<HeldStep> {
        self.confirmation_hold.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// True once after [`Auth::fail_next_confirmation`].
    #[cfg(feature = "test-support")]
    pub(crate) fn take_confirmation_failure(&self) -> bool {
        self.confirmation_failure.swap(false, Ordering::SeqCst)
    }

    /// A watch that moves after each commit that ended sessions, once their ids are in the ended-session set (a test
    /// reads the rows again at each move).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn session_ends_for_tests(&self) -> tokio::sync::watch::Receiver<u64> {
        self.session_ends.subscribe()
    }

    /// The reports of the three timers of [`Auth::open`]: the trim, the write of `last_used_at`, and the reload of
    /// the keys. A direct call of [`Auth::trim`] or [`Auth::flush_last_used`] sends no report.
    #[must_use]
    pub fn timer_reports(&self) -> tokio::sync::broadcast::Receiver<TimerReport> {
        self.reports.subscribe()
    }

    /// How many statements wrote `last_used_at` from the uses kept in memory (spec 8, D8).
    #[must_use]
    pub fn last_used_writes(&self) -> u64 {
        self.last_used_statements.load(Ordering::SeqCst)
    }

    /// Counts a use of an access token of `session` at `now`, for the timer of `last_used_at`.
    pub(crate) fn note_use(&self, session: &str, now: i64) {
        let mut pending = self.pending_use.lock().unwrap_or_else(PoisonError::into_inner);
        let at = pending.entry(session.to_string()).or_insert(now);
        *at = (*at).max(now);
    }

    /// The latest use of an access token of `session` that the timer did not write yet.
    pub(crate) fn pending_use_of(&self, session: &str) -> Option<i64> {
        self.pending_use.lock().unwrap_or_else(PoisonError::into_inner).get(session).copied()
    }

    /// This value as an `Arc`, for work on a blocking thread.
    pub(crate) fn arc(&self) -> AuthResult<Arc<Auth>> {
        self.this.upgrade().ok_or_else(|| AuthError::storage("the auth service has stopped"))
    }

    /// Runs `work` on a blocking thread: the database calls wait for the writer or a reader.
    pub(crate) async fn blocking<T: Send + 'static>(&self, work: impl FnOnce(&Auth) -> AuthResult<T> + Send + 'static) -> AuthResult<T> {
        let auth = self.arc()?;
        ferrobase_spawn::spawn_blocking(move || work(&auth))
            .await
            .map_err(|error| AuthError::storage(format!("an auth task did not end: {error}")))?
    }

    /// The client of the provider requests: HTTPS only, on the timer of this service.
    ///
    /// # Errors
    ///
    /// `storage` when the TLS client cannot be made.
    pub fn provider_http(&self) -> AuthResult<Arc<crate::oidc::client::ProviderHttp>> {
        let mut slot = self.provider_http.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(http) = slot.as_ref() {
            return Ok(http.clone());
        }
        let http = Arc::new(crate::oidc::client::ProviderHttp::new(self.timer.clone(), None)?);
        *slot = Some(http.clone());
        Ok(http)
    }

    /// The tests: the client of the provider requests is `http` (one that also reaches the test provider).
    #[cfg(feature = "test-support")]
    pub fn set_provider_http(&self, http: crate::oidc::client::ProviderHttp) {
        *self.provider_http.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(http));
    }

    /// The start-time settings.
    #[must_use]
    pub fn settings(&self) -> &Arc<AuthSettings> {
        &self.settings
    }

    /// The counters of spec 14.2; the HTTP layer shares them.
    #[must_use]
    pub fn throttle(&self) -> &Arc<Throttle> {
        &self.throttle
    }

    /// The clock and the waits.
    #[must_use]
    pub fn timer(&self) -> &Arc<dyn Timer> {
        &self.timer
    }

    /// The signing keys.
    #[must_use]
    pub fn keys(&self) -> &SigningKeys {
        &self.keys
    }

    /// The password hasher.
    #[must_use]
    pub fn hasher(&self) -> &Hasher {
        &self.hasher
    }

    /// The database.
    #[must_use]
    pub fn database(&self) -> &Arc<Database> {
        &self.db
    }

    /// The stored configuration secrets (spec 5.5 of part 1e-1).
    #[must_use]
    pub fn secrets(&self) -> &Secrets {
        &self.secrets
    }

    /// Adds the secret keys of a package that an operation installed on the running server (plan 4c, ruling 41): `secret
    /// set` then accepts them, and server code reads them. Per instance: another service in the process keeps its keys.
    pub fn add_secret_keys(&self, keys: &[String]) {
        self.secrets.add_keys(keys);
    }

    /// The master key that is current now. Code that seals a value and writes it reads the key inside its writer
    /// closure: the rotation swaps the key on the writer, so a value sealed there always fits the committed check value.
    #[must_use]
    pub fn master(&self) -> Arc<MasterKey> {
        self.master.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The wrapped tables of the Rust packages that [`AuthParts::package_wrapped`] gave.
    pub(crate) fn package_wrapped(&self) -> Arc<[crate::secrets::PackageWrapped]> {
        self.package_wrapped.clone()
    }

    /// Puts `new` in place of the master key and its sub-keys, in one step (spec 10).
    pub fn swap_master_key(&self, new: MasterKey) {
        self.replace_master(Arc::new(new));
    }

    /// Loads the signing keys again with the current master key. A master key rotation between the read of the key
    /// and the read of the rows makes the first try fail; the load then runs one more time with the new key.
    ///
    /// # Errors
    ///
    /// As [`SigningKeys::reload`].
    pub(crate) fn reload_keys(&self) -> AuthResult<()> {
        let master = self.master();
        match self.keys.reload(&self.db, &master) {
            Err(_) if !Arc::ptr_eq(&master, &self.master()) => self.keys.reload(&self.db, &self.master()),
            done => done,
        }
    }

    /// Puts `new` in place of the master key, and gives back the key that was there.
    pub(crate) fn replace_master(&self, new: Arc<MasterKey>) -> Arc<MasterKey> {
        std::mem::replace(&mut *self.master.write().unwrap_or_else(PoisonError::into_inner), new)
    }

    /// The mailer.
    #[must_use]
    pub fn mailer(&self) -> &Arc<dyn Mailer> {
        &self.mailer
    }

    /// The data directory.
    #[must_use]
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data
    }

    /// Sets the extra ops once (a second call is ignored and gives false). A hook with a name that is in
    /// [`crate::control::OPS`] is refused and gives false too.
    pub fn set_extra_ops(&self, ops: Arc<dyn crate::control::ExtraOps>) -> bool {
        if ops.names().iter().any(|name| crate::control::OPS.contains(name)) {
            return false;
        }
        self.extra_ops.set(ops).is_ok()
    }

    /// The extra ops, if a hook was set. The control socket and the reads of the operator API call them.
    #[must_use]
    pub fn extra_ops(&self) -> Option<&Arc<dyn crate::control::ExtraOps>> {
        self.extra_ops.get()
    }

    /// Sets where the offboard steps of a user delete come from (plan offboard, F6). A later call replaces the source: a
    /// new generation of server code or a new start of the packages gives a new one.
    pub fn set_offboard(&self, source: Arc<dyn ferrobase_data::OffboardSource>) {
        *self.offboard.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    /// Removes the source of the offboard steps, so that each user delete is `offboard_unavailable`. Only in a build with
    /// the feature `test-support`: a server never goes back to no source.
    #[cfg(feature = "test-support")]
    pub fn clear_offboard(&self) {
        *self.offboard.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The offboard steps of one user delete. The lock ends before the source makes the plan: the plan can wait for a
    /// runtime.
    ///
    /// # Errors
    ///
    /// `offboard_unavailable` (503) with no source (F7: the CLI with no server), `server_busy` (503) when no runtime of the
    /// server code is free in time (F2).
    pub(crate) fn offboard_plan(&self) -> AuthResult<ferrobase_data::OffboardPlan> {
        let source = self.offboard.read().unwrap_or_else(PoisonError::into_inner).clone();
        let source = source.ok_or_else(|| {
            AuthError::new("offboard_unavailable", 503, "start the server: a user delete runs the offboard of the packages")
        })?;
        source.plan().map_err(|ferrobase_data::Busy| {
            AuthError::new("server_busy", 503, "no runtime of the server code is free for the offboard; send the request again")
        })
    }

    /// Makes the service the auth of an org of a shard (plan 9-1, ruling 3), once (a second call is ignored and gives
    /// false). An admin write of a key of `held` (a key of the shard, or a key that the supervisor set) is refused with
    /// `shard_level_key` from then on, and the setup token of this start goes: the supervisor makes the first superuser
    /// through the control socket, so no token is printed and R21 takes none.
    pub fn supervise(&self, held: BTreeSet<String>) -> bool {
        let first = self.held_keys.set(held).is_ok();
        if first {
            self.setup.clear();
        }
        first
    }

    /// Refuses an admin write of `key` when the service holds it ([`Auth::supervise`]): `held` names the key, or its env
    /// name (a secret of a package that the env file of the supervisor gives). The caller checks the role of the actor
    /// first, so that a user who may not write learns nothing of the held keys.
    ///
    /// # Errors
    ///
    /// `shard_level_key` (403), with the key.
    pub(crate) fn refuse_held_key(&self, key: &str) -> AuthResult<()> {
        let held = |held: &BTreeSet<String>| held.contains(key) || held.contains(&ferrobase_config::Registry::env_name(key));
        if self.held_keys.get().is_some_and(held) {
            return Err(AuthError::new(
                "shard_level_key",
                403,
                format!(
                    "the key {} is a key of the shard or of the supervisor of this org: an admin of the org cannot change it",
                    ferrobase_config::shown_key(key)
                ),
            ));
        }
        Ok(())
    }

    /// The gate of the tests inside `control::dispatch`, if one is set.
    #[cfg(feature = "test-support")]
    pub(crate) fn control_gate(&self) -> Option<crate::control::ControlGate> {
        self.control_gate.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Sets or clears the gate of the tests inside `control::dispatch`.
    #[cfg(feature = "test-support")]
    pub fn set_control_gate(&self, gate: Option<crate::control::ControlGate>) {
        *self.control_gate.lock().unwrap_or_else(PoisonError::into_inner) = gate;
    }

    /// Sets or clears the gate of the tests that each password hash of this service calls before it starts (plan
    /// dav-1a, Task 4): a test holds the hashes with it.
    #[cfg(feature = "test-support")]
    pub fn set_hash_gate(&self, gate: Option<crate::password::Gate>) {
        self.hasher.set_gate(gate);
    }

    /// Holds the next `flush_last_used` between its read of the uses and its write. The first value says that the
    /// flush reached that step; a send on the second releases it.
    #[cfg(feature = "test-support")]
    pub fn hold_flush(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.flush_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(HeldStep { reached, release });
        (reached_rx, release_tx)
    }

    /// Holds the next effect of a user change (a disable, a delete, a role change, the loss of `superuser`, an app
    /// password revoke) before its write; for a disable or a delete, after the close of the sockets. The first value says that the effect reached that step; a send on the second releases it.
    #[cfg(feature = "test-support")]
    pub fn hold_user_change_end(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.user_change_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(HeldStep { reached, release });
        (reached_rx, release_tx)
    }

    /// Holds the next op of a user on another user (R40 to R47 and their ops) after its reads and before its write.
    /// The first value says that the op reached that step; a send on the second releases it.
    #[cfg(feature = "test-support")]
    pub fn hold_admin_write(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.admin_write_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(HeldStep { reached, release });
        (reached_rx, release_tx)
    }

    /// The step of a test before the write of an op of a user on another user: it waits there when a test holds it.
    pub(crate) fn admin_write_step(&self) {
        #[cfg(feature = "test-support")]
        {
            // The lock ends before the wait: another op must not wait for it.
            let step = self.admin_write_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(step) = step {
                step.wait();
            }
        }
    }

    /// Holds the next `count` R21 requests after their checks outside the write (no superuser, the token, the body,
    /// the hash) and before their write. Each request that reaches the step sends one value on the receiver; a send on
    /// each sender releases one request.
    #[cfg(feature = "test-support")]
    pub fn hold_setup_write(&self, count: usize) -> (std::sync::mpsc::Receiver<()>, Vec<std::sync::mpsc::Sender<()>>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let mut releases = Vec::with_capacity(count);
        let mut steps = self.setup_write_hold.lock().unwrap_or_else(PoisonError::into_inner);
        for _ in 0..count {
            let (release_tx, release) = std::sync::mpsc::channel();
            steps.push(HeldStep { reached: reached.clone(), release });
            releases.push(release_tx);
        }
        (reached_rx, releases)
    }

    /// Holds the next `count` R26 requests with a pending step after their reads outside the write and before the
    /// write that counts a wrong code. Each request that reaches the step sends one value on the receiver; a send on
    /// each sender releases one request.
    #[cfg(feature = "test-support")]
    pub fn hold_pending_write(&self, count: usize) -> (std::sync::mpsc::Receiver<()>, Vec<std::sync::mpsc::Sender<()>>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let mut releases = Vec::with_capacity(count);
        let mut steps = self.pending_write_hold.lock().unwrap_or_else(PoisonError::into_inner);
        for _ in 0..count {
            let (release_tx, release) = std::sync::mpsc::channel();
            steps.push(HeldStep { reached: reached.clone(), release });
            releases.push(release_tx);
        }
        (reached_rx, releases)
    }

    /// The step of a test before the write of R26 with a pending step: it waits there when a test holds it.
    pub(crate) fn pending_write_step(&self) {
        #[cfg(feature = "test-support")]
        {
            // The lock ends before the wait: the other requests must reach their own step.
            let step = self.pending_write_hold.lock().unwrap_or_else(PoisonError::into_inner).pop();
            if let Some(step) = step {
                step.wait();
            }
        }
    }

    /// Holds the next R26 (either path) after its match and the hashes of its recovery codes, before its last write.
    /// The first value says that the request reached that step; a send on the second releases it.
    #[cfg(feature = "test-support")]
    pub fn hold_enrol_finish(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.enrol_finish_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(HeldStep { reached, release });
        (reached_rx, release_tx)
    }

    /// The step of a test before the last write of R26: it waits there when a test holds it.
    pub(crate) fn enrol_finish_step(&self) {
        #[cfg(feature = "test-support")]
        {
            let step = self.enrol_finish_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(step) = step {
                step.wait();
            }
        }
    }

    /// Holds the next lookup of R22, in its task after the answer. The first value says that the task reached the
    /// lookup; a send on the second releases it.
    #[cfg(feature = "test-support")]
    pub fn hold_otp_lookup(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.otp_lookup_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(HeldStep { reached, release });
        (reached_rx, release_tx)
    }

    /// Holds each task of R22 before its lookup, until the test drops the second value. The first value gets one
    /// message for each task that reached the gate.
    #[cfg(feature = "test-support")]
    pub fn hold_otp_lookups(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        let gate = HeldGate { reached: Mutex::new(reached), release: Mutex::new(release) };
        *self.otp_lookup_gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(gate));
        (reached_rx, release_tx)
    }

    /// The counts of the R22 tasks so far: the tasks that started on the blocking pool, and the requests that got no
    /// task because [`crate::mail::OTP_LOOKUPS`] tasks ran (the ruling after Task 29).
    #[cfg(feature = "test-support")]
    pub fn otp_lookup_counts(&self) -> (u64, u64) {
        self.outbox.lookup_counts()
    }

    /// The log lines of refused R22 requests so far (review 30, item 4).
    #[cfg(feature = "test-support")]
    pub fn otp_refusal_lines(&self) -> u64 {
        self.outbox.refusal_lines()
    }

    /// The database steps of R23 since the last call, in their order, and a new empty list (review 27, item 1).
    #[cfg(feature = "test-support")]
    pub fn take_otp_steps(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.otp_steps.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Notes one database step of R23 for `Auth::take_otp_steps`; nothing outside the tests.
    pub(crate) fn otp_step(&self, step: &'static str) {
        #[cfg(feature = "test-support")]
        self.otp_steps.lock().unwrap_or_else(PoisonError::into_inner).push(step);
        #[cfg(not(feature = "test-support"))]
        let _ = step;
    }

    /// The step of a test before the lookup of R22: it waits there when a test holds it.
    pub(crate) fn otp_lookup_step(&self) {
        #[cfg(feature = "test-support")]
        {
            let gate = self.otp_lookup_gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(gate) = gate {
                gate.wait();
            }
            let step = self.otp_lookup_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(step) = step {
                step.wait();
            }
        }
    }

    /// Runs `work` (for a mail of `kind`) after the caller's commit, in the mail queue (review 22, item 4). The
    /// receiver fires when `work` ends, also when it panics, or at once when the queue refuses it: over the cap the job
    /// is dropped with a warning, the event `mail.dropped` and a note to the mailer with the target `to`; after the
    /// close, with a warning. [`Auth::mails_settled`] waits for each job.
    pub(crate) fn after_commit(
        &self,
        kind: MailKind,
        to: Option<&str>,
        work: impl FnOnce(&Auth) + Send + 'static,
    ) -> tokio::sync::oneshot::Receiver<()> {
        match self.outbox.push(kind, Box::new(work)) {
            Ok(receiver) => receiver,
            Err(crate::mail_queue::Refused::Full(receiver)) => {
                tracing::warn!(?kind, "a mail was dropped: the mail queue is full");
                self.mail_event_off_thread("mail.dropped", kind);
                self.drop_mail(to.map(str::to_string), kind, crate::mail::DropReason::QueueFull);
                receiver
            }
            Err(crate::mail_queue::Refused::Closed(receiver)) => {
                tracing::warn!(?kind, "a mail was dropped at shutdown");
                receiver
            }
        }
    }

    /// [`Auth::mail_event`] that does not block the caller, which can be a task of the runtime (an async route): the
    /// write runs on the blocking pool (review 23, item 2), and [`Auth::mail_events_settled`] waits for it. With no
    /// runtime the caller is a thread of its own, and the write runs there.
    pub(crate) fn mail_event_off_thread(&self, event: &'static str, kind: MailKind) {
        let write = crate::mail_queue::MailQueue::event_write(&self.outbox);
        match (tokio::runtime::Handle::try_current(), self.arc()) {
            (Ok(runtime), Ok(auth)) => {
                ferrobase_spawn::spawn_blocking_on(&runtime, move || {
                    let _write = write;
                    auth.mail_event(event, kind);
                });
            }
            _ => {
                let _write = write;
                self.mail_event(event, kind);
            }
        }
    }

    /// Writes the event `event` (`mail.dropped` or `mail.failed`) with the kind of the mail and no address. A failure
    /// of the write is a warning.
    pub(crate) fn mail_event(&self, event: &'static str, kind: MailKind) {
        let now = self.timer.now_ms();
        let written = self.db.system_write(Vec::new(), move |tx| {
            let source = Source::default();
            let fields = EventFields {
                at: now,
                user: None,
                actor: None,
                session: None,
                api_token: None,
                source: &source,
                detail: json!({"kind": kind}),
            };
            record_in(tx, event, fields)
        });
        if let Err(error) = written {
            tracing::warn!(event, %error, "the event of a mail was not written");
        }
    }

    /// The mail of `draft`, rendered from the templates; the link of the draft is the link of the mail line.
    /// `None`, with one warning, the event `mail.failed` and a note to the mailer, when the render fails: a mail that is
    /// not rendered is not sent. The warning holds the kind and the fault, never a value.
    pub(crate) fn render_mail(&self, draft: MailDraft) -> Option<Mail> {
        let MailDraft { kind, to, values, link } = draft;
        let rendered = self.templates.render(kind.name(), &values.json(&self.settings.issuer_name));
        match rendered {
            Ok(rendered) => Some(Mail::auth(to, kind, rendered.subject, rendered.text, rendered.html, link)),
            Err(error) => {
                self.report_render_fault(kind, &error);
                self.drop_mail(Some(to), kind, crate::mail::DropReason::RenderFailed);
                None
            }
        }
    }

    /// The warning and the event `mail.failed` of a render that failed: at most one of each for each kind in
    /// [`RENDER_FAULT_WINDOW_MS`] of the service clock, so a broken template of the app cannot flood the log and the
    /// event table with one line for each request. The next line tells how many failures the window left out. The
    /// warning holds the kind and the fault, never a value.
    fn report_render_fault(&self, kind: MailKind, error: &ferrobase_mail::templates::TemplateError) {
        let now = self.timer.now_ms();
        let left_out = {
            let mut faults = self.render_faults.lock().unwrap_or_else(PoisonError::into_inner);
            let (reported_at, counted) = faults.entry(kind.name()).or_insert((None, 0));
            if reported_at.is_some_and(|at| now.saturating_sub(at) < RENDER_FAULT_WINDOW_MS) {
                *counted += 1;
                return;
            }
            let before = *counted;
            *reported_at = Some(now);
            *counted = 0;
            before
        };
        tracing::warn!(?kind, %error, suppressed_before = left_out, "a mail was not rendered");
        self.mail_event_off_thread("mail.failed", kind);
    }

    /// Sends `mail` after the caller's commit, in the mail queue (spec 15.1). A mail that was not rendered (`None`) is
    /// not sent.
    pub(crate) fn send_mail(&self, draft: MailDraft) {
        // The render runs in the job, on a worker of the mail queue, so a template render never blocks the task of an
        // async route. A render that fails keeps its behaviour: one warning, the event, no send.
        let to = draft.to.clone();
        drop(self.after_commit(draft.kind, Some(&to), move |auth| {
            if let Some(mail) = auth.render_mail(draft) {
                auth.deliver(mail);
            }
        }));
    }

    /// Puts a notice mail (`PasswordChanged`) to `to` in the mail queue: a test of the queue.
    #[cfg(feature = "test-support")]
    pub fn send_test_mail(&self, to: &str) {
        self.send_mail(self.notice_mail(crate::mail::MailKind::PasswordChanged, to, None));
    }

    /// Puts a job that panics in the mail queue, for a mail of the kind `PasswordChanged`: a test of the queue.
    #[cfg(feature = "test-support")]
    pub fn queue_panicking_mail_job(&self) {
        self.after_commit(crate::mail::MailKind::PasswordChanged, None, |_| panic!("a mail job of a test panics"));
    }

    /// Ends when each event write of a mail that was dropped over the cap has ended (review 23, item 2).
    pub async fn mail_events_settled(&self) {
        self.outbox.events_settled().await;
    }

    /// Closes the mail queue: each mail that waits for a worker is dropped and logged; a mail after it is dropped.
    /// Returns the count of the dropped mails.
    pub fn close_mail(&self) -> usize {
        self.outbox.close()
    }

    /// Sends `mail` now. A failure is one warning with the kind of the mail, and no address, link or text, and the
    /// event `mail.failed` (review 22, item 4).
    pub(crate) fn deliver(&self, mail: Mail) {
        let kind = mail.kind;
        if let Err(error) = self.mailer.send(mail) {
            tracing::warn!(kind = kind.name(), transport = self.mailer.transport(), %error, "a mail was not sent");
            self.mail_event("mail.failed", kind);
        }
    }

    /// Ends when each job of `Auth::after_commit` that was queued so far has ended: the mails of the flows, and the
    /// lookup of R13. It waits for an event, not for a time.
    pub async fn mails_settled(&self) {
        self.outbox.lookups_settled().await;
        self.outbox.settled().await;
    }

    /// Ends when the task of each R22 request so far has stored its row (and queued its mail, if any). It does not wait
    /// for the mails.
    pub async fn otp_requests_settled(&self) {
        self.outbox.lookups_settled().await;
    }

    /// Runs `work` (the lookup and the row of R22) after the answer, on the blocking pool and outside the mail queue
    /// (the ruling after Task 28): only a real send enters the queue, so a flood of addresses of no user cannot fill
    /// it. Class G bounds the requests of one client. At most [`crate::mail::OTP_LOOKUPS`] tasks run at one time, and
    /// at most [`crate::mail::OTP_LOOKUPS_PER_CLIENT`] of the client address `ip` (the ruling after Task 29): over a
    /// bound, `work` does not run and the request keeps its answer, so the answer does not show the bound; the mailer
    /// gets a note for the address `mail_to` of a mail that may go. With no runtime, `work` runs on the caller's thread.
    /// The receiver fires when `work` ends, also when it panics, or at once when `work` does not run.
    pub(crate) fn after_answer(
        &self,
        ip: std::net::IpAddr,
        mail_to: Option<&str>,
        work: impl FnOnce(&Auth) + Send + 'static,
    ) -> tokio::sync::oneshot::Receiver<()> {
        let (done, receiver) = tokio::sync::oneshot::channel();
        let client = crate::http::address::limit_key(ip);
        let Some(lookup) = crate::mail_queue::MailQueue::lookup(&self.outbox, client) else {
            // One line for each window of the throttle (review 30, item 4): a flood must not flood the log. The line
            // gives the count of the refusals of the window before it.
            let window_ms = i64::from(self.settings.throttle_window_minutes) * 60 * 1000;
            if let Some(before) = self.outbox.note_refusal(self.timer.now_ms(), window_ms) {
                tracing::warn!(
                    refused_in_the_window_before = before,
                    "an OTP request got no task: the bound of the lookups is reached; the next refusals of this window are counted"
                );
            }
            // A request with no address that a mail may go to has its note already: class M or no valid address.
            if let Some(to) = mail_to {
                self.drop_mail(Some(to.to_string()), MailKind::Otp, crate::mail::DropReason::LookupBound);
            }
            let _ = done.send(());
            return receiver;
        };
        match (tokio::runtime::Handle::try_current(), self.arc()) {
            (Ok(runtime), Ok(auth)) => {
                ferrobase_spawn::spawn_blocking_on(&runtime, move || {
                    let _lookup = lookup;
                    work(&auth);
                    let _ = done.send(());
                });
            }
            _ => {
                let _lookup = lookup;
                work(self);
                let _ = done.send(());
            }
        }
        receiver
    }

    /// Holds the next lookup of R13, in its task after the answer. The first value says that the task reached the
    /// lookup; a send on the second releases it.
    #[cfg(feature = "test-support")]
    pub fn hold_reset_lookup(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.reset_lookup_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(HeldStep { reached, release });
        (reached_rx, release_tx)
    }

    /// The step of a test before the lookup of R13: it waits there when a test holds it.
    pub(crate) fn reset_lookup_step(&self) {
        #[cfg(feature = "test-support")]
        {
            let step = self.reset_lookup_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(step) = step {
                step.wait();
            }
        }
    }

    /// The step of a test before the write of R21: it waits there when a test holds it.
    pub(crate) fn setup_write_step(&self) {
        #[cfg(feature = "test-support")]
        {
            // The lock ends before the wait: the other request must reach its own step.
            let step = self.setup_write_hold.lock().unwrap_or_else(PoisonError::into_inner).pop();
            if let Some(step) = step {
                step.wait();
            }
        }
    }

    /// The held step of a user change, once.
    #[cfg(feature = "test-support")]
    pub(crate) fn take_user_change_hold(&self) -> Option<HeldStep> {
        self.user_change_hold.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The next write of the effect of a user change fails, as a failure of the database would.
    #[cfg(feature = "test-support")]
    pub fn fail_next_user_change(&self) {
        self.user_change_failure.store(true, Ordering::SeqCst);
    }

    /// True once after [`Auth::fail_next_user_change`].
    #[cfg(feature = "test-support")]
    pub(crate) fn take_user_change_failure(&self) -> bool {
        self.user_change_failure.swap(false, Ordering::SeqCst)
    }

    /// The held step of `flush_last_used`, once.
    #[cfg(feature = "test-support")]
    pub(crate) fn take_flush_hold(&self) -> Option<HeldStep> {
        self.flush_hold.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The longest life of a token that this server gives, in seconds: that of a session's access token, or that of an
    /// impersonation token (spec 7). A token whose `exp - iat` is longer is refused (review 9, item 5).
    pub(crate) fn longest_life_s(&self) -> i64 {
        i64::from(self.settings.access_token_seconds).max(i64::from(self.settings.impersonation_minutes) * 60)
    }

    /// True when the refresh cookie may exist (spec 4, D2): the public URL is `https`, or its host is local.
    #[must_use]
    pub fn cookie_allowed(&self) -> bool {
        let url = &self.settings.public_url;
        url.scheme() == "https" || matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    }

    /// Refuses a browser when the refresh cookie cannot exist ([`Auth::cookie_allowed`]; spec 4, D2): such a browser gets
    /// no session. [`Auth::prepare_session`] calls it for each session of a sign-in, so no route can miss it. A route
    /// that runs a hash or uses up a one-time token calls it first too, so that the refusal costs and changes nothing.
    ///
    /// # Errors
    ///
    /// `insecure_transport`.
    pub(crate) fn secure_transport(&self, request: &Request<'_>) -> AuthResult<()> {
        if request.browser && !self.cookie_allowed() {
            return Err(AuthError::new(
                "insecure_transport",
                403,
                "a browser signs in only over https or on a local host; this server's public URL is plain http",
            ));
        }
        Ok(())
    }

    /// R1: the config of a sign-in page.
    ///
    /// # Errors
    ///
    /// `storage` when the database cannot be read.
    pub fn config(&self) -> AuthResult<ConfigView> {
        let superusers: i64 = self
            .db
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM users WHERE superuser = 1", [], |row| row.get(0)))
            .map_err(|error| AuthError::storage(format!("the users cannot be read: {error}")))?;
        Ok(ConfigView {
            sign_in_with: match self.settings.sign_in_with {
                SignInWith::Email => "email",
                SignInWith::Username => "username",
            },
            otp: self.settings.otp_enabled,
            password_min_length: self.settings.password_min_length,
            providers: self.provider_views()?,
            setup_required: superusers == 0,
        })
    }

    /// Fills the ended-session set from `_sessions` (spec 9.4) with the rule of [`Auth::forget_after`]: each ended
    /// session that still has an access token before its `exp`, or that ended less than the longest token life ago.
    fn fill_ended_set(&self) -> AuthResult<()> {
        let now = self.timer.now_ms();
        let since = now.saturating_sub(self.longest_life_s().saturating_mul(1000));
        let rows: Vec<(String, i64, i64)> = self
            .db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT id, ended_at, tokens_until FROM _sessions \
                     WHERE ended_at IS NOT NULL AND (tokens_until > ?1 OR ended_at > ?2)",
                )?
                .query_map([now, since], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|error| AuthError::storage(format!("the ended sessions cannot be read: {error}")))?;
        let count = rows.len();
        self.ended.add(rows.into_iter().map(|(id, ended_at, tokens_until)| (id, self.forget_after(ended_at, tokens_until))), now);
        tracing::info!(count, "ended sessions loaded");
        Ok(())
    }

    /// When an ended session can leave the ended-session set: after the latest `exp` of an access token that the
    /// session got (`tokens_until`: the life that the database saw, not the current setting), and not before the
    /// longest token life after the end. Both are times of the clock that checks a token's `exp`, so a clock that goes
    /// back keeps an entry longer, never shorter (the ruling after Task 9; review 9, item 4).
    pub(crate) fn forget_after(&self, ended_at: i64, tokens_until: i64) -> i64 {
        tokens_until.max(ended_at.saturating_add(self.longest_life_s().saturating_mul(1000)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use ferrobase_data::{Database, Options, Schema};

    use super::warn_unheld_owner_role;

    /// The log lines of one test thread.
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Fix round 3, item 1 (ruling R25): a read of the owner check that fails (a database with no `users` and no auth
    /// tables) writes one error event `owner_role_check_failed` and does not stop the start. The twin of the event is
    /// `owner_role_start.rs` (the read passes and writes `owner_role_unheld` or nothing).
    #[test]
    fn a_failed_owner_check_is_logged_and_the_start_goes_on() {
        let dir = ferrobase_testlog::private_tempdir();
        let db = Database::open(&dir.path().join("db"), Schema::default(), Options::default()).expect("open");
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).without_time().finish();
        // The check gives the start nothing to stop on: it returns no value and no error (ruling R25).
        tracing::subscriber::with_default(subscriber, || warn_unheld_owner_role(&db, "owner"));
        let text = String::from_utf8_lossy(&lines.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned();
        let failed: Vec<&str> = text.lines().filter(|line| line.contains("owner_role_check_failed")).collect();
        assert_eq!(failed.len(), 1, "one event: {text}");
        assert!(failed[0].contains("ERROR") && failed[0].contains("auth.firstRole"), "an error event that names the setting: {text}");
        assert!(!text.contains("owner_role_unheld"), "no claim that the role is unheld: {text}");
    }
}
