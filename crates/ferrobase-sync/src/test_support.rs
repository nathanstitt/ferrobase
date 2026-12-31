//! A test server and a WebSocket test client. Compiled only with the `test-support` feature.
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque},
    future::IntoFuture,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// A fixed ULID for a short name: the id of a row or a user in a test.
pub use ferrobase_data::test_id;
use ferrobase_data::{
    Clock, CollectionName, Database, ExpandLimits, Expr, Extent, Group, HookTimer, MAX_SEARCH_OPS, Op, Options, OrderTerm, PackageName,
    Peers, QueryError, Scalar, Schema, SearchSpec, ServerCode, SystemClock, User, Window, WindowEnd, WriteError, condition_from_str,
};
use ferrobase_js::{Bundle, Pool, PoolSettings};
use ferrobase_migrate::{create_statements, run_statements};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    sync::{Notify, oneshot},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config, tungstenite::Message};

use crate::{
    auth::{AuthRefusal, Authenticator, Binding, Identity, Scopes, SessionKind, session_user},
    limits::{HubConfig, Limits},
    protocol::PROTOCOL_VERSION,
    server::{CLOSE_SERVICE_RESTART, Hub, upgrade_on},
    time::Timer,
};

/// The authenticator of the test server (plan decision P1): the sync crate's tests need no auth crate. The token
/// `test:<user id>` is that user in a session of kind `user` with no MFA; `test:<user id>:<kind>:<mfa>:<session>`
/// (`kind` is `user`, `api_token` or `impersonation`; `mfa` is `1` or `0`) sets the session values. The connection is
/// bound to the token's text (a session id, or an API token id for `api_token`), which a test can end. The role is the
/// one that `users` holds; a user with no row is `invalid_token`. An API token has the scopes `read` and `write`.
#[derive(Debug, Default)]
pub struct TestAuthenticator {
    database: Mutex<std::sync::Weak<Database>>,
    state: Mutex<AuthState>,
}

/// The share verifier of the tests (plan 2d-3 Task 13): fixed tokens, each with the claims that a test gave it. A token
/// that it was not given is `invalid_token`; a token at or after its `expires_at` on the test's clock is
/// `token_expired`.
pub struct TestShareVerifier {
    tokens: Mutex<BTreeMap<String, crate::rooms::share::ShareClaims>>,
    /// The clock of the expiry check; `None` for a verifier that does not check the expiry.
    clock: Option<Arc<dyn Clock>>,
}

impl TestShareVerifier {
    /// A verifier with no token, whose expiry reads `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Arc<TestShareVerifier> {
        Arc::new(TestShareVerifier { tokens: Mutex::default(), clock: Some(clock) })
    }

    /// A verifier with no token that does not check the expiry of a claim: a test of the hub's own expiry check.
    #[must_use]
    pub fn ignoring_expiry() -> Arc<TestShareVerifier> {
        Arc::new(TestShareVerifier { tokens: Mutex::default(), clock: None })
    }

    /// Makes `token` verify to `claims`.
    pub fn issue(&self, token: &str, claims: crate::rooms::share::ShareClaims) {
        self.tokens.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(token.to_string(), claims);
    }
}

impl crate::rooms::share::ShareVerifier for TestShareVerifier {
    fn verify(&self, token: &str) -> Result<crate::rooms::share::ShareClaims, AuthRefusal> {
        let claims = self.tokens.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(token).cloned();
        let claims = claims.ok_or(AuthRefusal::InvalidToken)?;
        if self.clock.as_ref().is_some_and(|clock| clock.now_ms() >= claims.expires_at) {
            return Err(AuthRefusal::TokenExpired);
        }
        Ok(claims)
    }
}

/// The kind of a test token of an API token with the scope `read` only ([`TestAuthenticator::read_only_api_token`]).
const READ_ONLY_API_TOKEN: &str = "api_token_read";

/// The kind of a test token of an API token with the scope `write` only ([`TestAuthenticator::write_only_api_token`]).
const WRITE_ONLY_API_TOKEN: &str = "api_token_write";

/// The kind of a test token of an API token with no scope ([`TestAuthenticator::no_scope_api_token`]).
const NO_SCOPE_API_TOKEN: &str = "api_token_none";

/// The kind of a test token of an API token with the scope `admin` only ([`TestAuthenticator::admin_only_api_token`]).
const ADMIN_ONLY_API_TOKEN: &str = "api_token_admin";

/// What a test changed in a [`TestAuthenticator`].
#[derive(Debug, Default)]
struct AuthState {
    ended: BTreeSet<String>,
    disabled: BTreeSet<String>,
    refusals: BTreeMap<String, AuthRefusal>,
    /// The tokens whose identity carries a commit mark ([`TestAuthenticator::mark_session`]).
    marked: BTreeSet<String>,
    /// The sessions whose actor may no longer act ([`TestAuthenticator::end_actor`]).
    actors_gone: BTreeSet<String>,
    issued: Vec<(String, i64)>,
}

impl TestAuthenticator {
    /// The token of `user` in a session of kind `user` with no MFA.
    #[must_use]
    pub fn token(user: &str) -> String {
        format!("test:{user}")
    }

    /// The token of `user` in the session `session` of `kind`, with `mfa`.
    #[must_use]
    pub fn token_with(user: &str, kind: SessionKind, mfa: bool, session: &str) -> String {
        format!("test:{user}:{}:{}:{session}", kind.as_str(), if mfa { "1" } else { "0" })
    }

    /// The token of `user` in the package session `session` that `package` started with `reason`, with no MFA. The
    /// reason has no `:`. A token of kind `package` with no package and reason (from `token_with`) is refused.
    #[must_use]
    pub fn package_token(user: &str, package: &str, reason: &str, session: &str) -> String {
        format!("test:{user}:package:0:{session}:{package}:{reason}")
    }

    /// The API token `token` of `user` with the scope `read` only.
    #[must_use]
    pub fn read_only_api_token(user: &str, token: &str) -> String {
        format!("test:{user}:{READ_ONLY_API_TOKEN}:0:{token}")
    }

    /// The API token `token` of `user` with the scope `write` only.
    #[must_use]
    pub fn write_only_api_token(user: &str, token: &str) -> String {
        format!("test:{user}:{WRITE_ONLY_API_TOKEN}:0:{token}")
    }

    /// The API token `token` of `user` with no scope.
    #[must_use]
    pub fn no_scope_api_token(user: &str, token: &str) -> String {
        format!("test:{user}:{NO_SCOPE_API_TOKEN}:0:{token}")
    }

    /// The API token `token` of `user` with the scope `admin` only.
    #[must_use]
    pub fn admin_only_api_token(user: &str, token: &str) -> String {
        format!("test:{user}:{ADMIN_ONLY_API_TOKEN}:0:{token}")
    }

    /// Sets the database whose `users` rows give the roles. It holds the database weakly, so a restart can close it.
    pub fn set_database(&self, database: &Arc<Database>) {
        *self.database.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(database);
    }

    fn state(&self) -> std::sync::MutexGuard<'_, AuthState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// From now on, `token` is refused with `refusal`: its `hello`, its recheck, and the `token` frame of its session.
    pub fn refuse(&self, token: &str, refusal: AuthRefusal) {
        self.state().refusals.insert(token.to_string(), refusal);
    }

    /// Ends the session (or the API token) of `token`: `session_ended`.
    pub fn end_session(&self, token: &str) {
        self.state().ended.insert(token.to_string());
    }

    /// From now on, the identity of `token` carries a commit mark (its session is `token`), so the hub runs the actor check
    /// before each frame of its connection. Call it before the `hello`.
    pub fn mark_session(&self, token: &str) {
        self.state().marked.insert(token.to_string());
    }

    /// The actor of the marked session `token` may no longer act: the actor check refuses with `session_ended`.
    pub fn end_actor(&self, token: &str) {
        self.state().actors_gone.insert(token.to_string());
    }

    /// Disables `user`: each token of it is `user_disabled`.
    pub fn disable(&self, user: &str) {
        self.state().disabled.insert(user.to_string());
    }

    /// The access tokens that `access_token` gave, in order, with their expiry.
    #[must_use]
    pub fn issued(&self) -> Vec<(String, i64)> {
        self.state().issued.clone()
    }

    /// The parts of a token: the user, the kind, the MFA state, the scopes of an API token, and the package and the
    /// reason of a package session.
    fn parse(token: &str) -> Option<TokenParts<'_>> {
        let all = Scopes { read: true, write: true, admin: false };
        let mut parts = token.strip_prefix("test:")?.split(':');
        let user = parts.next()?;
        let Some(kind) = parts.next() else {
            return Some(TokenParts { user, kind: SessionKind::User, mfa: false, scopes: all, package: None });
        };
        let (kind, scopes) = match kind {
            "user" => (SessionKind::User, all),
            "api_token" => (SessionKind::ApiToken, all),
            READ_ONLY_API_TOKEN => (SessionKind::ApiToken, Scopes { write: false, ..all }),
            WRITE_ONLY_API_TOKEN => (SessionKind::ApiToken, Scopes { read: false, ..all }),
            NO_SCOPE_API_TOKEN => (SessionKind::ApiToken, Scopes::default()),
            ADMIN_ONLY_API_TOKEN => (SessionKind::ApiToken, Scopes { admin: true, ..Scopes::default() }),
            "impersonation" => (SessionKind::Impersonation, all),
            "package" => (SessionKind::Package, all),
            _ => return None,
        };
        let mfa = match parts.next()? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        let _session = parts.next()?;
        let package = match kind {
            SessionKind::Package => Some((parts.next()?, parts.next()?)),
            _ => None,
        };
        parts.next().is_none().then_some(TokenParts { user, kind, mfa, scopes, package })
    }

    /// The role of `user` in `users`, read as `hello`'s old path reads it; `None` with no row.
    fn role_of(&self, user: &str) -> Result<Option<String>, AuthRefusal> {
        let database = self.database.lock().unwrap_or_else(std::sync::PoisonError::into_inner).upgrade();
        let Some(database) = database else { return Err(AuthRefusal::Storage("the test authenticator has no database".into())) };
        let users = CollectionName::parse("users").map_err(|failure| AuthRefusal::Storage(failure.to_string()))?;
        let lookup = User::server(user.into(), String::new());
        let own = Expr::Eq(Box::new(Expr::Field("id".into())), Box::new(Expr::Value(Scalar::Text(user.to_string()))));
        let snapshot =
            database.query(&lookup, &users, Some(&own)).map_err(|failure| AuthRefusal::of_read("the user cannot be read", &failure))?;
        Ok(snapshot.rows.into_iter().next().and_then(|mut row| match row.remove("role") {
            Some(ferrobase_data::Value::Text(role)) => Some(role),
            _ => None,
        }))
    }
}

/// The parts of a test token ([`TestAuthenticator::parse`]).
struct TokenParts<'a> {
    user: &'a str,
    kind: SessionKind,
    mfa: bool,
    scopes: Scopes,
    /// The package and the reason of a package session.
    package: Option<(&'a str, &'a str)>,
}

impl Authenticator for TestAuthenticator {
    fn authenticate(&self, token: &str) -> Result<Identity, AuthRefusal> {
        if let Some(refusal) = self.state().refusals.get(token) {
            return Err(refusal.clone());
        }
        let Some(TokenParts { user, kind, mfa, scopes: token_scopes, package }) = TestAuthenticator::parse(token) else {
            return Err(AuthRefusal::InvalidToken);
        };
        if self.state().ended.contains(token) {
            return Err(AuthRefusal::SessionEnded);
        }
        let Some(role) = self.role_of(user)? else { return Err(AuthRefusal::InvalidToken) };
        if self.state().disabled.contains(user) {
            return Err(AuthRefusal::UserDisabled);
        }
        let (scopes, binding) = match kind {
            SessionKind::ApiToken => (Some(token_scopes), Binding::ApiToken(token.to_string())),
            SessionKind::User | SessionKind::Impersonation | SessionKind::Package => {
                (None, Binding::Session { id: token.to_string(), generation: 0 })
            }
        };
        let (package, reason) = package.map_or((None, None), |(package, reason)| (Some(package.to_string()), Some(reason.to_string())));
        // The sync tests have no auth guard, so a test identity carries no commit mark (a marked write needs the guard),
        // unless the test asked for one with `mark_session` (for the actor check only).
        let mark = self.state().marked.contains(token).then(|| ferrobase_data::CommitMark {
            session: token.to_string(),
            actor: test_id("admin").into(),
            user: user.into(),
        });
        let user = session_user(user.into(), role, kind, mfa, package, reason);
        Ok(Identity { user, kind, mfa, scopes, binding, expires_at: None, mark, user_tag: None })
    }

    /// The binding of a test token is the token text, so its row is the state of that text.
    fn recheck(&self, binding: &Binding) -> Result<Identity, AuthRefusal> {
        match binding {
            Binding::Session { id: token, .. } | Binding::ApiToken(token) => self.authenticate(token),
        }
    }

    fn check_actor(&self, mark: &ferrobase_data::CommitMark) -> Result<(), AuthRefusal> {
        if self.state().actors_gone.contains(&mark.session) { Err(AuthRefusal::SessionEnded) } else { Ok(()) }
    }

    fn access_token(&self, binding: &Binding) -> Result<(String, i64), AuthRefusal> {
        let mut state = self.state();
        let id = match binding {
            Binding::Session { id, .. } | Binding::ApiToken(id) => id,
        };
        if let Some(refusal) = state.refusals.get(id) {
            return Err(refusal.clone());
        }
        if state.ended.contains(id) {
            return Err(AuthRefusal::SessionEnded);
        }
        let n = state.issued.len();
        let issued = (format!("{id}#access-{n}"), 1_700_000_600_000 + i64::try_from(n).unwrap_or(0));
        state.issued.push(issued.clone());
        Ok(issued)
    }
}

/// The longest time that a test waits for an event of the server (a frame, a close, the end of the
/// connections before a restart) before it fails. It is a guard against a hang only, not an assertion about
/// speed: a test never relies on it for a result. A check that nothing comes uses an event: a `ping` whose
/// `pong` is the next message (`Client::expect_nothing_before_pong`).
pub const HANG_GUARD: Duration = Duration::from_secs(60);

/// The name that [`test_id`] made `id` of: the bytes of the hex digits after the first `0`, up to the padding.
///
/// # Panics
///
/// When `id` is not a test id: its digits are not hex, or its bytes are not UTF-8.
#[must_use]
pub fn name_of(id: &str) -> String {
    let bytes: Vec<u8> =
        (1..id.len() - 1).step_by(2).map(|at| u8::from_str_radix(&id[at..at + 2], 16).unwrap()).take_while(|byte| *byte != 0).collect();
    String::from_utf8(bytes).unwrap()
}

/// A server on a free port of 127.0.0.1, with its database in a temporary directory that lives as long as it.
pub struct TestServer {
    /// The port.
    pub port: u16,
    /// The hub, to look at its connections.
    pub hub: Arc<Hub>,
    /// The database, to change it outside the protocol (with `Database::with_writer`).
    pub database: Arc<Database>,
    /// The authenticator of the hub's `hello` tokens.
    pub authenticator: Arc<TestAuthenticator>,
    /// The task that accepts connections.
    serve: Listening,
    /// The hub that the listener gives each upgrade.
    current: CurrentHub,
    /// What `restart` needs to open the database again; none for `serve_again`.
    reopen: Option<Reopen>,
    _dir: tempfile::TempDir,
}

/// The settings of a test server's database, kept for `TestServer::restart`.
struct Reopen {
    parts: Parts,
    /// The hub's limits at the start: a restart keeps them (an aggregate interval of 0, for example).
    limits: Limits,
    clock: Arc<dyn Clock>,
    tombstone_retention: Duration,
    /// The server code of the hub, when the test gave one. A pool keeps the database of the first start for the
    /// primitives of its calls; its guards and hooks run on the database of each write.
    code: Option<Arc<dyn ServerCode>>,
}

/// A clock for the writer (and the job runner) and a [`Timer`] that moves only when the test moves it, in milliseconds
/// since the Unix epoch. A wait of `sleep_until` ends when `advance` or `set` moves the clock to its time or past it.
#[derive(Debug, Clone, Default)]
pub struct TestClock(Arc<ClockState>);

/// The time and the waits of a [`TestClock`].
#[derive(Debug, Default)]
struct ClockState {
    now: AtomicI64,
    /// The sum of the advances, in milliseconds: the time of the monotonic clock, which `set` does not move.
    advanced: AtomicU64,
    /// The start of the monotonic clock.
    origin: OnceLock<Instant>,
    /// The waits, the earliest first.
    sleepers: Mutex<BinaryHeap<Reverse<Sleeper>>>,
    /// Woken when a wait is added, for `sleeping`.
    added: Notify,
}

/// One wait: its time, and the sender that ends it. Ordered by the time only.
#[derive(Debug)]
struct Sleeper {
    at: i64,
    wake: oneshot::Sender<()>,
}

impl PartialEq for Sleeper {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
    }
}

impl Eq for Sleeper {}

impl PartialOrd for Sleeper {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Sleeper {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.at.cmp(&other.at)
    }
}

impl TestClock {
    /// A clock at `ms`.
    #[must_use]
    pub fn at(ms: i64) -> TestClock {
        let clock = TestClock::default();
        clock.0.now.store(ms, Ordering::SeqCst);
        clock
    }

    /// Moves the clock forward by `by`, and ends each wait whose time it reached.
    pub fn advance(&self, by: Duration) {
        self.0.now.fetch_add(i64::try_from(by.as_millis()).expect("a test duration fits i64"), Ordering::SeqCst);
        self.0.advanced.fetch_add(u64::try_from(by.as_millis()).expect("a test duration fits u64"), Ordering::SeqCst);
        self.wake_due();
    }

    /// Sets the clock to `ms`, also back in time, and ends each wait whose time it reached.
    pub fn set(&self, ms: i64) {
        self.0.now.store(ms, Ordering::SeqCst);
        self.wake_due();
    }

    /// Ends when at least `n` waits of `sleep_until` are waiting on this clock (a wait whose future was dropped does
    /// not count). It waits for an event, not for a time: a hang is the caller's guard to catch.
    pub async fn sleeping(&self, n: usize) {
        loop {
            let added = self.0.added.notified();
            tokio::pin!(added);
            added.as_mut().enable();
            if self.waiting() >= n {
                return;
            }
            added.await;
        }
    }

    /// Ends when a wait of `sleep_until` whose time is exactly `at_ms` waits on this clock (a wait whose future was
    /// dropped does not count). Other waits (for example a time limit of a call) do not count. It waits for an event,
    /// not for a time: a hang is the caller's guard to catch.
    pub async fn sleeping_until(&self, at_ms: i64) {
        loop {
            let added = self.0.added.notified();
            tokio::pin!(added);
            added.as_mut().enable();
            let found = self.sleepers().iter().any(|Reverse(sleeper)| sleeper.at == at_ms && !sleeper.wake.is_closed());
            if found {
                return;
            }
            added.await;
        }
    }

    fn sleepers(&self) -> std::sync::MutexGuard<'_, BinaryHeap<Reverse<Sleeper>>> {
        self.0.sleepers.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How many waits of `sleep_until` wait on this clock now (a wait whose future was dropped does not count). A
    /// reading, with no wait: [`TestClock::sleeping`] waits for a count.
    #[must_use]
    pub fn waits(&self) -> usize {
        self.waiting()
    }

    /// The waits whose future is still alive.
    fn waiting(&self) -> usize {
        let mut sleepers = self.sleepers();
        sleepers.retain(|Reverse(sleeper)| !sleeper.wake.is_closed());
        sleepers.len()
    }

    fn wake_due(&self) {
        let now = self.now_ms();
        let mut sleepers = self.sleepers();
        while sleepers.peek().is_some_and(|Reverse(sleeper)| sleeper.at <= now) {
            if let Some(Reverse(sleeper)) = sleepers.pop() {
                // A wait whose future was dropped has no receiver: nothing to end.
                let _ = sleeper.wake.send(());
            }
        }
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.now.load(Ordering::SeqCst)
    }

    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        if self.now_ms() >= at_ms {
            return Box::pin(std::future::ready(()));
        }
        let (wake, woken) = oneshot::channel();
        {
            let mut sleepers = self.sleepers();
            // The waits whose future was dropped go, so the heap does not grow with them.
            sleepers.retain(|Reverse(sleeper)| !sleeper.wake.is_closed());
            sleepers.push(Reverse(Sleeper { at: at_ms, wake }));
        }
        // The clock can have moved between the check and the push.
        self.wake_due();
        self.0.added.notify_waiters();
        Box::pin(async move {
            // The sender is dropped only with the clock: then no time can come, and the wait never ends.
            if woken.await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }
}

impl Timer for TestClock {
    /// A relative wait on the test clock ends at `now + length`: the test moves the clock to end it.
    fn sleep(&self, length: Duration) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let length = i64::try_from(length.as_millis()).unwrap_or(i64::MAX);
        self.sleep_until(self.now_ms().saturating_add(length))
    }

    fn instant(&self) -> Instant {
        *self.0.origin.get_or_init(Instant::now) + Duration::from_millis(self.0.advanced.load(Ordering::SeqCst))
    }
}

impl TestServer {
    /// Adds users with the default role `member` to `users`. Raw SQL on the writer: no commit goes out.
    pub fn add_users(&self, ids: &[String]) {
        let ids = ids.to_vec();
        self.database
            .with_writer(move |conn| {
                for id in ids {
                    conn.execute("INSERT INTO users (id) VALUES (?1)", [id]).unwrap();
                }
            })
            .unwrap();
    }

    /// Adds a user with a role to `users`. Raw SQL on the writer: no commit goes out.
    pub fn add_user_with_role(&self, id: &str, role: &str) {
        let (id, role) = (id.to_string(), role.to_string());
        self.database.with_writer(move |conn| conn.execute("INSERT INTO users (id, role) VALUES (?1, ?2)", [id, role]).unwrap()).unwrap();
    }

    /// Writes a batch as `user`, straight through the database: `ops` is the `ops` array of a `write`
    /// frame. It blocks the calling thread until the commit, so a test on a current-thread runtime can
    /// make several commits before any connection task runs. The commit goes out to the hub as any other.
    ///
    /// # Panics
    ///
    /// When `ops` is not an array of write operations.
    ///
    /// # Errors
    ///
    /// The write's error, such as `rule_denied`.
    pub fn write_as(&self, user: &User, ops: Value) -> Result<u64, WriteError> {
        let ops: Vec<crate::protocol::WriteOp> = serde_json::from_value(ops).unwrap();
        let ops: Vec<Op> = ops.into_iter().map(|op| Op::try_from(op).unwrap()).collect();
        self.database.write(user, ops)
    }

    /// Writes a batch with full authority (no rule applies), as [`TestServer::write_as`] otherwise: for the setup of
    /// a test that is not about rules. A user's update or delete of a row that the user cannot read is `not_found`.
    ///
    /// # Panics
    ///
    /// When `ops` is not an array of write operations.
    ///
    /// # Errors
    ///
    /// The write's error, such as `not_found`.
    pub fn write_full(&self, ops: Value) -> Result<u64, WriteError> {
        let ops: Vec<crate::protocol::WriteOp> = serde_json::from_value(ops).unwrap();
        let ops: Vec<Op> = ops.into_iter().map(|op| Op::try_from(op).unwrap()).collect();
        self.database.write_as(&ferrobase_data::Authority::Full, ops)
    }

    /// A function that writes `ops` with full authority each time it runs and gives the commit sequence, for the action
    /// of a [`FakeCalls`] function (it owns a handle of the database, so it can run inside a call).
    ///
    /// # Panics
    ///
    /// When `ops` is not an array of write operations, and when the function runs and the write fails.
    pub fn full_writer(&self, ops: Value) -> impl Fn() -> u64 + Send + Sync + 'static {
        let database = self.database.clone();
        let ops: Vec<crate::protocol::WriteOp> = serde_json::from_value(ops).unwrap();
        move || {
            let ops: Vec<Op> = ops.iter().cloned().map(|op| Op::try_from(op).unwrap()).collect();
            database.write_as(&ferrobase_data::Authority::Full, ops).unwrap()
        }
    }

    /// The rows of a new snapshot of `address` for `user` with the JSON `filter`, as JSON by `id`: what a
    /// client must hold for that subscription.
    ///
    /// # Panics
    ///
    /// When the address or the filter does not parse.
    ///
    /// # Errors
    ///
    /// The query's error, such as `too_many_rows`.
    pub fn rows_of(&self, user: &User, address: &str, filter: &Value) -> Result<BTreeMap<String, Value>, QueryError> {
        let collection = CollectionName::parse(address).unwrap();
        let filter = filter_of(filter);
        let snapshot = self.database.query(user, &collection, filter.as_ref())?;
        Ok(snapshot.rows.into_iter().map(|row| (id_of(&row_json(&row)), row_json(&row))).collect())
    }

    /// The rows of a new ordered window of `address` for `user`, in the window's order, as JSON: the
    /// JSON `filter`, the `orderBy` JSON `order`, and the end value `until` (the `value` of a snapshot's
    /// `until`; `None` for an open window). What a client must hold for an ordered subscription whose
    /// snapshot had this `until`.
    ///
    /// # Panics
    ///
    /// When the address, the filter, the order or the end value does not parse.
    ///
    /// # Errors
    ///
    /// The query's error, such as `too_many_rows`.
    pub fn window_rows_of(
        &self,
        user: &User,
        address: &str,
        filter: &Value,
        order: &Value,
        until: Option<&Value>,
    ) -> Result<Vec<Value>, QueryError> {
        let collection = CollectionName::parse(address).unwrap();
        let filter = filter_of(filter);
        let order: Vec<OrderTerm> = serde_json::from_value(order.clone()).unwrap();
        let extent = match until {
            Some(value) => Extent::Until(serde_json::from_value::<Scalar>(value.clone()).unwrap()),
            None => Extent::All,
        };
        let snapshot = self.database.query_ordered(user, &collection, filter.as_ref(), &order, &extent)?;
        Ok(snapshot.rows.iter().map(row_json).collect())
    }

    /// The rows of a new query of a live search window (`Database::search_window`, with the budget `MAX_SEARCH_OPS`) of
    /// `address` for `user`, as JSON by `id`: the JSON `filter`, the JSON `search` of a `sub`, the `orderBy` JSON `order`,
    /// and the end value `end` that the client holds (`Held::window_end`; `None` for an open window). What a client must
    /// hold for that search subscription, `_snippets` included.
    ///
    /// # Panics
    ///
    /// When the address, the filter, the search, the order or the end value does not parse, or the search does not pass
    /// `Collection::checked_search`.
    ///
    /// # Errors
    ///
    /// The query's error, such as `too_many_rows`.
    pub fn search_window_rows_of(
        &self,
        user: &User,
        address: &str,
        filter: &Value,
        search: &Value,
        order: &Value,
        end: Option<&Value>,
    ) -> Result<BTreeMap<String, Value>, QueryError> {
        let collection = CollectionName::parse(address).unwrap();
        let filter = filter_of(filter);
        let spec: SearchSpec = serde_json::from_value(search.clone()).unwrap();
        let checked = self.database.schema().collections[&collection].checked_search(&collection, &spec).unwrap();
        let order: Vec<OrderTerm> = serde_json::from_value(order.clone()).unwrap();
        let end = match end {
            Some(value) => WindowEnd::Until(serde_json::from_value::<Scalar>(value.clone()).unwrap()),
            None => WindowEnd::Open,
        };
        let window = Window { order, end };
        let snapshot = self.database.search_window(user, &collection, filter.as_ref(), &checked, &window, MAX_SEARCH_OPS)?;
        Ok(snapshot.rows.into_iter().map(|row| (id_of(&row_json(&row)), row_json(&row))).collect())
    }
}

/// A compiled schema of the package `notes` for the tests of search subscriptions (1d spec, sections 8 and 10). `notes`
/// has a search index of `words` on `title` and `body` and the read rule `private = false OR owner = user.id`; only the
/// owner reads `secret`. `plain` has no search. `tasks` is dependent (a user reads the tasks of the projects that a
/// `members` row of the user names) and has a search index on `title`. `grams` has a search index of `trigram`. Every
/// user may write every row; a project's delete cascades to its members, notes and tasks.
pub const SEARCH_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "projects": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": {} }
        },
        "members": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": null, "delete": {} }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "body": { "type": "text", "required": false },
                "archived": { "type": "bool", "required": true },
                "private": { "type": "bool", "required": true },
                "rank": { "type": "int", "required": true },
                "owner": { "type": "text", "required": true },
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {},
                "update": {},
                "delete": {}
            },
            "search": { "fields": ["title", "body"], "analyzer": "words", "prefixIndex": true }
        },
        "plain": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "tasks": {
            "fields": {
                "title": { "type": "text", "required": true },
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {},
                "update": {},
                "delete": {}
            },
            "search": { "fields": ["title"], "analyzer": "words", "prefixIndex": false }
        },
        "grams": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} },
            "search": { "fields": ["title"], "analyzer": "trigram", "prefixIndex": false }
        }
    }
}"#;

/// The filter of a test, `null` for none. It is read from its text, as the server reads a frame: the
/// test built it with `json!`, which keeps only the last entry of a duplicate key, so a duplicate never
/// reaches this reader.
fn filter_of(filter: &Value) -> Option<Expr> {
    (!filter.is_null()).then(|| condition_from_str(&filter.to_string()).unwrap())
}

fn row_json(row: &ferrobase_data::Row) -> Value {
    serde_json::to_value(row).unwrap()
}

fn id_of(row: &Value) -> String {
    row["id"].as_str().expect("a row has a text id").to_string()
}

/// A compiled schema of the package `notes` with a dependent collection, for the tests of its change
/// feed. `notes` is readable through membership: a note is visible to a user who has a `members` row
/// for the note's project. A user reads the own `members` rows; an `admin` reads every `members` row (a user
/// deletes only a row that the user can read). An `admin` creates and deletes projects
/// and creates and deletes members; a member of a project creates, updates (in the old and in the new
/// project) and deletes its notes. A project's delete cascades to its members and notes, and sets the
/// `origin` of a note that names it to null.
///
/// `threads` is dependent on itself: a row is readable by a user who has a row of the same `thread`. Every
/// user creates and deletes rows.
pub const PROJECTS_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "projects": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": {},
                "create": { "_user": { "role": { "_eq": "admin" } } },
                "update": null,
                "delete": { "_user": { "role": { "_eq": "admin" } } }
            }
        },
        "members": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "user": { "_eq": { "_user": "id" } } }, { "_user": { "role": { "_eq": "admin" } } }] },
                "create": { "_user": { "role": { "_eq": "admin" } } },
                "update": null,
                "delete": { "_user": { "role": { "_eq": "admin" } } }
            }
        },
        "notes": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "origin": { "type": "relation", "target": "projects", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "update": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "delete": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } }
            }
        },
        "threads": {
            "fields": { "thread": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "threads", "_on": { "thread": { "_field": "thread" }, "user": { "_user": "id" } } } },
                "create": {},
                "update": null,
                "delete": {}
            }
        }
    }
}"#;

/// The last sequence number at which a row of each id was deleted, as the test that writes records it
/// (after the commit, before its next write). Ids of different collections must differ.
pub type Deletes = Arc<Mutex<BTreeMap<String, u64>>>;

/// The rows that one connection holds for each of its subscriptions, built from the server's frames as
/// the client's `subset-rows` builds them: a snapshot replaces the rows, a delta upserts its rows and
/// removes its deletes (a delete of a row that is not held does nothing), an insert adds, an update
/// replaces (or adds), a delete removes, and an `error` with a subscription's id releases its rows.
///
/// It also checks the order of the frames: the sequence number of `change` and `commit` frames never
/// goes down; a subscription gets no change at or below the number of its snapshot or delta; an insert never comes for a
/// row that is held; an update never carries a `_version` lower than the held copy's (a row never goes
/// back in time, also inside a burst of commits), unless a row of that id was deleted after the copy came
/// (`deletes`): a row made again with the same id starts at `_version` 1, and one query can read it in
/// place of the delete. An update of a row that is not held and a delete of a row that is not held are
/// counted (the real client takes the first as an insert and ignores the second).
#[derive(Debug, Default)]
pub struct Held {
    /// The rows of each live subscription, as JSON by `id`.
    pub subs: BTreeMap<String, BTreeMap<String, Value>>,
    /// The subscriptions that ended with an `error`, with its code.
    pub ended: BTreeMap<String, String>,
    /// The number of `update` frames for a row that the subscription did not hold.
    pub unknown_updates: usize,
    /// The number of `delete` frames for a row that the subscription did not hold.
    pub unknown_deletes: usize,
    /// The deletes that the test has made, shared with the test's writer; empty when the test deletes nothing.
    pub deletes: Deletes,
    /// For each (sub, id) that is held: the seq of the frame that brought the copy.
    held_since: BTreeMap<(String, String), u64>,
    snapshot_seqs: BTreeMap<String, u64>,
    /// The seq of the last `change` or `commit` frame.
    last_seq: u64,
    last_commit: u64,
    /// The seq of the changes since the last `commit` frame.
    change_seq: Option<u64>,
    /// The client's one number for each subscription (spec section 8): the seq of its snapshot or delta,
    /// raised by each later `commit` frame on the connection that answered it.
    applied: BTreeMap<String, u64>,
    /// The end of each ordered subscription as its last snapshot gave it (`None` for an open window).
    ends: BTreeMap<String, Option<Value>>,
    /// The subscriptions whose answer came on the current connection.
    answered: BTreeSet<String>,
}

impl Held {
    /// A model client that reads the test's deletes from `deletes`.
    #[must_use]
    pub fn with_deletes(deletes: Deletes) -> Held {
        Held { deletes, ..Held::default() }
    }

    /// Starts a new connection: the rows and the numbers stay (a `delta` applies to them, a `snapshot`
    /// replaces them). The order rules start again, as they are rules of one connection: the changes of a
    /// commit whose `commit` frame did not come are forgotten, and no subscription has its answer yet.
    pub fn reconnect(&mut self) {
        self.change_seq = None;
        self.last_seq = 0;
        self.last_commit = 0;
        self.snapshot_seqs.clear();
        self.answered.clear();
    }

    /// The number that the client sends as `since` for `sub` after a reconnect: the last commit that it
    /// applied for it, or none before its first answer.
    #[must_use]
    pub fn applied(&self, sub: &str) -> Option<u64> {
        self.applied.get(sub).copied()
    }

    /// The end of the window of the ordered subscription `sub` from its last snapshot: `Some(None)` for an
    /// open window, `None` before its first snapshot.
    #[must_use]
    pub fn window_end(&self, sub: &str) -> Option<Option<&Value>> {
        self.ends.get(sub).map(Option::as_ref)
    }

    /// Forgets the numbers of every subscription, as the client does on a `ready` with `resumed: false`.
    pub fn forget_numbers(&mut self) {
        self.applied.clear();
    }

    /// Applies one frame from the server.
    ///
    /// # Panics
    ///
    /// When the frame breaks an order rule of the protocol (see the type).
    pub fn apply(&mut self, message: &Value) {
        let sub = message["sub"].as_str().map(str::to_string);
        match message["t"].as_str() {
            Some("snapshot") => {
                let sub = sub.expect("a snapshot has a sub");
                let rows: BTreeMap<String, Value> =
                    message["rows"].as_array().expect("a snapshot has rows").iter().map(|row| (id_of(row), row.clone())).collect();
                let seq = message["seq"].as_u64().expect("a snapshot has a seq");
                self.snapshot_seqs.insert(sub.clone(), seq);
                self.applied.insert(sub.clone(), seq);
                self.answered.insert(sub.clone());
                self.ends.insert(sub.clone(), message.get("until").map(|until| until["value"].clone()));
                self.held_since.retain(|(held_sub, _), _| *held_sub != sub);
                self.held_since.extend(rows.keys().map(|id| ((sub.clone(), id.clone()), seq)));
                self.subs.insert(sub, rows);
            }
            Some("delta") => {
                let sub = sub.expect("a delta has a sub");
                let seq = message["seq"].as_u64().expect("a delta has a seq");
                let since = message["since"].as_u64().expect("a delta has a since");
                assert!(since <= seq, "a delta from {since} to {seq}: {message}");
                let rows = message["rows"].as_array().expect("a delta has rows");
                let deletes = message["deletes"].as_array().expect("a delta has deletes");
                let ids: Vec<String> = rows.iter().map(id_of).collect();
                assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "the rows of a delta come in id order: {message}");
                let deleted: Vec<&str> = deletes.iter().map(|id| id.as_str().expect("a delete is an id")).collect();
                assert!(deleted.iter().all(|id| !ids.iter().any(|row| row == id)), "an id is a row and a delete: {message}");
                self.snapshot_seqs.insert(sub.clone(), seq);
                self.applied.insert(sub.clone(), seq);
                self.answered.insert(sub.clone());
                let held = self.subs.entry(sub.clone()).or_default();
                for row in rows {
                    held.insert(id_of(row), row.clone());
                    self.held_since.insert((sub.clone(), id_of(row)), seq);
                }
                for id in deleted {
                    held.remove(id);
                    self.held_since.remove(&(sub.clone(), id.to_string()));
                }
            }
            Some("change") => {
                let sub = sub.expect("a change has a sub");
                let seq = message["seq"].as_u64().expect("a change has a seq");
                assert!(seq >= self.last_seq, "a change of seq {seq} after a frame of seq {}: {message}", self.last_seq);
                assert!(seq > self.last_commit, "a change of seq {seq} after the commit of seq {}: {message}", self.last_commit);
                assert!(self.change_seq.is_none_or(|first| first == seq), "changes of two seqs before one commit: {message}");
                self.change_seq = Some(seq);
                self.last_seq = seq;
                let snapshot_seq =
                    self.snapshot_seqs.get(&sub).copied().unwrap_or_else(|| panic!("a change before the snapshot: {message}"));
                assert!(seq > snapshot_seq, "a change at or below the snapshot's seq {snapshot_seq}: {message}");
                let rows = self.subs.get_mut(&sub).unwrap_or_else(|| panic!("a change for a subscription that is not live: {message}"));
                match message["event"].as_str() {
                    Some("insert") => {
                        let row = &message["row"];
                        assert!(rows.insert(id_of(row), row.clone()).is_none(), "an insert of a row that is held: {message}");
                        self.held_since.insert((sub, id_of(row)), seq);
                    }
                    Some("update") => {
                        let row = &message["row"];
                        let id = id_of(row);
                        if let Some(old) = rows.get(&id) {
                            let (before, after) = (old["_version"].as_u64(), row["_version"].as_u64());
                            let since = self.held_since.get(&(sub.clone(), id.clone())).copied().unwrap_or_default();
                            let deleted = self.deletes.lock().unwrap().get(&id).copied();
                            assert!(
                                after >= before || deleted.is_some_and(|deleted| deleted > since),
                                "an update back in time, from _version {before:?} (held since seq {since}) to {after:?}, last delete {deleted:?}: {message}"
                            );
                        }
                        if rows.insert(id.clone(), row.clone()).is_none() {
                            self.unknown_updates += 1;
                        }
                        self.held_since.insert((sub, id), seq);
                    }
                    Some("delete") => {
                        let id = message["id"].as_str().expect("a delete has an id");
                        if rows.remove(id).is_none() {
                            self.unknown_deletes += 1;
                        }
                        self.held_since.remove(&(sub, id.to_string()));
                    }
                    _ => panic!("an unknown event: {message}"),
                }
            }
            Some("commit") => {
                let seq = message["seq"].as_u64().expect("a commit has a seq");
                assert!(seq > self.last_commit, "a commit of seq {seq} after the commit of seq {}", self.last_commit);
                assert!(seq >= self.last_seq, "a commit of seq {seq} after a change of seq {}", self.last_seq);
                if let Some(change_seq) = self.change_seq.take() {
                    assert_eq!(change_seq, seq, "the changes before the commit of seq {seq} carry seq {change_seq}");
                }
                self.last_commit = seq;
                self.last_seq = seq;
                // Every change of this commit came before this frame.
                for sub in &self.answered {
                    if let Some(applied) = self.applied.get_mut(sub) {
                        *applied = (*applied).max(seq);
                    }
                }
            }
            Some("error") => {
                if let Some(id) = message["id"].as_str()
                    && self.subs.remove(id).is_some()
                {
                    self.applied.remove(id);
                    self.ends.remove(id);
                    self.answered.remove(id);
                    self.ended.insert(id.to_string(), message["code"].as_str().unwrap_or_default().to_string());
                }
            }
            _ => {}
        }
    }
}

/// The rows that a client gets for ONE subscription with `expand` (spec sections 10.3 and 10.4): the root rows,
/// and for each node (by `path`) the rows and the capped parents of the last `expanded` of a `snapshot`. It is
/// built from the server's frames: a `snapshot` replaces the root and every node; a `change` changes the root.
/// The nodes are a prefetch, not live: the server keeps no node, so after a `change` they are the nodes of the
/// last snapshot, and only the root follows the commits.
///
/// [`ExpandModel::fresh`] gives a new evaluation (`Database::query_expanded`) for the user: the root equals the
/// held root after each `commit` frame, and the whole model equals the model of a snapshot at the current
/// sequence number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExpandModel {
    /// The root rows, as JSON by `id`.
    pub root: BTreeMap<String, Value>,
    /// The nodes, by path.
    pub nodes: BTreeMap<String, ModelNode>,
}

/// The rows of one node of an [`ExpandModel`] and its capped parents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelNode {
    /// The rows, as JSON by `id`.
    pub rows: BTreeMap<String, Value>,
    /// The capped parents (always empty for a forward node).
    pub capped: BTreeSet<String>,
}

impl ExpandModel {
    /// Applies one frame of the server, when it is for `sub`; other frames are ignored.
    ///
    /// # Panics
    ///
    /// When a `snapshot` has no `expanded`, or a `change` has an unknown event.
    pub fn apply(&mut self, sub: &str, frame: &Value) {
        // An `error` names its subscription in `id`; every other frame of a subscription in `sub`.
        let named = if frame["t"] == "error" { &frame["id"] } else { &frame["sub"] };
        if named != sub {
            return;
        }
        match frame["t"].as_str() {
            Some("snapshot") => {
                let by_id = |rows: &Value| -> BTreeMap<String, Value> {
                    rows.as_array().expect("rows are a list").iter().map(|row| (id_of(row), row.clone())).collect()
                };
                self.root = by_id(&frame["rows"]);
                self.nodes = frame["expanded"]
                    .as_array()
                    .expect("a snapshot of a sub with expand has expanded")
                    .iter()
                    .map(|node| {
                        let capped = node.get("capped").map_or_else(BTreeSet::new, |capped| {
                            capped.as_array().expect("capped is a list").iter().map(|id| id.as_str().expect("an id").to_string()).collect()
                        });
                        (node["path"].as_str().expect("a node has a path").to_string(), ModelNode { rows: by_id(&node["rows"]), capped })
                    })
                    .collect();
            }
            Some("change") => match frame["event"].as_str() {
                Some("insert" | "update") => {
                    let row = &frame["row"];
                    self.root.insert(id_of(row), row.clone());
                }
                Some("delete") => {
                    self.root.remove(frame["id"].as_str().expect("a delete has an id"));
                }
                _ => panic!("an unknown event: {frame}"),
            },
            Some("error") => {
                *self = ExpandModel::default();
            }
            _ => {}
        }
    }

    /// What a snapshot gives for a subscription of `address` for `user` with the JSON `filter`, the optional
    /// ordered window (`orderBy` JSON and the `Extent` that its snapshot fixed), the `expand` paths and the
    /// cap of a back node: a new `Database::query_expanded`, keyed as the model is.
    ///
    /// # Panics
    ///
    /// When an argument does not parse or the query fails.
    #[must_use]
    pub fn fresh(
        database: &Database,
        user: &User,
        address: &str,
        filter: &Value,
        window: Option<(&Value, Extent)>,
        paths: &[&str],
        cap: usize,
    ) -> ExpandModel {
        ExpandModel::try_fresh(database, user, address, filter, window, paths, cap).unwrap()
    }

    /// As [`ExpandModel::fresh`], with the query's refusal (such as `too_many_rows`) as the error.
    ///
    /// # Panics
    ///
    /// When an argument does not parse or a path is refused.
    ///
    /// # Errors
    ///
    /// The error of `Database::query_expanded`.
    pub fn try_fresh(
        database: &Database,
        user: &User,
        address: &str,
        filter: &Value,
        window: Option<(&Value, Extent)>,
        paths: &[&str],
        cap: usize,
    ) -> Result<ExpandModel, QueryError> {
        let collection = CollectionName::parse(address).unwrap();
        let filter = filter_of(filter);
        let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
        let plan = database.schema().expand_plan(&collection, &paths).unwrap();
        let order: Option<(Vec<OrderTerm>, Extent)> =
            window.map(|(order, extent)| (serde_json::from_value(order.clone()).unwrap(), extent));
        let order_ref = order.as_ref().map(|(terms, extent)| (terms.as_slice(), extent));
        let limits = ExpandLimits { back_relation_rows: cap, ..ExpandLimits::default() };
        let answer = database.query_expanded(user, &collection, filter.as_ref(), order_ref, &plan, limits)?;
        let by_id = |rows: &[ferrobase_data::Row]| -> BTreeMap<String, Value> {
            rows.iter().map(|row| (id_of(&row_json(row)), row_json(row))).collect()
        };
        Ok(ExpandModel {
            root: by_id(&answer.rows),
            // A node that the answer left out (spec section 10.4) has no entry, as in the snapshot frame.
            nodes: answer
                .nodes
                .iter()
                .map(|rows| {
                    let capped = rows.capped.iter().map(ToString::to_string).collect();
                    (plan.nodes()[rows.node].path.clone(), ModelNode { rows: by_id(&rows.rows), capped })
                })
                .collect(),
        })
    }
}

/// The groups that one connection holds for each of its live aggregates, built from the server's frames as
/// the client's `ferrobaseAggregate` builds them: an `aggSnapshot` replaces the groups of its aggregate, an
/// `aggChange` upserts its groups and removes the keys of its deletes, and an `error` with an aggregate's id
/// ends the aggregate (its groups stay, as the client keeps them).
///
/// It also checks the rules of the protocol for one aggregate: an `aggChange` comes only after the
/// aggregate's `aggSnapshot` on the same connection; the `seq` of the frames of one aggregate on one
/// connection never goes down, and that of an `aggChange` rises; a delete names a group that is held; no frame
/// comes for an aggregate after its `error`.
#[derive(Debug, Default)]
pub struct HeldAggregates {
    /// The groups of each aggregate: the JSON text of the group's key to the JSON object of its values.
    pub groups: BTreeMap<String, BTreeMap<String, Value>>,
    /// The aggregates that ended with an `error`, with its code.
    pub ended: BTreeMap<String, String>,
    /// The `seq` of the last `aggSnapshot` or `aggChange` of each aggregate on the current connection.
    seqs: BTreeMap<String, u64>,
}

impl HeldAggregates {
    /// Starts a new connection: the groups stay until the new `aggSnapshot` replaces them; the order rules
    /// start again, as they are rules of one connection.
    pub fn reconnect(&mut self) {
        self.seqs.clear();
    }

    /// The `seq` of the last `aggSnapshot` or `aggChange` of `agg` on the current connection.
    #[must_use]
    pub fn seq(&self, agg: &str) -> Option<u64> {
        self.seqs.get(agg).copied()
    }

    /// Applies one frame of the server; returns the id of the aggregate that it was for (`None` for a frame
    /// that is not an aggregate's: an `error` with no id or the id of no aggregate that `agg` names).
    ///
    /// # Panics
    ///
    /// When the frame breaks a rule of the type's list.
    pub fn apply(&mut self, frame: &Value) -> Option<String> {
        let kind = frame["t"].as_str();
        let id = match kind {
            Some("aggSnapshot" | "aggChange") => frame["agg"].as_str().expect("an aggregate frame has an agg").to_string(),
            Some("error") => frame["id"].as_str()?.to_string(),
            _ => return None,
        };
        assert!(!self.ended.contains_key(&id), "a frame for the aggregate {id} after its error: {frame}");
        let key = |group: &Value| group["key"].to_string();
        match kind {
            Some("aggSnapshot") => {
                let seq = frame["seq"].as_u64().expect("an aggSnapshot has a seq");
                assert!(
                    self.seqs.get(&id).is_none_or(|last| *last <= seq),
                    "an aggSnapshot of seq {seq} after a frame of a higher seq: {frame}"
                );
                let groups = frame["groups"].as_array().expect("an aggSnapshot has groups");
                self.groups.insert(id.clone(), groups.iter().map(|group| (key(group), group["values"].clone())).collect());
                self.seqs.insert(id.clone(), seq);
            }
            Some("aggChange") => {
                let seq = frame["seq"].as_u64().expect("an aggChange has a seq");
                let last = self.seqs.get(&id).copied().unwrap_or_else(|| panic!("an aggChange before the aggSnapshot of {id}: {frame}"));
                assert!(seq > last, "an aggChange of seq {seq} after a frame of seq {last} for {id}: {frame}");
                let held = self.groups.entry(id.clone()).or_default();
                for group in frame["upserts"].as_array().expect("an aggChange has upserts") {
                    held.insert(key(group), group["values"].clone());
                }
                for deleted in frame["deletes"].as_array().expect("an aggChange has deletes") {
                    assert!(held.remove(&deleted.to_string()).is_some(), "a delete of a group that {id} does not hold: {frame}");
                }
                self.seqs.insert(id.clone(), seq);
            }
            _ => {
                if !self.groups.contains_key(&id) && !self.seqs.contains_key(&id) {
                    // The error of something else: a subscription or a write.
                    return None;
                }
                self.ended.insert(id.clone(), frame["code"].as_str().unwrap_or_default().to_string());
            }
        }
        Some(id)
    }

    /// Marks `agg` as an aggregate of this connection whose `agg` was sent: an `error` with its id ends it,
    /// also before its first `aggSnapshot`.
    pub fn sent(&mut self, agg: &str) {
        self.groups.entry(agg.to_string()).or_default();
    }

    /// The groups that `agg` holds, as groups of the data layer, in no order.
    ///
    /// # Panics
    ///
    /// When a held key or value is not a scalar.
    #[must_use]
    pub fn groups_of(&self, agg: &str) -> Vec<Group> {
        let Some(held) = self.groups.get(agg) else { return Vec::new() };
        held.iter()
            .map(|(key, values)| Group {
                key: serde_json::from_str(key).expect("a held key is a JSON array of scalars"),
                values: serde_json::from_value(values.clone()).expect("held values are scalars by name"),
            })
            .collect()
    }
}

/// The package of the test server's schema: its collections have the addresses `notes/<collection>`.
pub const PACKAGE: &str = "notes";

/// The compiled core schema: the `users` collection with the fields of part 1c, `deleted` and `demo_package`, the group
/// collections `user_groups` and `group_members`, `app_passwords`, and `audit`. It must equal `crates/ferrobase/core/schema.compiled.json`;
/// a test of the `ferrobase` crate compares them. The private fields' rules and the group write rules keep the marker
/// `$managerRoles` (no role equals it), so the test server has no manager roles and no group writer.
pub const CORE_SCHEMA: &str = r#"{"formatVersion":7,"collections":{"users":{"fields":{"name":{"type":"text","required":true,"default":""},"role":{"type":"text","required":true,"default":"member","read":{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}},"email":{"type":"text","required":false,"read":{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}},"username":{"type":"text","required":false,"read":{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}},"email_verified":{"type":"bool","required":true,"default":false,"read":{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}},"disabled":{"type":"bool","required":true,"default":false,"read":{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}},"superuser":{"type":"bool","required":true,"default":false,"read":{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}},"deleted":{"type":"bool","required":true,"default":false},"demo_package":{"type":"text","required":false,"read":{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}}},"indexes":[{"fields":["role","id"],"unique":false}],"rules":{"read":{},"create":null,"update":null,"delete":null}},"user_groups":{"fields":{"name":{"type":"text","required":true},"description":{"type":"text","required":false}},"indexes":[{"fields":["name"],"unique":true}],"rules":{"read":{"_user":{"role":{"_neq":"guest"}}},"create":{"_user":{"role":{"_in":["$managerRoles"]}}},"update":{"_user":{"role":{"_in":["$managerRoles"]}}},"delete":{"_user":{"role":{"_in":["$managerRoles"]}}}}},"group_members":{"fields":{"group_id":{"type":"relation","target":"user_groups","onDelete":"cascade","required":true},"user":{"type":"relation","target":"users","onDelete":"cascade","required":true}},"indexes":[{"fields":["group_id","user"],"unique":true},{"fields":["user"],"unique":false}],"rules":{"read":{"_user":{"role":{"_neq":"guest"}}},"create":{"_user":{"role":{"_in":["$managerRoles"]}}},"update":{"_user":{"role":{"_in":["$managerRoles"]}}},"delete":{"_user":{"role":{"_in":["$managerRoles"]}}}}},"app_passwords":{"fields":{"user":{"type":"relation","target":"users","onDelete":"cascade","required":true},"name":{"type":"text","required":true},"scopes":{"type":"text","required":true},"created":{"type":"date","required":true},"last_used":{"type":"date","required":false}},"indexes":[{"fields":["user"],"unique":false}],"rules":{"read":{"user":{"_eq":{"_user":"id"}}},"create":null,"update":null,"delete":{"user":{"_eq":{"_user":"id"}}}}},"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_auditTarget":{}},"create":null,"update":null,"delete":null}}}}"#;

/// The names of the users that the test server has in `users`. The id of each is [`test_id`] of its name.
pub const USERS: [&str; 2] = ["alice", "bob"];

/// Serves a new database on a free port. `schema_json` is the compiled schema of the package `notes`;
/// the server's schema is it merged with the core schema. The tables are made by the canonical DDL
/// of `ferrobase-migrate`, and `users` holds [`USERS`].
pub async fn start(schema_json: &str) -> TestServer {
    start_with_hub(schema_json, Hub::new(), TEST_SCHEMA_VERSION).await
}

/// Like `start`, with `code` as the server code of the hub: a client batch runs its guards and hooks on it.
pub async fn start_with_server_code(schema_json: &str, code: Arc<dyn ServerCode>) -> TestServer {
    let server = start(schema_json).await;
    server.hub.attach_server_code(code.clone());
    server.with_code(code)
}

/// Like `start`, with a pool of server code: `bundle` is the text of the ES module (`server/index.js`) and `settings`
/// the settings of the pool. The pool is attached to the database and is the server code of the hub. The commits of
/// the database go to the hub, then to the `after` listener of the pool, as `serve` gives them.
///
/// # Panics
///
/// When the pool does not start.
pub async fn start_with_pool(schema_json: &str, bundle: &str, settings: PoolSettings) -> (TestServer, Arc<Pool>) {
    let bundle = Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), bundle, None, "test-server");
    let parts = single(schema_json);
    let schema = Arc::new(test_schema(&parts));
    let pool = match ferrobase_spawn::spawn_blocking(move || Pool::start(bundle, schema, settings)).await.unwrap() {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    let server =
        start_with_options(&parts, Hub::new(), TEST_SCHEMA_VERSION, retention, Arc::new(SystemClock), None, Some((&pool, None))).await;
    pool.attach(server.database.clone());
    server.hub.attach_server_code(pool.clone());
    (server.with_code(pool.clone()), pool)
}

/// Like `start_with_pool`, with a whole `bundle` (a built module and its source map), the writer's clock `clock`
/// (also the clock of a job runner), and `timer`, the clock of the limits of the hooks and of the calls of the pool.
///
/// # Panics
///
/// When the pool does not start.
pub async fn start_with_bundle(
    schema_json: &str,
    bundle: Bundle,
    settings: PoolSettings,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn HookTimer>,
) -> (TestServer, Arc<Pool>) {
    start_with_bundle_of(&[(PACKAGE, schema_json)], bundle, settings, clock, timer).await
}

/// As [`start_with_bundle`], with the schema of each package of `schemas` (the package and its compiled schema).
///
/// # Panics
///
/// When the pool does not start.
pub async fn start_with_bundle_of(
    schemas: &[(&str, &str)],
    bundle: Bundle,
    settings: PoolSettings,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn HookTimer>,
) -> (TestServer, Arc<Pool>) {
    let packages: Vec<Part> =
        schemas.iter().map(|(package, json)| ((*package).to_string(), (*json).to_string(), Peers::default())).collect();
    let parts = Parts { packages, managers: Vec::new() };
    let schema = Arc::new(test_schema(&parts));
    let pool_timer = timer.clone();
    let pool = match ferrobase_spawn::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, pool_timer)).await.unwrap() {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    let server = start_with_options(&parts, Hub::new(), TEST_SCHEMA_VERSION, retention, clock, None, Some((&pool, Some(timer)))).await;
    pool.attach(server.database.clone());
    server.hub.attach_server_code(pool.clone());
    (server.with_code(pool.clone()), pool)
}

/// The schema version that `start` gives the hub. The real server computes it (a hash); a test server needs a fixed one.
pub const TEST_SCHEMA_VERSION: &str = "00112233445566778899aabbccddeeff";

/// Like `start`, with the schema version `schema_version` for the hub.
pub async fn start_with_schema_version(schema_json: &str, schema_version: &str) -> TestServer {
    start_with_hub(schema_json, Hub::new(), schema_version).await
}

/// Like `start`, with a hub whose connections buffer at most `commits` commits each.
pub async fn start_with_commit_buffer(schema_json: &str, commits: usize) -> TestServer {
    start_with_hub(schema_json, Hub::with_commit_buffer(commits), TEST_SCHEMA_VERSION).await
}

/// Like `start`, with a hub whose change-feed queries run at most `feed_queries` at a time.
pub async fn start_with_feed_permits(schema_json: &str, feed_queries: usize) -> TestServer {
    start_with_hub(schema_json, Hub::with_limits(crate::server::COMMIT_BUFFER, feed_queries), TEST_SCHEMA_VERSION).await
}

/// Like `start`, with a hub whose queries of `sub` run at most `sub_queries` at a time.
pub async fn start_with_sub_queries(schema_json: &str, sub_queries: usize) -> TestServer {
    start_with_hub(schema_json, Hub::with_sub_queries(sub_queries), TEST_SCHEMA_VERSION).await
}

/// Like `start`, with a hub of this configuration. The database keeps write keys for `config.write_key_retention`.
pub async fn start_with_config(schema_json: &str, config: HubConfig) -> TestServer {
    let retention = config.write_key_retention;
    start_with_options(&single(schema_json), Hub::with_config(config), TEST_SCHEMA_VERSION, retention, Arc::new(SystemClock), None, None)
        .await
}

/// Like `start`, with a hub whose dirty aggregates run again `interval` after their last query
/// (`Limits::aggregate_interval`). `Duration::ZERO` runs them at the first free turn of the connection's loop.
pub async fn start_with_aggregate_interval(schema_json: &str, interval: Duration) -> TestServer {
    let limits = Limits { aggregate_interval: interval, ..Limits::default() };
    start_with_config(schema_json, HubConfig { limits, ..HubConfig::default() }).await
}

/// Like `start_with_config`, with the clock `clock` for the writer and the hub (the park time, the transfer times and the
/// binary bucket of the Yjs rooms). [`TestServer::restart`] opens the database again with the same settings.
pub async fn start_with_config_and_clock(schema_json: &str, config: HubConfig, clock: TestClock) -> TestServer {
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    start_with_options(&single(schema_json), Hub::with_config(config), TEST_SCHEMA_VERSION, retention, Arc::new(clock), None, None).await
}

/// Like `start`, with a hub whose connections collect the change signals for `window` (`Limits::signal_window`).
/// With a long window, `Hub::end_signal_windows` ends each open one.
pub async fn start_with_signal_window(schema_json: &str, window: Duration) -> TestServer {
    let limits = Limits { signal_window: window, ..Limits::default() };
    start_with_config(schema_json, HubConfig { limits, ..HubConfig::default() }).await
}

/// Like `start`, with a hub whose back-relation nodes keep at most `cap` children for each parent
/// (`Limits::expand`).
pub async fn start_with_back_relation_rows(schema_json: &str, cap: usize) -> TestServer {
    let limits = Limits { expand: ExpandLimits { back_relation_rows: cap, ..ExpandLimits::default() }, ..Limits::default() };
    start_with_config(schema_json, HubConfig { limits, ..HubConfig::default() }).await
}

/// A gate that holds the calls of one function name of a [`FakeCalls`]: a call that reaches it waits until a test
/// lets it pass. A test waits on the gate (an event), never on a time.
#[derive(Clone)]
pub struct Gate {
    permits: Arc<tokio::sync::Semaphore>,
    reached: Arc<tokio::sync::watch::Sender<usize>>,
    /// The calls that were dropped (aborted) while they waited at the gate.
    dropped: Arc<tokio::sync::watch::Sender<usize>>,
}

/// Counts a call that is dropped while it waits at a [`Gate`]; `pass` disarms it when the call passes.
struct WaitAtGate<'a>(Option<&'a tokio::sync::watch::Sender<usize>>);

impl Drop for WaitAtGate<'_> {
    fn drop(&mut self) {
        if let Some(dropped) = self.0 {
            dropped.send_modify(|count| *count += 1);
        }
    }
}

impl Gate {
    fn new() -> Gate {
        Gate {
            permits: Arc::new(tokio::sync::Semaphore::new(0)),
            reached: Arc::new(tokio::sync::watch::Sender::new(0)),
            dropped: Arc::new(tokio::sync::watch::Sender::new(0)),
        }
    }

    /// Waits until `n` calls were dropped while they waited at the gate: their task was aborted (with `HANG_GUARD` as the
    /// limit of a hang).
    ///
    /// # Panics
    ///
    /// When they are not dropped within `HANG_GUARD`.
    pub async fn wait_dropped(&self, n: usize) {
        let mut dropped = self.dropped.subscribe();
        let waiting = dropped.wait_for(|count| *count >= n);
        if tokio::time::timeout(HANG_GUARD, waiting).await.is_err() {
            panic!("{n} calls were not dropped at the gate");
        }
    }

    /// Lets one waiting call pass (or the next one to come).
    pub fn release(&self) {
        self.permits.add_permits(1);
    }

    /// Lets each call pass, those that wait and those that come.
    pub fn open(&self) {
        self.permits.add_permits(tokio::sync::Semaphore::MAX_PERMITS / 2);
    }

    /// Waits until `n` calls have reached the gate (with `HANG_GUARD` as the limit of a hang).
    ///
    /// # Panics
    ///
    /// When they do not come within `HANG_GUARD`.
    pub async fn wait_reached(&self, n: usize) {
        let mut reached = self.reached.subscribe();
        let waiting = reached.wait_for(|count| *count >= n);
        if tokio::time::timeout(HANG_GUARD, waiting).await.is_err() {
            panic!("{n} calls did not reach the gate");
        }
    }

    async fn pass(&self) {
        self.reached.send_modify(|count| *count += 1);
        let mut waiting = WaitAtGate(Some(&self.dropped));
        if let Ok(permit) = self.permits.acquire().await {
            permit.forget();
        }
        waiting.0 = None;
    }
}

/// The record of a [`FakeCalls`]: one entry for each call it ran.
#[derive(Default)]
struct FakeState {
    answers: BTreeMap<String, (crate::calls::FunctionScope, crate::calls::CallAnswer)>,
    gates: BTreeMap<String, Gate>,
    requests: Vec<(String, String, Value)>,
    users: Vec<String>,
    actions: BTreeMap<String, Action>,
}

/// The work of a function of a [`FakeCalls`] that makes its own answer, such as a write.
type Action = Arc<dyn Fn() -> crate::calls::CallAnswer + Send + Sync>;

/// A call service for tests: a function has a name, a scope and a fixed answer, and can have a [`Gate`]. It records each
/// request that it runs, without the token.
#[derive(Default)]
pub struct FakeCalls {
    state: Mutex<FakeState>,
}

impl FakeCalls {
    /// A service with no function.
    #[must_use]
    pub fn new() -> Arc<FakeCalls> {
        Arc::new(FakeCalls::default())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Makes the function `name` with `scope`, which answers `answer` to each call.
    pub fn answer(&self, name: &str, scope: crate::calls::FunctionScope, answer: crate::calls::CallAnswer) {
        self.state().answers.insert(name.to_string(), (scope, answer));
    }

    /// Makes the function `name` with `scope`, whose each call runs `action` (after its gate) and answers what it
    /// returns: the action can write to the database and answer with the commit sequence.
    pub fn act(
        &self,
        name: &str,
        scope: crate::calls::FunctionScope,
        action: impl Fn() -> crate::calls::CallAnswer + Send + Sync + 'static,
    ) {
        let mut state = self.state();
        state.answers.insert(name.to_string(), (scope, crate::calls::CallAnswer::of(Ok(Value::Null), None)));
        state.actions.insert(name.to_string(), Arc::new(action));
    }

    /// The gate of the function `name`: its calls wait at it, after they are recorded.
    #[must_use]
    pub fn gate(&self, name: &str) -> Gate {
        self.state().gates.entry(name.to_string()).or_insert_with(Gate::new).clone()
    }

    /// Each request that ran: (name, call id, args), in order.
    #[must_use]
    pub fn requests(&self) -> Vec<(String, String, Value)> {
        self.state().requests.clone()
    }

    /// The user id of each request that ran, in the order of [`FakeCalls::requests`].
    #[must_use]
    pub fn request_users(&self) -> Vec<String> {
        self.state().users.clone()
    }
}

impl crate::calls::Calls for FakeCalls {
    fn function(&self, name: &str) -> Option<crate::calls::FunctionScope> {
        self.state().answers.get(name).map(|(scope, _)| *scope)
    }

    fn call(&self, request: crate::calls::CallRequest) -> crate::calls::CallFuture {
        let (gate, answer, action) = {
            let mut state = self.state();
            state.requests.push((request.name.clone(), request.call_id.clone(), request.args.clone()));
            state.users.push(request.user.id.as_str().to_string());
            (
                state.gates.get(&request.name).cloned(),
                state.answers.get(&request.name).map(|(_, answer)| answer.clone()),
                state.actions.get(&request.name).cloned(),
            )
        };
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.pass().await;
            }
            if let Some(action) = action {
                return action();
            }
            answer.unwrap_or_else(|| {
                let refusal = crate::protocol::ErrorBody::new("unknown_function", "this server has no function with that name".into());
                crate::calls::CallAnswer::of(Err(refusal), None)
            })
        })
    }
}

/// Like `start`, with `calls` as the call service of the hub.
pub async fn start_with_calls(schema_json: &str, calls: Arc<dyn crate::calls::Calls>) -> TestServer {
    let server = start(schema_json).await;
    server.hub.attach_calls(calls);
    server
}

/// One run of a function rule that a [`FakeChannels`] saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeDecision {
    /// The channel, with no key.
    pub channel: String,
    /// The key of the subscription.
    pub key: Option<String>,
    /// The rule that ran.
    pub rule: crate::channels::RuleUse,
    /// The id of the user.
    pub user: String,
}

/// The record of a [`FakeChannels`].
#[derive(Default)]
struct FakeChannelState {
    defs: BTreeMap<String, crate::channels::ChannelDef>,
    answers: BTreeMap<String, Result<bool, crate::protocol::ErrorBody>>,
    gates: BTreeMap<String, Gate>,
    decisions: Vec<FakeDecision>,
    panics: BTreeMap<String, FakePanic>,
}

/// Where a function rule of a [`FakeChannels`] panics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakePanic {
    /// In the call of `decide`, before it returns a future.
    AtCall,
    /// In the future of the run.
    InRun,
}

/// The counts of the runs of a [`FakeChannels`] that ended: (settled, completed). A run settles when its future is dropped,
/// at its end or at a cancel; it completes only when it returned its answer.
type RunCounts = Arc<tokio::sync::watch::Sender<(usize, usize)>>;

/// Counts the end of one run in [`RunCounts`] when it is dropped.
struct RunEnd {
    counts: RunCounts,
    completed: bool,
}

impl Drop for RunEnd {
    fn drop(&mut self) {
        let completed = self.completed;
        self.counts.send_modify(|(settled, done)| {
            *settled += 1;
            if completed {
                *done += 1;
            }
        });
    }
}

/// A channel service for tests: channel definitions by name, and for each function rule a fixed answer and an optional
/// [`Gate`]. It records each run of a function rule, without the binding.
#[derive(Default)]
pub struct FakeChannels {
    state: Mutex<FakeChannelState>,
    runs: RunCounts,
}

impl FakeChannels {
    /// A service with no channel.
    #[must_use]
    pub fn new() -> Arc<FakeChannels> {
        Arc::new(FakeChannels::default())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeChannelState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Adds the channel `def` (by its name), in place of a channel of the same name.
    pub fn define(&self, def: crate::channels::ChannelDef) {
        self.state().defs.insert(def.name.clone(), def);
    }

    /// Takes the channel `name` away.
    pub fn remove(&self, name: &str) {
        self.state().defs.remove(name);
    }

    /// The answer of each run of the function rule of the channel `name`. With none, a run answers `unknown_channel`.
    pub fn answer(&self, name: &str, answer: Result<bool, crate::protocol::ErrorBody>) {
        self.state().answers.insert(name.to_string(), answer);
    }

    /// The function rule of the channel `name` panics at `place`, after the run is recorded.
    pub fn panic(&self, name: &str, place: FakePanic) {
        self.state().panics.insert(name.to_string(), place);
    }

    /// The gate of the function rules of the channel `name`: a run waits at it, after it is recorded.
    #[must_use]
    pub fn gate(&self, name: &str) -> Gate {
        self.state().gates.entry(name.to_string()).or_insert_with(Gate::new).clone()
    }

    /// Each run of a function rule, in order.
    #[must_use]
    pub fn decisions(&self) -> Vec<FakeDecision> {
        self.state().decisions.clone()
    }

    /// The runs that returned their answer (a cancelled run does not count).
    #[must_use]
    pub fn completed(&self) -> usize {
        self.runs.borrow().1
    }

    /// Waits until `n` runs have ended, by their answer or by a cancel (with `HANG_GUARD` as the limit of a hang).
    ///
    /// # Panics
    ///
    /// When they do not end within `HANG_GUARD`.
    pub async fn wait_settled(&self, n: usize) {
        let mut runs = self.runs.subscribe();
        let waiting = runs.wait_for(|(settled, _)| *settled >= n);
        if tokio::time::timeout(HANG_GUARD, waiting).await.is_err() {
            panic!("{n} runs of a function rule did not end");
        }
    }
}

impl crate::channels::ChannelService for FakeChannels {
    fn channel(&self, name: &str) -> Option<crate::channels::ChannelDef> {
        self.state().defs.get(name).cloned()
    }

    fn decide(&self, request: crate::channels::RuleRequest) -> crate::channels::RuleFuture {
        let (gate, answer, panics) = {
            let mut state = self.state();
            state.decisions.push(FakeDecision {
                channel: request.channel.clone(),
                key: request.key.clone(),
                rule: request.rule,
                user: request.user.id.as_str().to_string(),
            });
            let channel = &request.channel;
            (state.gates.get(channel).cloned(), state.answers.get(channel).cloned(), state.panics.get(channel).copied())
        };
        assert_ne!(panics, Some(FakePanic::AtCall), "the fake rule panics at the call");
        let end = RunEnd { counts: self.runs.clone(), completed: false };
        Box::pin(async move {
            // The whole guard moves into the future, so that its drop is the drop of the future.
            let mut end = end;
            if let Some(gate) = gate {
                gate.pass().await;
            }
            assert_ne!(panics, Some(FakePanic::InRun), "the fake rule panics in its run");
            end.completed = true;
            answer.unwrap_or_else(|| Err(crate::protocol::ErrorBody::new("unknown_channel", "the fake has no answer".into())))
        })
    }
}

/// Like `start`, with `service` as the channel service of the hub.
pub async fn start_with_channels(schema_json: &str, service: Arc<dyn crate::channels::ChannelService>) -> TestServer {
    let server = start(schema_json).await;
    server.hub.attach_channels(service);
    server
}

/// Like `start`, with the writer's clock `clock` and the tombstone retention `tombstone_retention`, for a
/// test of the trim. [`TestServer::restart`] opens the database again with the same settings.
pub async fn start_with_clock(schema_json: &str, clock: TestClock, tombstone_retention: Duration) -> TestServer {
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    start_with_options(&single(schema_json), Hub::new(), TEST_SCHEMA_VERSION, retention, Arc::new(clock), Some(tombstone_retention), None)
        .await
}

async fn start_with_hub(schema_json: &str, hub: Arc<Hub>, schema_version: &str) -> TestServer {
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    start_with_options(&single(schema_json), hub, schema_version, retention, Arc::new(SystemClock), None, None).await
}

/// Serves a new database of several packages: each of `schemas` is (package, compiled schema, peers), in the order
/// of the dependencies. The collections of a package have the addresses `<package>/<collection>`; the tables are
/// made for all of them, and the schema is validated.
///
/// # Panics
///
/// When a schema is not valid.
pub async fn start_with_schemas(schemas: &[(&str, &str, Peers)]) -> TestServer {
    let packages = schemas.iter().map(|(package, json, peers)| (package.to_string(), json.to_string(), peers.clone())).collect();
    let parts = Parts { packages, managers: Vec::new() };
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    start_with_options(&parts, Hub::new(), TEST_SCHEMA_VERSION, retention, Arc::new(SystemClock), None, None).await
}

/// A package of a test server: its name, its compiled schema and its peers.
type Part = (String, String, Peers);

/// The packages of a test server, and the roles of a manager of its audit set (`AuditSet::managers`; empty: no user is
/// a manager).
#[derive(Clone)]
struct Parts {
    packages: Vec<Part>,
    managers: Vec<String>,
}

/// The one package `notes` with `schema_json` and no peers, and no manager role.
fn single(schema_json: &str) -> Parts {
    Parts { packages: vec![(PACKAGE.to_string(), schema_json.to_string(), Peers::default())], managers: Vec::new() }
}

/// Like `start`, with `managers` as the roles of a manager of the audit set, as the loader of the app gives them
/// (`auth.managerRoles`). A user whose role is one of them reads each audit row of a collection registered with
/// `readers: managers`. A restart keeps them.
pub async fn start_with_managers(schema_json: &str, managers: &[&str]) -> TestServer {
    let parts = Parts { managers: managers.iter().map(ToString::to_string).collect(), ..single(schema_json) };
    let retention = ferrobase_data::DEFAULT_WRITE_KEY_RETENTION;
    start_with_options(&parts, Hub::new(), TEST_SCHEMA_VERSION, retention, Arc::new(SystemClock), None, None).await
}

/// The server's schema: the packages of `parts`, merged with the core schema, with the manager roles of `parts` in its
/// audit set.
fn test_schema(parts: &Parts) -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
    for (package, json, peers) in &parts.packages {
        schema.merge(Schema::from_compiled_with_peers(&PackageName::parse(package).unwrap(), json, peers).unwrap()).unwrap();
    }
    let audit = schema.audit().clone().with_managers(parts.managers.clone());
    schema.set_audit(audit);
    schema.validate().unwrap();
    schema
}

#[cfg(test)]
mod tests {
    use super::*;

    const BROKEN: &str = r#"{"formatVersion":7,"collections":{"things":{"fields":{"owner":{"type":"relation","target":"nothing","onDelete":"restrict","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;

    /// Each start path gets a schema that passed `validate`, not only `start_with_schemas`.
    #[test]
    #[should_panic(expected = "does not exist")]
    fn the_schema_of_a_test_server_is_validated() {
        test_schema(&single(BROKEN));
    }

    #[test]
    fn a_valid_schema_passes() {
        test_schema(&single(
            r#"{"formatVersion":7,"collections":{"things":{"fields":{},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#,
        ));
    }
}

/// The task that accepts the connections of a test server. Its drop cancels the task: the task holds the hub, and the
/// hub holds the database and the server code (a pool and its threads), so a task left to run would keep them all for
/// the rest of the process, and a test that starts many servers would run out of files.
struct Listening(tokio::task::JoinHandle<std::io::Result<()>>);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The hub that the listener of a test server gives each upgrade: `TestServer::restart_in_process` puts a new
/// one in, and the port stays.
type CurrentHub = Arc<Mutex<Arc<Hub>>>;

/// Accepts connections for `hub` on a free port, through the upgrade of the endpoint of `router`
/// (`upgrade_on`) with the hub of the returned cell.
async fn listen(hub: &Arc<Hub>) -> (u16, Listening, CurrentHub) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let current: CurrentHub = Arc::new(Mutex::new(hub.clone()));
    let router = axum::Router::new().route(
        "/ws",
        axum::routing::get({
            let current = current.clone();
            move |request: axum::extract::Request| {
                let hub = current.lock().unwrap().clone();
                upgrade_on(hub, None, request)
            }
        }),
    );
    (port, Listening(ferrobase_spawn::spawn(axum::serve(crate::server::listener(listener), router).into_future())), current)
}

/// The server code of a test server: its pool, and the clock of the hook limits when the test gives one.
type Code<'a> = (&'a Arc<Pool>, Option<Arc<dyn HookTimer>>);

async fn start_with_options(
    parts: &Parts,
    hub: Arc<Hub>,
    schema_version: &str,
    write_key_retention: Duration,
    clock: Arc<dyn Clock>,
    tombstone_retention: Option<Duration>,
    code: Option<Code<'_>>,
) -> TestServer {
    let dir = ferrobase_testlog::private_tempdir();
    let tombstone_retention = tombstone_retention.unwrap_or(ferrobase_data::DEFAULT_TOMBSTONE_RETENTION);
    let hook_timer = code.and_then(|(_, timer)| timer);
    // The commits do not wait for the disk: a test that races its writer against the change feed (dependent_stress.rs)
    // needs the commit rate of the code, not of the machine's disk (an ARM runner's disk gave it about 1 in 20 of it).
    let options = Options {
        on_commit: hub.on_commit(),
        on_raise: hub.on_raise(),
        on_yjs_append: hub.on_yjs_append(),
        on_rules: hub.on_rules(),
        // Off until a test calls `Database::mark_yjs_append_fault`: then the next `yjs_append` transaction rolls back.
        yjs_append_fault: Some(ferrobase_data::yjs::YjsAppendFault { nth: 1 }),
        write_key_retention,
        tombstone_retention,
        clock: clock.clone(),
        durability: ferrobase_data::Durability::Off,
        row_limits: hub.limits.row_limits(),
        ..Options::default()
    };
    let options = match hook_timer {
        Some(hook_timer) => Options { hook_timer, ..options },
        None => options,
    };
    let schema = test_schema(parts);
    let mut statements = Vec::new();
    for name in schema.collections.keys() {
        statements.extend(create_statements(&schema, &name.table()).unwrap());
    }
    let database = Database::open(&dir.path().join("data"), schema, options).unwrap();
    database
        .with_writer(move |conn| {
            run_statements(conn, &statements).unwrap();
            for user in USERS {
                conn.execute("INSERT INTO users (id) VALUES (?1)", [test_id(user)]).unwrap();
            }
        })
        .unwrap();
    let database = Arc::new(database);
    hub.attach(database.clone(), schema_version.to_string());
    // The hub's channels read the clock of the writer: a `TestClock` drives the `at` of `chmsg` and the publish buckets.
    hub.attach_clock(clock.clone());
    hub.write_stale_texts();
    let authenticator = authenticate(&hub, &database);
    let (port, serve, current) = listen(&hub).await;
    let reopen = Some(Reopen { parts: parts.clone(), limits: hub.limits.clone(), clock, tombstone_retention, code: None });
    TestServer { port, hub, database, authenticator, serve, current, reopen, _dir: dir }
}

/// A new [`TestAuthenticator`] on `database`, given to `hub`.
fn authenticate(hub: &Hub, database: &Arc<Database>) -> Arc<TestAuthenticator> {
    let authenticator = Arc::new(TestAuthenticator::default());
    authenticator.set_database(database);
    // Its identities have no expiry, so the hub never waits on this clock.
    hub.attach_authenticator(authenticator.clone(), Arc::new(crate::time::SystemTimer));
    authenticator
}

impl TestServer {
    /// The server, with `code` kept for `restart`: the new hub of a restart gets the same server code.
    fn with_code(mut self, code: Arc<dyn ServerCode>) -> TestServer {
        if let Some(reopen) = self.reopen.as_mut() {
            reopen.code = Some(code);
        }
        self
    }

    /// Serves the same database on another free port, through a new hub with the schema version
    /// `schema_version`. The new hub gets no commits (its `on_commit` is not the database's), so use it
    /// for `hello` and `ready` only.
    pub async fn serve_again(&self, schema_version: &str) -> TestServer {
        let hub = Hub::new();
        hub.attach(self.database.clone(), schema_version.to_string());
        let authenticator = authenticate(&hub, &self.database);
        let (port, serve, current) = listen(&hub).await;
        let database = self.database.clone();
        TestServer { port, hub, database, authenticator, serve, current, reopen: None, _dir: ferrobase_testlog::private_tempdir() }
    }

    /// Starts the backend again in the process, as `ferrobase dev` does: the hub closes each socket with
    /// [`CLOSE_SERVICE_RESTART`] and waits for each connection task, the database stops its writer thread,
    /// and the same data directory opens under a new hub with the same schema version and limits, which the
    /// same listener (the same port) serves from then on. A client connects again and resumes.
    ///
    /// # Panics
    ///
    /// For a server of `serve_again`, or when the database does not open again.
    pub async fn restart_in_process(&mut self) {
        let reopen = self.reopen.as_ref().expect("restart a server of start, not of serve_again");
        self.hub.close_all(CLOSE_SERVICE_RESTART, "backend_restart").await;
        self.database.shutdown().expect("the writer thread of the test server panicked");
        let schema_version = self.hub.schema_version().expect("the hub of a test server has a schema version");
        let hub = Hub::with_config(HubConfig { limits: reopen.limits.clone(), ..HubConfig::default() });
        let options = Options {
            on_commit: hub.on_commit(),
            on_raise: hub.on_raise(),
            on_yjs_append: hub.on_yjs_append(),
            on_rules: hub.on_rules(),
            tombstone_retention: reopen.tombstone_retention,
            clock: reopen.clock.clone(),
            durability: ferrobase_data::Durability::Off,
            row_limits: reopen.limits.row_limits(),
            ..Options::default()
        };
        let database = Arc::new(Database::open(&self._dir.path().join("data"), test_schema(&reopen.parts), options).unwrap());
        hub.attach(database.clone(), schema_version);
        hub.attach_clock(reopen.clock.clone());
        if let Some(code) = &reopen.code {
            hub.attach_server_code(code.clone());
        }
        hub.write_stale_texts();
        // The same authenticator, so that the refusals and ends that the test set stay; it reads the new database.
        self.authenticator.set_database(&database);
        hub.attach_authenticator(self.authenticator.clone(), Arc::new(crate::time::SystemTimer));
        *self.current.lock().unwrap() = hub.clone();
        self.hub = hub;
        self.database = database;
    }

    /// Copies the database to a new file in the server's temporary directory, as a backup that a restore
    /// by hand copies back (`restart` with `restore`). The copy is consistent: the online backup of SQLite, as the
    /// backup of the server makes. `VACUUM INTO` is not used: it writes the copy with an insert into each table,
    /// and the read-only layer of the authorizer refuses an insert into `audit`.
    ///
    /// # Panics
    ///
    /// When the copy fails.
    pub fn backup(&self) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let path = self._dir.path().join(format!("backup-{}.sqlite", NEXT.fetch_add(1, Ordering::SeqCst)));
        let target = path.to_str().expect("a temporary path is UTF-8").to_string();
        self.database
            .with_writer(move |conn| {
                conn.backup("main", &target, None).unwrap();
                // `with_writer` sets its crash marker before the closure, so the copy holds it: a restore
                // would raise the horizon at the next open. A backup taken between two writes has none.
                conn.execute("ATTACH DATABASE ?1 AS backup", [&target]).unwrap();
                conn.execute("DELETE FROM backup._meta WHERE key = 'dirty'", []).unwrap();
                conn.execute("DETACH DATABASE backup", []).unwrap();
            })
            .unwrap();
        path
    }

    /// Stops the server and opens the same data directory again with a new hub of the schema version
    /// `schema_version` and the limits of the first start, on a new port, as a restart of the process does. With `restore`, the database file
    /// is replaced by that backup first, as an operator who restores a data directory by hand does. Every
    /// client must have dropped its socket before the call: the database closes only when no connection
    /// holds it.
    ///
    /// # Panics
    ///
    /// For a server of `serve_again`, when a connection does not end within `HANG_GUARD`, or when the
    /// database does not open again.
    pub async fn restart(self, schema_version: &str, restore: Option<PathBuf>) -> TestServer {
        self.restart_after(schema_version, restore, true).await
    }

    /// As `restart` with no restore, but the database ends with `stop_unclean_for_tests`: the mark of an open
    /// database stays, as after a kill of the process, so the next open gives the database a new id.
    ///
    /// # Panics
    ///
    /// As `restart`.
    pub async fn restart_unclean(self, schema_version: &str) -> TestServer {
        self.restart_after(schema_version, None, false).await
    }

    /// An orderly stop of a server that has server code, and a start of the same data directory with a new pool of
    /// `bundle` (the settings `settings`, the clock of limits `timer`): the new pool is the server code of the new
    /// hub, gets the commits of the database for its `after` runs, and is attached to it. The caller drops each
    /// other holder of the old pool and of the database first (its `Arc<Pool>`, its job runner): the database
    /// closes in order only when the last one is gone, and then it keeps its id.
    ///
    /// # Panics
    ///
    /// As `restart`, or when the pool does not start.
    pub async fn restart_with_bundle(
        self,
        schema_version: &str,
        bundle: Bundle,
        settings: PoolSettings,
        timer: Arc<dyn HookTimer>,
    ) -> (TestServer, Arc<Pool>) {
        let TestServer { hub, database, serve, current, reopen, _dir: dir, .. } = self;
        let mut reopen = reopen.expect("restart a server of start, not of serve_again");
        // The old pool: the hub and the kept code held it.
        reopen.code = None;
        stop_database(hub, database, serve, current, true).await;
        let schema = Arc::new(test_schema(&reopen.parts));
        let pool_timer = timer.clone();
        let pool =
            match ferrobase_spawn::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, pool_timer)).await.unwrap() {
                Ok(pool) => pool,
                Err(error) => panic!("the pool did not start: {error}"),
            };
        let hub = Hub::with_config(HubConfig { limits: reopen.limits.clone(), ..HubConfig::default() });
        let options = Options {
            on_commit: hub.on_commit(),
            on_raise: hub.on_raise(),
            on_yjs_append: hub.on_yjs_append(),
            on_rules: hub.on_rules(),
            tombstone_retention: reopen.tombstone_retention,
            clock: reopen.clock.clone(),
            hook_timer: timer,
            durability: ferrobase_data::Durability::Off,
            row_limits: reopen.limits.row_limits(),
            ..Options::default()
        };
        let database = Arc::new(Database::open(&dir.path().join("data"), test_schema(&reopen.parts), options).unwrap());
        hub.attach(database.clone(), schema_version.to_string());
        pool.attach(database.clone());
        hub.attach_server_code(pool.clone());
        hub.write_stale_texts();
        reopen.code = Some(pool.clone());
        let authenticator = authenticate(&hub, &database);
        let (port, serve, current) = listen(&hub).await;
        (TestServer { port, hub, database, authenticator, serve, current, reopen: Some(reopen), _dir: dir }, pool)
    }

    async fn restart_after(self, schema_version: &str, restore: Option<PathBuf>, clean: bool) -> TestServer {
        let TestServer { hub, database, serve, current, reopen, _dir: dir, .. } = self;
        let reopen = reopen.expect("restart a server of start, not of serve_again");
        stop_database(hub, database, serve, current, clean).await;
        let data = dir.path().join("data");
        if let Some(backup) = restore {
            for name in ["data.sqlite-wal", "data.sqlite-shm"] {
                let _ = std::fs::remove_file(data.join(name));
            }
            std::fs::copy(backup, data.join("data.sqlite")).unwrap();
        }
        let hub = Hub::with_config(HubConfig { limits: reopen.limits.clone(), ..HubConfig::default() });
        let options = Options {
            on_commit: hub.on_commit(),
            on_raise: hub.on_raise(),
            on_yjs_append: hub.on_yjs_append(),
            on_rules: hub.on_rules(),
            tombstone_retention: reopen.tombstone_retention,
            clock: reopen.clock.clone(),
            durability: ferrobase_data::Durability::Off,
            row_limits: reopen.limits.row_limits(),
            ..Options::default()
        };
        let database = Arc::new(Database::open(&data, test_schema(&reopen.parts), options).unwrap());
        hub.attach(database.clone(), schema_version.to_string());
        if let Some(code) = &reopen.code {
            hub.attach_server_code(code.clone());
        }
        hub.write_stale_texts();
        let authenticator = authenticate(&hub, &database);
        let (port, serve, current) = listen(&hub).await;
        TestServer { port, hub, database, authenticator, serve, current, reopen: Some(reopen), _dir: dir }
    }
}

/// Stops the listener and the hub of a test server and waits until the database has no other holder, then closes it in
/// order (`clean`) or leaves its mark (`stop_unclean_for_tests`).
async fn stop_database(hub: Arc<Hub>, database: Arc<Database>, mut serve: Listening, current: CurrentHub, clean: bool) {
    serve.0.abort();
    // A cancelled task gives a JoinError; nothing else is left to read from it.
    let _ = (&mut serve.0).await;
    drop(current);
    drop(hub);
    // The tasks of the connections end when their clients have gone; the last one drops the database.
    // Nothing signals the last drop, so the loop gives the runtime its turn until it comes.
    let mut database = Some(database);
    let database = tokio::time::timeout(HANG_GUARD, async {
        loop {
            match Arc::try_unwrap(database.take().expect("the loop keeps the database")) {
                Ok(database) => break database,
                Err(shared) => {
                    database = Some(shared);
                    tokio::task::yield_now().await;
                }
            }
        }
    })
    .await
    .expect("every connection ends after its client has gone");
    if clean {
        drop(database);
    } else {
        database.stop_unclean_for_tests();
    }
}

/// A write key that no other call of this function in the process gets: 32 hex characters.
pub fn fresh_key() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    format!("{:032x}", NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

/// A frame that the server sent: a text frame (JSON) or a binary Yjs frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// A text frame.
    Json(Value),
    /// A binary frame.
    Binary(crate::yjs_wire::YjsFrame),
}

/// A WebSocket client of the protocol, for tests. Each method panics when the socket fails.
pub struct Client {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    backlog: VecDeque<Value>,
}

/// A client that goes away ends its side of the TCP connection with a FIN before the socket closes.
///
/// A socket that closes with unread bytes ends with a reset (RST) and no FIN. A reset is sent once and is never
/// sent again, and the server's kernel can refuse it: on macOS, a reset that follows a frame of the client
/// that the server has not acknowledged yet, after the client's kernel acknowledged the last server frame
/// with a delay, is refused. Then the server sees the close only when it writes again (its ping, 30 seconds
/// later), and `TestServer::restart` finds a connection that still holds the database. The FIN goes in
/// order after the client's last frame, and TCP sends it again until the server acknowledges it.
/// A dropped client sends a FIN before its socket closes. A client that goes away with frames of the server
/// that it did not read, just after a send of its own, otherwise ends with a reset on macOS that the server's
/// side does not take: only the server's next ping (30 seconds later) ended the connection, and a restart
/// waited for it. Every restart of `keys_property` runs this path.
impl Drop for Client {
    fn drop(&mut self) {
        if let MaybeTlsStream::Plain(stream) = self.socket.get_ref()
            && let Ok(socket) = std::os::fd::AsFd::as_fd(stream).try_clone_to_owned()
        {
            // A failed shutdown means the connection has ended already.
            let _ = std::net::TcpStream::from(socket).shutdown(std::net::Shutdown::Write);
        }
    }
}

impl Client {
    /// Opens the socket and sends nothing. The socket has `TCP_NODELAY`, as the sockets of browsers and of Node have:
    /// with Nagle's algorithm a frame can wait for the server's delayed acknowledgement of the one before it.
    pub async fn connect_raw(port: u16) -> Client {
        let (socket, _) = connect_async_with_config(format!("ws://127.0.0.1:{port}/ws"), None, true).await.unwrap();
        Client { socket, backlog: VecDeque::new() }
    }

    /// Opens the socket with an `Origin` header (none for `None`) and sends nothing. The error is the HTTP
    /// status of a refused upgrade (403 for an origin, 503 for the connection limit).
    ///
    /// # Errors
    ///
    /// The HTTP status when the server refuses the upgrade.
    ///
    /// # Panics
    ///
    /// When the connection fails for a reason other than an HTTP status.
    pub async fn try_connect_raw(port: u16, origin: Option<&str>) -> Result<Client, u16> {
        use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest};
        let mut request = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
        if let Some(origin) = origin {
            request.headers_mut().insert("Origin", origin.parse().unwrap());
        }
        match connect_async_with_config(request, None, true).await {
            Ok((socket, _)) => Ok(Client { socket, backlog: VecDeque::new() }),
            Err(Error::Http(response)) => Err(response.status().as_u16()),
            Err(other) => panic!("unexpected error {other:?}"),
        }
    }

    /// Opens the socket with these headers (for example a `Cookie`) and sends nothing.
    pub async fn connect_raw_with_headers(port: u16, headers: &[(&str, &str)]) -> Client {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
        for (name, value) in headers {
            request
                .headers_mut()
                .insert(tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap(), value.parse().unwrap());
        }
        let (socket, _) = connect_async_with_config(request, None, true).await.unwrap();
        Client { socket, backlog: VecDeque::new() }
    }

    /// Opens the socket, sends `hello` with `token` (1c spec section 9.2), waits for `ready`, and returns the client
    /// and its `ready`.
    pub async fn connect_with_token(port: u16, token: &str) -> (Client, Value) {
        Client::connect_with_token_resuming(port, token, None).await
    }

    /// As [`Client::connect_with_token`], with `resume` (the `session` of an earlier `ready`, or none).
    pub async fn connect_with_token_resuming(port: u16, token: &str, resume: Option<&str>) -> (Client, Value) {
        let mut client = Client::connect_raw(port).await;
        let mut hello = json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": token});
        if let Some(resume) = resume {
            hello["resume"] = json!(resume);
        }
        client.send(hello).await;
        let ready = client.next().await;
        assert_eq!(ready["t"], "ready", "{ready}");
        (client, ready)
    }

    /// Opens the socket, sends `hello` with the share token `share` (spec 2d section 14.5), and returns the client and
    /// the first answer, whatever it is (a `ready` or a refusal).
    pub async fn hello_with_share(port: u16, share: &str) -> (Client, Value) {
        let mut client = Client::connect_raw(port).await;
        client.send(json!({"t": "hello", "protocol": PROTOCOL_VERSION, "share": share})).await;
        let answer = client.next().await;
        (client, answer)
    }

    /// Opens the socket, sends `hello` with `token`, and returns the client and the first answer, whatever it is (a
    /// `ready` or a refusal).
    pub async fn hello_with_token(port: u16, token: &str) -> (Client, Value) {
        let mut client = Client::connect_raw(port).await;
        client.send(json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": token})).await;
        let answer = client.next().await;
        (client, answer)
    }

    /// Opens the socket, sends `hello` with the token of `user` ([`TestAuthenticator::token`]: a session of kind
    /// `user` with no MFA), and waits for `ready`.
    pub async fn connect(port: u16, user: &str) -> Client {
        Client::connect_resuming(port, user, None).await.0
    }

    /// Opens the socket, sends `hello` with `protocol` (a client of that version) and returns the client and
    /// its `ready`. `connect` speaks the newest version of the server.
    pub async fn connect_with_protocol(port: u16, user: &str, protocol: u32) -> (Client, Value) {
        Client::connect_hello(port, user, None, protocol).await
    }

    /// Opens the socket, sends `hello` with `resume` (the `session` of an earlier `ready`, or none), and
    /// returns the client and its `ready`.
    pub async fn connect_resuming(port: u16, user: &str, resume: Option<&str>) -> (Client, Value) {
        Client::connect_hello(port, user, resume, PROTOCOL_VERSION).await
    }

    async fn connect_hello(port: u16, user: &str, resume: Option<&str>, protocol: u32) -> (Client, Value) {
        let mut client = Client::connect_raw(port).await;
        let mut hello = json!({"t": "hello", "protocol": protocol, "token": TestAuthenticator::token(user)});
        if let Some(resume) = resume {
            hello["resume"] = json!(resume);
        }
        client.send(hello).await;
        let ready = client.next().await;
        assert_eq!(ready["t"], "ready", "{ready}");
        (client, ready)
    }

    /// Sends a message as one text frame.
    pub async fn send(&mut self, message: Value) {
        self.send_text(message.to_string()).await;
    }

    /// Sends a text frame as it is, also one that is not JSON.
    pub async fn send_text(&mut self, text: String) {
        self.socket.send(Message::text(text)).await.unwrap();
    }

    /// Sends a close frame with no code: the client closes the connection.
    pub async fn send_close(&mut self) {
        self.socket.send(Message::Close(None)).await.unwrap();
    }

    /// Sends a binary frame.
    pub async fn send_binary(&mut self, bytes: Vec<u8>) {
        self.socket.send(Message::binary(bytes)).await.unwrap();
    }

    /// Sends a text frame as it is; false when the socket failed during the send (the server may close
    /// it while a large frame is still on its way).
    pub async fn try_send_text(&mut self, text: String) -> bool {
        self.socket.send(Message::text(text)).await.is_ok()
    }

    /// The next message. Panics when the socket is closed, or when none comes within `HANG_GUARD` (a hang).
    /// The guard runs from the call: a ping or a pong of the keepalive does not start it again.
    pub async fn next(&mut self) -> Value {
        if let Some(message) = self.backlog.pop_front() {
            return message;
        }
        let end = tokio::time::Instant::now() + HANG_GUARD;
        loop {
            let frame = tokio::time::timeout_at(end, self.socket.next())
                .await
                .expect("no message within the hang guard")
                .expect("the socket closed")
                .unwrap();
            match frame {
                Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// The next frame, a text frame (JSON) or a binary Yjs frame. Panics when the socket closes, when a binary frame is
    /// not a Yjs frame, or when none comes within `HANG_GUARD` (a hang).
    pub async fn next_frame(&mut self) -> Frame {
        if let Some(message) = self.backlog.pop_front() {
            return Frame::Json(message);
        }
        let end = tokio::time::Instant::now() + HANG_GUARD;
        loop {
            let frame = tokio::time::timeout_at(end, self.socket.next())
                .await
                .expect("no frame within the hang guard")
                .expect("the socket closed")
                .unwrap();
            match frame {
                Message::Text(text) => return Frame::Json(serde_json::from_str(text.as_str()).unwrap()),
                Message::Binary(bytes) => {
                    return Frame::Binary(crate::yjs_wire::decode_frame(&bytes).expect("a binary frame is a Yjs frame"));
                }
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// The next frame, which must be a binary Yjs frame. Panics on a text frame, as [`Client::next_frame`] otherwise.
    pub async fn next_binary(&mut self) -> crate::yjs_wire::YjsFrame {
        match self.next_frame().await {
            Frame::Binary(frame) => frame,
            Frame::Json(message) => panic!("expected a binary frame, got {message}"),
        }
    }

    /// Sends a binary Yjs frame.
    pub async fn send_yjs(&mut self, frame: &crate::yjs_wire::YjsFrame) {
        self.send_binary(crate::yjs_wire::encode_frame(frame)).await;
    }

    /// The next message, or the close code (`None` for a close with no code or an end with no close frame) when the
    /// socket closes first. Panics when nothing comes within `HANG_GUARD` (a hang).
    ///
    /// # Errors
    ///
    /// The close code when the socket closes before a message.
    pub async fn next_or_close(&mut self) -> Result<Value, Option<u16>> {
        if let Some(message) = self.backlog.pop_front() {
            return Ok(message);
        }
        loop {
            match tokio::time::timeout(HANG_GUARD, self.socket.next()).await.expect("no frame within the hang guard") {
                Some(Ok(Message::Text(text))) => return Ok(serde_json::from_str(text.as_str()).unwrap()),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(frame))) => {
                    self.answer_close().await;
                    return Err(frame.map(|frame| u16::from(frame.code)));
                }
                None | Some(Err(_)) => return Err(None),
                Some(Ok(other)) => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// The frames that come before the socket closes, and the close code (`None` for a close with no code or an end with
    /// no close frame). Panics when the socket does not close within `HANG_GUARD` (a hang).
    pub async fn frames_until_close(&mut self) -> (Vec<Frame>, Option<u16>) {
        let mut frames: Vec<Frame> = self.backlog.drain(..).map(Frame::Json).collect();
        let end = tokio::time::Instant::now() + HANG_GUARD;
        loop {
            match tokio::time::timeout_at(end, self.socket.next()).await.expect("the socket did not close within the hang guard") {
                Some(Ok(Message::Text(text))) => frames.push(Frame::Json(serde_json::from_str(text.as_str()).unwrap())),
                Some(Ok(Message::Binary(bytes))) => {
                    frames.push(Frame::Binary(crate::yjs_wire::decode_frame(&bytes).expect("a binary frame is a Yjs frame")));
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(frame))) => {
                    self.answer_close().await;
                    return (frames, frame.map(|frame| u16::from(frame.code)));
                }
                None | Some(Err(_)) => return (frames, None),
                Some(Ok(other)) => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// Sends the answer to the server's close frame at once, as a browser does: the WebSocket layer queued it when it
    /// read the close frame. The server waits for it (the close handshake) before it drops the socket. A failure means
    /// that the server has gone already.
    async fn answer_close(&mut self) {
        let _ = self.socket.flush().await;
    }

    /// Sends a `ping` and reads until the socket closes, and returns the close code (`None` for none). For a test whose
    /// revoke has returned: the socket must be closed then, so a `pong` fails the assertion at once, with no wait on a
    /// close that never comes. Frames before the close (a commit that came first) are skipped.
    ///
    /// # Panics
    ///
    /// When the `pong` comes: the socket is still open.
    pub async fn close_before_pong(&mut self) -> Option<u16> {
        // The server may have closed the socket already: a failed send is no error here.
        let _ = self.try_send_text(json!({"t": "ping"}).to_string()).await;
        loop {
            match self.next_or_close().await {
                Ok(frame) => assert_ne!(frame["t"], "pong", "the socket is still open: {frame}"),
                Err(code) => return code,
            }
        }
    }

    /// The next message, or `None` when none comes within `wait`. Panics when the socket closes.
    pub async fn next_within(&mut self, wait: Duration) -> Option<Value> {
        if let Some(message) = self.backlog.pop_front() {
            return Some(message);
        }
        let end = tokio::time::Instant::now() + wait;
        loop {
            let frame = tokio::time::timeout_at(end, self.socket.next()).await.ok()?.expect("the socket closed").unwrap();
            match frame {
                Message::Text(text) => return Some(serde_json::from_str(text.as_str()).unwrap()),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// Reads the next frame, which must be a close frame, and returns its code (`None` for a close frame
    /// with no code). Panics when a message comes first, the socket ends with no close frame, or nothing
    /// comes within `HANG_GUARD`.
    pub async fn close_code(&mut self) -> Option<u16> {
        assert!(self.backlog.is_empty(), "unexpected messages {:?}", self.backlog);
        loop {
            match tokio::time::timeout(HANG_GUARD, self.socket.next()).await.expect("no frame within the hang guard") {
                Some(Ok(Message::Close(frame))) => {
                    self.answer_close().await;
                    return frame.map(|frame| u16::from(frame.code));
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                other => panic!("expected a close frame, got {other:?}"),
            }
        }
    }

    /// The next message, which must be the answer to a `ping`; the name says why a test calls it.
    pub async fn next_ping(&mut self) -> Value {
        self.send(json!({"t": "ping"})).await;
        self.next().await
    }

    /// The next message, or `None` for a WebSocket ping of the server (the client library answers it with a pong). Panics
    /// when the socket closes, or when nothing comes within `HANG_GUARD` (a hang).
    pub async fn next_or_server_ping(&mut self) -> Option<Value> {
        if let Some(message) = self.backlog.pop_front() {
            return Some(message);
        }
        let end = tokio::time::Instant::now() + HANG_GUARD;
        loop {
            let frame = tokio::time::timeout_at(end, self.socket.next())
                .await
                .expect("no frame within the hang guard")
                .expect("the socket closed")
                .unwrap();
            match frame {
                Message::Text(text) => return Some(serde_json::from_str(text.as_str()).unwrap()),
                Message::Ping(_) => return None,
                Message::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    /// Reads WebSocket frames for `wait` and drops them: the client library answers a ping of the server
    /// with a pong while it reads. Panics when a text frame comes, or the socket closes.
    pub async fn listen(&mut self, wait: Duration) {
        let end = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(end, self.socket.next()).await {
                Err(_) => return,
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
                Ok(other) => panic!("unexpected frame while listening: {other:?}"),
            }
        }
    }

    /// Reads, and drops what is not a close frame, until the close frame, and returns its code and
    /// reason (`None` when the socket ends with no close frame). Panics when nothing comes within `HANG_GUARD`.
    pub async fn read_close(&mut self) -> Option<(u16, String)> {
        self.backlog.clear();
        // One deadline for the whole read: the pings of the server must not restart it.
        let end = tokio::time::Instant::now() + HANG_GUARD;
        loop {
            match tokio::time::timeout_at(end, self.socket.next()).await.expect("no close frame within the hang guard") {
                None | Some(Err(_)) => return None,
                Some(Ok(Message::Close(frame))) => {
                    self.answer_close().await;
                    return frame.map(|frame| (u16::from(frame.code), frame.reason.to_string()));
                }
                Some(Ok(_)) => {}
            }
        }
    }

    /// After the close frame: ends the close handshake and reads the TCP stream until the server closes it. The server
    /// frees the places of the connection before it closes the socket (`serve`), so after this a new connection finds
    /// them free. Panics when the stream does not end within `HANG_GUARD`.
    pub async fn wait_tcp_end(&mut self) {
        use tokio::io::AsyncReadExt;
        // Sends the reply to the server's close frame, if it is not sent yet; the stream is closed by the peer then.
        let _ = futures_util::SinkExt::close(&mut self.socket).await;
        let MaybeTlsStream::Plain(stream) = self.socket.get_mut() else { panic!("the test client has a plain socket") };
        let mut buffer = [0u8; 1024];
        loop {
            let read = tokio::time::timeout(HANG_GUARD, stream.read(&mut buffer)).await.expect("the server did not close the TCP stream");
            if matches!(read, Ok(0) | Err(_)) {
                return;
            }
        }
    }

    /// Reads until the server closes the socket and returns the number of messages read before it.
    /// Panics when nothing comes within `HANG_GUARD`.
    pub async fn read_until_closed(&mut self) -> usize {
        let mut count = std::mem::take(&mut self.backlog).len();
        loop {
            match tokio::time::timeout(HANG_GUARD, self.socket.next()).await.expect("the socket did not close within the hang guard") {
                None | Some(Err(_)) => return count,
                Some(Ok(Message::Close(_))) => {
                    self.answer_close().await;
                    return count;
                }
                Some(Ok(Message::Text(_))) => count += 1,
                Some(Ok(_)) => {}
            }
        }
    }

    /// Sends a `ping` and asserts that its `pong` is the next message: the server sent nothing before it. The
    /// server answers a `ping` in its turn, also while a query waits, so this checks that nothing came for
    /// what the server handled before the `ping`, with no wait of a fixed time.
    pub async fn expect_nothing_before_pong(&mut self) {
        assert!(self.backlog.is_empty(), "unexpected messages {:?}", self.backlog);
        self.send(json!({"t": "ping"})).await;
        assert_eq!(self.next().await, json!({"t": "pong"}), "a message came before the pong");
    }

    /// Panics when a message comes during `wait`. Only for a test of time itself (the idle time): any other
    /// check that nothing comes uses `expect_nothing_before_pong`.
    pub async fn expect_none(&mut self, wait: Duration) {
        assert!(self.backlog.is_empty(), "unexpected messages {:?}", self.backlog);
        if let Ok(frame) = tokio::time::timeout(wait, self.socket.next()).await {
            panic!("unexpected message {frame:?}");
        }
    }

    /// Reads frames into `held` up to and with the `commit` frame of `seq`, and returns the frames read.
    /// Panics when a commit of a higher seq comes first.
    pub async fn apply_until_commit(&mut self, held: &mut Held, seq: u64) -> Vec<Value> {
        let mut frames = Vec::new();
        loop {
            let message = self.next().await;
            held.apply(&message);
            let commit = (message["t"] == "commit").then(|| message["seq"].as_u64().expect("a commit has a seq"));
            frames.push(message);
            if let Some(commit) = commit {
                assert!(commit <= seq, "the commit of seq {commit} came before the commit of seq {seq}");
                if commit == seq {
                    return frames;
                }
            }
        }
    }

    /// Sends a `write` under a new write key and returns its `writeResult`. A message that comes before
    /// the result (the `commit` of the write may) is kept, in order, for the next call of `next`.
    pub async fn write(&mut self, id: &str, ops: Value) -> Value {
        self.write_keyed(id, &fresh_key(), ops).await
    }

    /// Sends a `write` under `key` and returns its `writeResult`; see [`Client::write`].
    pub async fn write_keyed(&mut self, id: &str, key: &str, ops: Value) -> Value {
        self.send(json!({"t": "write", "id": id, "key": key, "ops": ops})).await;
        self.read_until(|message| message["t"] == "writeResult" && message["id"] == id).await
    }

    /// Reads until a message for which `is_answer` is true and returns it. The messages that came before it are kept for the
    /// next calls of `next`, in arrival order: before the messages that the backlog still holds, which came after them.
    async fn read_until(&mut self, is_answer: impl Fn(&Value) -> bool) -> Value {
        let mut earlier = Vec::new();
        loop {
            let message = self.next().await;
            if is_answer(&message) {
                for message in earlier.into_iter().rev() {
                    self.backlog.push_front(message);
                }
                return message;
            }
            earlier.push(message);
        }
    }

    /// Sends a `sub` with `search` (1d spec, section 8.1), the JSON `filter` as its `where`, `order_by` as its `orderBy`
    /// and `limit`, and returns its answer: the `snapshot` or the `error` with this id. A message that comes before the
    /// answer is kept, in order, for the next call of `next`.
    pub async fn sub_search(&mut self, id: &str, address: &str, filter: Value, search: Value, order_by: Value, limit: usize) -> Value {
        self.send(
            json!({"t": "sub", "id": id, "collection": address, "where": filter, "search": search, "orderBy": order_by, "limit": limit}),
        )
        .await;
        self.answer_of(id).await
    }

    /// Reads until the answer to the `sub` with this id (a `snapshot`, a `delta` or an `error` with the id) and returns it. A
    /// message that comes before the answer is kept, in order, for the next call of `next`.
    pub async fn answer_of(&mut self, id: &str) -> Value {
        self.read_until(|message| {
            matches!(message["t"].as_str(), Some("snapshot" | "delta")) && message["sub"] == id
                || message["t"] == "error" && message["id"] == id
        })
        .await
    }
}

/// The shared harness of the property tests of expand and of key subscriptions (`tests/expand_property.rs`,
/// `tests/keys_property.rs`): the schema of the package `notes` with forward and back relations and dependent
/// targets, the writes of a case and their JSON, the ids that exist now, and the paths. The generators of these
/// values (proptest) are in `tests/support/notes_strategies.rs`.
///
/// The collections:
/// - `notes`: `author` (required, `cascade`) to `authors`, `parent` (nullable, `setNull`) to `notes` (a
///   self-relation), `label` (nullable, `setNull`) to `labels`; indexes on `author` and `parent`.
/// - `comments`: `note` (nullable, `cascade`) to `notes` and `author` (nullable, `setNull`) to `authors`, both
///   indexed: a back-relation from `notes` and from `authors`, and a forward link to a third collection.
/// - `authors`: a field read rule on `secret` (a field that is no link).
/// - `notes`, `comments` and `authors` hide the private rows of other users (a row rule for each user).
/// - `labels` (forward) and `tasks` (back, `note` indexed, `cascade`) are dependent: a user reads them for the
///   projects that a `members` row of the user names.
///
/// An insert always gets an id that no row of the case had before (`Fresh`). A row is never deleted and
/// inserted again with the same id: a real client makes a new ULID for each row, and the version rule of the
/// client (spec 2b, section 11.4) cannot tell a new row from an old copy of the deleted one.
pub mod notes_harness {
    use std::collections::BTreeMap;

    use serde_json::{Value, json};

    use super::{TestServer, name_of, test_id};

    /// The compiled schema of the package `notes` (see the module).
    pub const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "authors": {
            "fields": {
                "name": { "type": "text", "required": false },
                "user": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "user": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "user": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "cascade", "required": true },
                "parent": { "type": "relation", "target": "notes", "onDelete": "setNull", "required": false },
                "label": { "type": "relation", "target": "labels", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }, { "fields": ["parent"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "body": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }, { "fields": ["author"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "labels": {
            "fields": { "project": { "type": "text", "required": true }, "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "tasks": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": true },
                "project": { "type": "text", "required": true },
                "title": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

    /// The address of `notes`.
    pub const NOTES: &str = "notes/notes";
    /// The address of `authors`.
    pub const AUTHORS: &str = "notes/authors";
    /// The address of `comments`.
    pub const COMMENTS: &str = "notes/comments";
    /// The address of `tasks`.
    pub const TASKS: &str = "notes/tasks";
    /// The address of `labels`.
    pub const LABELS: &str = "notes/labels";
    /// The address of `members`.
    pub const MEMBERS: &str = "notes/members";

    /// The users of a case; connection `i` is of `USERS[i]`.
    pub const USERS: [&str; 3] = ["alice", "bob", "carol"];
    /// The projects of `labels`, `tasks` and `members`.
    pub const PROJECTS: [&str; 2] = ["p0", "p1"];
    /// The titles of notes.
    pub const TITLES: [&str; 3] = ["a", "b", "c"];
    /// The names of authors.
    pub const NAMES: [&str; 3] = ["x", "y", "z"];
    /// The values of the hidden field `secret`.
    pub const SECRETS: [&str; 2] = ["s0", "s1"];
    /// The note seeds of a generated write.
    pub const NOTE_IDS: usize = 6;
    /// The author seeds of a generated write.
    pub const AUTHOR_IDS: usize = 3;
    /// The comment seeds of a generated write.
    pub const COMMENT_IDS: usize = 10;
    /// The task seeds of a generated write.
    pub const TASK_IDS: usize = 5;
    /// The label seeds of a generated write.
    pub const LABEL_IDS: usize = 2;

    /// A change of a note.
    #[derive(Debug, Clone)]
    pub enum NoteSet {
        /// The title, an index into [`TITLES`].
        Title(usize),
        /// The rank.
        Rank(Option<i64>),
        /// The owner, an index into [`USERS`].
        Owner(usize),
        /// The rule field.
        Private(bool),
        /// A link: the author.
        Author(usize),
        /// A link: the parent note (a self-relation).
        Parent(Option<usize>),
        /// A link: the label (a dependent target).
        Label(Option<usize>),
    }

    /// A change of an author.
    #[derive(Debug, Clone)]
    pub enum AuthorSet {
        /// The name, an index into [`NAMES`].
        Name(usize),
        /// The rule field.
        Private(bool),
        /// The field that only the author's own user reads.
        Secret(Option<usize>),
        /// The user, an index into [`USERS`].
        User(usize),
    }

    /// A change of a comment.
    #[derive(Debug, Clone)]
    pub enum CommentSet {
        /// A move between parents (or to none).
        Note(Option<usize>),
        /// A link: the author.
        Author(Option<usize>),
        /// The rule field.
        Private(bool),
        /// The owner, an index into [`USERS`].
        Owner(usize),
    }

    /// One write. Each number of a row is a seed until [`fit`] moves it to a row that exists (for an insert,
    /// to a new id); each other number is an index into the lists of this module.
    #[derive(Debug, Clone)]
    pub enum Op {
        /// A new note.
        NoteInsert {
            /// The note.
            note: usize,
            /// The title.
            title: usize,
            /// The rank.
            rank: Option<i64>,
            /// The owner.
            owner: usize,
            /// The rule field.
            private: bool,
            /// The author (a link).
            author: usize,
            /// The parent note (a link).
            parent: Option<usize>,
            /// The label (a link).
            label: Option<usize>,
        },
        /// A change of a note.
        NoteSet {
            /// The note.
            note: usize,
            /// The change.
            set: NoteSet,
        },
        /// Cascades to the note's comments and tasks; sets the `parent` of its children to null.
        NoteDelete {
            /// The note.
            note: usize,
        },
        /// A new author.
        AuthorInsert {
            /// The author.
            author: usize,
            /// The user.
            user: usize,
            /// The rule field.
            private: bool,
            /// The hidden field.
            secret: Option<usize>,
        },
        /// A change of an author.
        AuthorSet {
            /// The author.
            author: usize,
            /// The change.
            set: AuthorSet,
        },
        /// Cascades to the author's notes (and their comments and tasks); sets `comments.author` to null.
        AuthorDelete {
            /// The author.
            author: usize,
        },
        /// A new comment.
        CommentInsert {
            /// The comment.
            comment: usize,
            /// The note (a link).
            note: Option<usize>,
            /// The author (a link).
            author: Option<usize>,
            /// The owner.
            owner: usize,
            /// The rule field.
            private: bool,
        },
        /// A change of a comment.
        CommentSet {
            /// The comment.
            comment: usize,
            /// The change.
            set: CommentSet,
        },
        /// A delete of a comment.
        CommentDelete {
            /// The comment.
            comment: usize,
        },
        /// A new task.
        TaskInsert {
            /// The task.
            task: usize,
            /// The note (a link).
            note: usize,
            /// The project.
            project: usize,
        },
        /// A task moves to another note.
        TaskMove {
            /// The task.
            task: usize,
            /// The note.
            note: usize,
        },
        /// A change of a task's project (who may read it).
        TaskProject {
            /// The task.
            task: usize,
            /// The project.
            project: usize,
        },
        /// A delete of a task.
        TaskDelete {
            /// The task.
            task: usize,
        },
        /// A new label.
        LabelInsert {
            /// The label.
            label: usize,
            /// The project.
            project: usize,
        },
        /// A change of a label's project (who may read it).
        LabelProject {
            /// The label.
            label: usize,
            /// The project.
            project: usize,
        },
        /// Sets the `label` of its notes to null.
        LabelDelete {
            /// The label.
            label: usize,
        },
        /// A membership: the user reads the labels and tasks of the project.
        MemberInsert {
            /// The project.
            project: usize,
            /// The user.
            user: usize,
        },
        /// The end of a membership.
        MemberDelete {
            /// The project.
            project: usize,
            /// The user.
            user: usize,
        },
    }

    impl Op {
        /// The kind of the write, for the coverage counts.
        #[must_use]
        pub fn kind(&self) -> &'static str {
            match self {
                Op::NoteInsert { .. } => "note insert",
                Op::NoteSet { set: NoteSet::Author(_) | NoteSet::Parent(_) | NoteSet::Label(_), .. } => "note link update",
                Op::NoteSet { set: NoteSet::Title(_) | NoteSet::Rank(_), .. } => "note filter or window update",
                Op::NoteSet { set: NoteSet::Owner(_) | NoteSet::Private(_), .. } => "note rule update",
                Op::NoteDelete { .. } => "note delete (cascade, setNull)",
                Op::AuthorInsert { .. } => "author insert",
                Op::AuthorSet { set: AuthorSet::Secret(_), .. } => "hidden field update",
                Op::AuthorSet { set: AuthorSet::Name(_), .. } => "author content update",
                Op::AuthorSet { set: AuthorSet::Private(_) | AuthorSet::User(_), .. } => "author rule update",
                Op::AuthorDelete { .. } => "author delete (cascade, setNull)",
                Op::CommentInsert { .. } => "comment insert",
                Op::CommentSet { set: CommentSet::Note(_), .. } => "comment move",
                Op::CommentSet { set: CommentSet::Author(_), .. } => "comment link update",
                Op::CommentSet { set: CommentSet::Private(_) | CommentSet::Owner(_), .. } => "comment rule update",
                Op::CommentDelete { .. } => "comment delete",
                Op::TaskInsert { .. } => "task insert",
                Op::TaskMove { .. } => "task move",
                Op::TaskProject { .. } => "task project update",
                Op::TaskDelete { .. } => "task delete",
                Op::LabelInsert { .. } => "label insert",
                Op::LabelProject { .. } => "label project update",
                Op::LabelDelete { .. } => "label delete (setNull)",
                Op::MemberInsert { .. } => "member insert",
                Op::MemberDelete { .. } => "member delete",
            }
        }
    }

    /// The id of the note of index `index`.
    #[must_use]
    pub fn note_id(index: usize) -> String {
        test_id(&format!("n{index}"))
    }

    /// The id of the author of index `index`.
    #[must_use]
    pub fn author_id(index: usize) -> String {
        test_id(&format!("a{index}"))
    }

    /// The id of the comment of index `index`.
    #[must_use]
    pub fn comment_id(index: usize) -> String {
        test_id(&format!("c{index}"))
    }

    /// The id of the task of index `index`.
    #[must_use]
    pub fn task_id(index: usize) -> String {
        test_id(&format!("t{index}"))
    }

    /// The id of the label of index `index`.
    #[must_use]
    pub fn label_id(index: usize) -> String {
        test_id(&format!("l{index}"))
    }

    /// The id of the membership of the user `user` in the project `project`.
    #[must_use]
    pub fn member_id(project: usize, user: usize) -> String {
        test_id(&format!("m{project}{user}"))
    }

    /// The id of the user `USERS[index]`.
    #[must_use]
    pub fn user_id(index: usize) -> String {
        test_id(USERS[index])
    }

    fn optional(value: Option<usize>, id: impl FnOnce(usize) -> String) -> Value {
        value.map_or(Value::Null, |value| json!(id(value)))
    }

    /// The JSON of `op`, as an element of the `ops` of a `write` frame.
    #[must_use]
    pub fn op_json(op: &Op) -> Value {
        let update = |collection: &str, id: String, set: Value| json!({"op": "update", "collection": collection, "id": id, "set": set});
        let delete = |collection: &str, id: String| json!({"op": "delete", "collection": collection, "id": id});
        let insert = |collection: &str, row: Value| json!({"op": "insert", "collection": collection, "row": row});
        match op {
            Op::NoteInsert { note, title, rank, owner, private, author, parent, label } => insert(
                NOTES,
                json!({"id": note_id(*note), "title": TITLES[*title], "rank": rank, "owner": user_id(*owner), "private": private,
                       "author": author_id(*author), "parent": optional(*parent, note_id), "label": optional(*label, label_id)}),
            ),
            Op::NoteSet { note, set } => {
                let set = match set {
                    NoteSet::Title(title) => json!({"title": TITLES[*title]}),
                    NoteSet::Rank(rank) => json!({"rank": rank}),
                    NoteSet::Owner(owner) => json!({"owner": user_id(*owner)}),
                    NoteSet::Private(private) => json!({"private": private}),
                    NoteSet::Author(author) => json!({"author": author_id(*author)}),
                    NoteSet::Parent(parent) => json!({"parent": optional(*parent, note_id)}),
                    NoteSet::Label(label) => json!({"label": optional(*label, label_id)}),
                };
                update(NOTES, note_id(*note), set)
            }
            Op::NoteDelete { note } => delete(NOTES, note_id(*note)),
            Op::AuthorInsert { author, user, private, secret } => insert(
                AUTHORS,
                json!({"id": author_id(*author), "name": NAMES[0], "user": user_id(*user), "private": private,
                       "secret": secret.map_or(Value::Null, |secret| json!(SECRETS[secret]))}),
            ),
            Op::AuthorSet { author, set } => {
                let set = match set {
                    AuthorSet::Name(name) => json!({"name": NAMES[*name]}),
                    AuthorSet::Private(private) => json!({"private": private}),
                    AuthorSet::Secret(secret) => json!({"secret": secret.map_or(Value::Null, |secret| json!(SECRETS[secret]))}),
                    AuthorSet::User(user) => json!({"user": user_id(*user)}),
                };
                update(AUTHORS, author_id(*author), set)
            }
            Op::AuthorDelete { author } => delete(AUTHORS, author_id(*author)),
            Op::CommentInsert { comment, note, author, owner, private } => insert(
                COMMENTS,
                json!({"id": comment_id(*comment), "note": optional(*note, note_id), "author": optional(*author, author_id),
                       "owner": user_id(*owner), "private": private, "body": "b"}),
            ),
            Op::CommentSet { comment, set } => {
                let set = match set {
                    CommentSet::Note(note) => json!({"note": optional(*note, note_id)}),
                    CommentSet::Author(author) => json!({"author": optional(*author, author_id)}),
                    CommentSet::Private(private) => json!({"private": private}),
                    CommentSet::Owner(owner) => json!({"owner": user_id(*owner)}),
                };
                update(COMMENTS, comment_id(*comment), set)
            }
            Op::CommentDelete { comment } => delete(COMMENTS, comment_id(*comment)),
            Op::TaskInsert { task, note, project } => {
                insert(TASKS, json!({"id": task_id(*task), "note": note_id(*note), "project": PROJECTS[*project], "title": "t"}))
            }
            Op::TaskMove { task, note } => update(TASKS, task_id(*task), json!({"note": note_id(*note)})),
            Op::TaskProject { task, project } => update(TASKS, task_id(*task), json!({"project": PROJECTS[*project]})),
            Op::TaskDelete { task } => delete(TASKS, task_id(*task)),
            Op::LabelInsert { label, project } => {
                insert(LABELS, json!({"id": label_id(*label), "project": PROJECTS[*project], "name": "l"}))
            }
            Op::LabelProject { label, project } => update(LABELS, label_id(*label), json!({"project": PROJECTS[*project]})),
            Op::LabelDelete { label } => delete(LABELS, label_id(*label)),
            Op::MemberInsert { project, user } => {
                insert(MEMBERS, json!({"id": member_id(*project, *user), "project": PROJECTS[*project], "user": user_id(*user)}))
            }
            Op::MemberDelete { project, user } => delete(MEMBERS, member_id(*project, *user)),
        }
    }

    /// The ids that exist now, read with SQL, as indexes (rows whose name is not a letter and a number, such as
    /// the flood of the expand property, are left out).
    #[derive(Debug, Default, Clone)]
    pub struct Stored {
        /// The notes.
        pub notes: Vec<usize>,
        /// The authors.
        pub authors: Vec<usize>,
        /// The comments.
        pub comments: Vec<usize>,
        /// The tasks.
        pub tasks: Vec<usize>,
        /// The labels.
        pub labels: Vec<usize>,
        /// The memberships: (project, user).
        pub members: Vec<(usize, usize)>,
    }

    fn add_index(list: &mut Vec<usize>, index: usize) {
        if !list.contains(&index) {
            list.push(index);
        }
    }

    impl Stored {
        /// The ids after `op`, so that the next op of the same batch fits too. A cascade is left out: an op that
        /// names a row that a cascade deleted fails its batch, which is a case too.
        pub fn after(&mut self, op: &Op) {
            match op {
                Op::NoteInsert { note, .. } => add_index(&mut self.notes, *note),
                Op::NoteDelete { note } => self.notes.retain(|index| index != note),
                Op::AuthorInsert { author, .. } => add_index(&mut self.authors, *author),
                Op::AuthorDelete { author } => self.authors.retain(|index| index != author),
                Op::CommentInsert { comment, .. } => add_index(&mut self.comments, *comment),
                Op::CommentDelete { comment } => self.comments.retain(|index| index != comment),
                Op::TaskInsert { task, .. } => add_index(&mut self.tasks, *task),
                Op::TaskDelete { task } => self.tasks.retain(|index| index != task),
                Op::LabelInsert { label, .. } => add_index(&mut self.labels, *label),
                Op::LabelDelete { label } => self.labels.retain(|index| index != label),
                Op::MemberInsert { project, user } => {
                    if !self.members.contains(&(*project, *user)) {
                        self.members.push((*project, *user));
                    }
                }
                Op::MemberDelete { project, user } => self.members.retain(|pair| *pair != (*project, *user)),
                _ => {}
            }
        }
    }

    /// The ids of the rows of `sql` (one text column), with an optional bound value.
    ///
    /// # Panics
    ///
    /// When the statement fails.
    #[must_use]
    pub fn ids(server: &TestServer, sql: &'static str, parameter: Option<String>) -> Vec<String> {
        server
            .database
            .with_writer(move |conn| {
                let mut statement = conn.prepare(sql).unwrap();
                let values: Vec<String> = match parameter {
                    Some(value) => statement.query_map([value], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect(),
                    None => statement.query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap).collect(),
                };
                drop(statement);
                values
            })
            .unwrap()
    }

    /// The ids that exist now.
    ///
    /// # Panics
    ///
    /// When a read fails.
    #[must_use]
    pub fn stored(server: &TestServer) -> Stored {
        // Each id is the `test_id` of a letter and an index ("n3"); other names are not counted.
        let names = |sql: &'static str| -> Vec<String> { ids(server, sql, None).iter().map(|id| name_of(id)).collect() };
        let indexes = |sql: &'static str, letter: char| -> Vec<usize> {
            names(sql).iter().filter_map(|name| name.strip_prefix(letter)?.parse().ok()).collect()
        };
        Stored {
            notes: indexes("SELECT id FROM notes_notes ORDER BY id", 'n'),
            authors: indexes("SELECT id FROM notes_authors ORDER BY id", 'a'),
            comments: indexes("SELECT id FROM notes_comments ORDER BY id", 'c'),
            tasks: indexes("SELECT id FROM notes_tasks ORDER BY id", 't'),
            labels: indexes("SELECT id FROM notes_labels ORDER BY id", 'l'),
            members: names("SELECT id FROM notes_members ORDER BY id")
                .iter()
                .map(|name| (name[1..2].parse().unwrap(), name[2..3].parse().unwrap()))
                .collect(),
        }
    }

    /// The next new index of each kind of row: an insert never takes an id that a row of the case had before.
    #[derive(Debug, Default, Clone)]
    pub struct Fresh(BTreeMap<char, usize>);

    impl Fresh {
        /// The indexes above every index of `now`.
        #[must_use]
        pub fn above(now: &Stored) -> Fresh {
            let next = |list: &[usize]| list.iter().max().map_or(0, |max| max + 1);
            Fresh(BTreeMap::from([
                ('n', next(&now.notes)),
                ('a', next(&now.authors)),
                ('c', next(&now.comments)),
                ('t', next(&now.tasks)),
                ('l', next(&now.labels)),
            ]))
        }

        /// A new index for a row whose name starts with `letter` (`n` for a note, `a`, `c`, `t`, `l`).
        pub fn take(&mut self, letter: char) -> usize {
            let next = self.0.entry(letter).or_default();
            *next += 1;
            *next - 1
        }
    }

    /// The element of `list` that `seed` picks, or none when `list` is empty.
    #[must_use]
    pub fn pick(list: &[usize], seed: usize) -> Option<usize> {
        (!list.is_empty()).then(|| list[seed % list.len()])
    }

    /// `op` moved to ids that exist (an update, a delete) or to a new id (an insert), and to link values that
    /// exist, when there are such ids: without it most batches fail.
    #[must_use]
    pub fn fit(op: &Op, now: &Stored, fresh: &mut Fresh) -> Op {
        let existing = |list: &[usize], seed: usize| pick(list, seed).unwrap_or(seed);
        let link = |list: &[usize], seed: Option<usize>| seed.and_then(|seed| pick(list, seed));
        let mut fitted = op.clone();
        match &mut fitted {
            Op::NoteInsert { note, author, parent, label, .. } => {
                *note = fresh.take('n');
                *author = existing(&now.authors, *author);
                *parent = link(&now.notes, *parent);
                *label = link(&now.labels, *label);
            }
            Op::NoteSet { note, set } => {
                *note = existing(&now.notes, *note);
                match set {
                    NoteSet::Author(author) => *author = existing(&now.authors, *author),
                    NoteSet::Parent(parent) => *parent = link(&now.notes, *parent),
                    NoteSet::Label(label) => *label = link(&now.labels, *label),
                    _ => {}
                }
            }
            Op::NoteDelete { note } => *note = existing(&now.notes, *note),
            Op::AuthorInsert { author, .. } => *author = fresh.take('a'),
            Op::AuthorSet { author, .. } | Op::AuthorDelete { author } => *author = existing(&now.authors, *author),
            Op::CommentInsert { comment, note, author, .. } => {
                *comment = fresh.take('c');
                *note = link(&now.notes, *note);
                *author = link(&now.authors, *author);
            }
            Op::CommentSet { comment, set } => {
                *comment = existing(&now.comments, *comment);
                match set {
                    CommentSet::Note(note) => *note = link(&now.notes, *note),
                    CommentSet::Author(author) => *author = link(&now.authors, *author),
                    _ => {}
                }
            }
            Op::CommentDelete { comment } => *comment = existing(&now.comments, *comment),
            Op::TaskInsert { task, note, .. } => {
                *task = fresh.take('t');
                *note = existing(&now.notes, *note);
            }
            Op::TaskMove { task, note } => {
                *task = existing(&now.tasks, *task);
                *note = existing(&now.notes, *note);
            }
            Op::TaskProject { task, .. } | Op::TaskDelete { task } => *task = existing(&now.tasks, *task),
            Op::LabelInsert { label, .. } => *label = fresh.take('l'),
            Op::LabelProject { label, .. } | Op::LabelDelete { label } => *label = existing(&now.labels, *label),
            Op::MemberInsert { project, user } => {
                let absent: Vec<(usize, usize)> = (0..PROJECTS.len())
                    .flat_map(|p| (0..USERS.len()).map(move |u| (p, u)))
                    .filter(|pair| !now.members.contains(pair))
                    .collect();
                if !absent.is_empty() {
                    (*project, *user) = absent[(*project * USERS.len() + *user) % absent.len()];
                }
            }
            Op::MemberDelete { project, user } => {
                if !now.members.is_empty() {
                    (*project, *user) = now.members[(*project * USERS.len() + *user) % now.members.len()];
                }
            }
        }
        fitted
    }

    /// The segments of a path from each collection (by short name): (segment, target collection's short name).
    #[must_use]
    pub fn segments(collection: &str) -> &'static [(&'static str, &'static str)] {
        match collection {
            "notes" => &[
                ("author", "authors"),
                ("parent", "notes"),
                ("label", "labels"),
                ("comments_via_note", "comments"),
                ("tasks_via_note", "tasks"),
                ("notes_via_parent", "notes"),
            ],
            "authors" => &[("notes_via_author", "notes"), ("comments_via_author", "comments")],
            "comments" => &[("note", "notes"), ("author", "authors")],
            "tasks" => &[("note", "notes")],
            _ => &[],
        }
    }

    /// Paths from `notes` that random walks reach less often: back, forward, back and the other shapes of
    /// depth 3.
    pub const FIXED_PATHS: [&str; 8] = [
        "comments_via_note.author.notes_via_author",
        "author.notes_via_author.comments_via_note",
        "comments_via_note.author",
        "notes_via_parent.comments_via_note.author",
        "parent.parent.author",
        "tasks_via_note",
        "label",
        "author.comments_via_author.note",
    ];

    /// How a path of a subscription of `notes` is made.
    #[derive(Debug, Clone)]
    pub enum PathKind {
        /// A random walk: its depth seed, then one seed for each segment.
        Walk(usize, [usize; 3]),
        /// One of [`FIXED_PATHS`].
        Fixed(usize),
    }

    /// The path of `kind`, from `notes`.
    #[must_use]
    pub fn path_of(kind: &PathKind) -> String {
        match kind {
            PathKind::Fixed(index) => FIXED_PATHS[index % FIXED_PATHS.len()].to_string(),
            PathKind::Walk(depth, seeds) => {
                let mut collection = "notes";
                let mut path: Vec<&str> = Vec::new();
                for seed in seeds.iter().take(1 + depth % 3) {
                    let choices = segments(collection);
                    if choices.is_empty() {
                        break;
                    }
                    let (segment, target) = choices[seed % choices.len()];
                    path.push(segment);
                    collection = target;
                }
                path.join(".")
            }
        }
    }

    /// The segments of a path from `notes`: (from, segment, to), by short collection names.
    ///
    /// # Panics
    ///
    /// When a segment is not one of [`segments`].
    #[must_use]
    pub fn walk(path: &str) -> Vec<(&'static str, &'static str, &'static str)> {
        let mut collection = "notes";
        let mut out = Vec::new();
        for segment in path.split('.') {
            let &(name, target) = segments(collection).iter().find(|(name, _)| *name == segment).expect("a generated segment");
            out.push((collection, name, target));
            collection = target;
        }
        out
    }

    /// The shape of a path: `F` for a forward segment, `B` for a back one.
    #[must_use]
    pub fn shape(path: &str) -> String {
        walk(path).iter().map(|(_, segment, _)| if segment.contains("_via_") { 'B' } else { 'F' }).collect()
    }

    /// The first rows of a case, one commit: the authors, the labels, notes of each author (a chain of parents),
    /// three comments of n0 and one of n1, two tasks, and memberships, so that every node has rows from the start.
    #[must_use]
    pub fn first_rows() -> Vec<Op> {
        let mut first: Vec<Op> =
            (0..AUTHOR_IDS).map(|author| Op::AuthorInsert { author, user: author, private: author == 2, secret: Some(0) }).collect();
        first.extend((0..LABEL_IDS).map(|label| Op::LabelInsert { label, project: label }));
        first.extend((0..4).map(|note| Op::NoteInsert {
            note,
            title: note % TITLES.len(),
            rank: Some(i64::try_from(note).expect("a small index") - 1),
            owner: note % USERS.len(),
            private: note == 3,
            author: note % AUTHOR_IDS,
            parent: note.checked_sub(1),
            label: Some(note % LABEL_IDS),
        }));
        first.extend([0, 0, 0, 1].into_iter().enumerate().map(|(comment, note)| Op::CommentInsert {
            comment: comment * 2 + 1,
            note: Some(note),
            author: Some(comment % AUTHOR_IDS),
            owner: comment % USERS.len(),
            private: comment == 2,
        }));
        first.extend([Op::TaskInsert { task: 0, note: 0, project: 0 }, Op::TaskInsert { task: 1, note: 1, project: 1 }]);
        first.extend([Op::MemberInsert { project: 0, user: 0 }, Op::MemberInsert { project: 1, user: 1 }]);
        first
    }

    /// The filters of a root of `notes`: none, on the rule fields, on the window fields, and on a link.
    #[must_use]
    pub fn filter_json(index: usize) -> Value {
        match index {
            0 => Value::Null,
            1 => json!({"private": {"_eq": false}}),
            2 => json!({"rank": {"_gte": 0}}),
            3 => json!({"title": {"_in": ["a", "b"]}}),
            4 => json!({"owner": {"_eq": user_id(1)}}),
            _ => json!({"author": {"_eq": author_id(0)}}),
        }
    }
}
