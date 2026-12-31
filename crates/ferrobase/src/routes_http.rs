//! The HTTP layer of routes (plan 3b, Task 13): `/api/<package>` and `/api/<package>/{*path}` for each method, by the one
//! route `/api/{*rest}`. Each other path below `/api/` is the 404 JSON of `ferrobase_auth::http::not_found_answer`.
//!
//! A request goes in this order: the pool of now, the match in the table of its generation, the bearer, the body, the
//! call, and the answer. The layer decides nothing about the data: the call runs the route function, and the rules see
//! the caller.
use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ALLOW, AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_LENGTH,
    CONTENT_TYPE, COOKIE, ORIGIN, RETRY_AFTER, SET_COOKIE, WWW_AUTHENTICATE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::any;
use bytes::Bytes;
use ferrobase_auth::AuthAuthenticator;
use ferrobase_auth::http::address::{client_address, limit_key};
use ferrobase_auth::http::guard::{INSECURE_TRANSPORT, USER_AGENT_CHARS, forwarded_for};
use ferrobase_auth::http::session_routes::refresh_cookie;
use ferrobase_auth::http::{PlainHttpPeers, TlsTransport};
use ferrobase_auth::secrets::MacLabel;
use ferrobase_auth::service::Auth;
use ferrobase_auth::throttle::{LimitClass, Throttle, ThrottleKey};
use ferrobase_data::{Clock, DbError, PackageName, SessionKindValue};
use ferrobase_js::package_sessions::{AppSessions, RouteClient, RouteSessionSlot};
use ferrobase_js::{
    ADDRESS_HEADERS, BodyEnd, CHUNK_BYTES, CallerCheck, CallerGone, ClientAddress, Pool, Recheck, RouteBody, RouteIdentity, RouteLimits,
    RouteLookup, RouteRequest, RouteResponse, RouteResponseBody, RouteScopes, ScopeNeed,
};
use ferrobase_packages::package_auth::{BearerRefusal, bearer_refusal, parse_bearer};
use ferrobase_sync::auth::{AuthRefusal, Authenticator, Binding, Identity};
use futures_util::StreamExt;
use http_body_util::{BodyStream, StreamBody};
use hyper::body::Frame;
use ipnet::IpNet;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

use crate::rust_runtime::{RoutesSource, RustRoutes, normalize_dot_segments, with_path};

/// The path below which the routes of the packages are: `/api/<package>`.
const PREFIX: &str = "/api/";

/// The package name and the path after it (the raw path of `uri`, which has no query: the query is the part after `?`
/// and is never a part of a parameter) of a path below `/api/`: `/api/notes` gives `("notes", "")`, `/api/notes/` gives
/// `("notes", "/")`. `None` when the first segment is not a package name.
fn package_and_path(uri_path: &str) -> Option<(&str, &str)> {
    let rest = uri_path.strip_prefix(PREFIX)?;
    let end = rest.find('/').unwrap_or(rest.len());
    let (name, path) = rest.split_at(end);
    PackageName::parse(name).ok()?;
    Some((name, path))
}

/// The 404 JSON of `/api/{*rest}` of auth: no route has this path.
fn not_found_json() -> Response {
    let error = ferrobase_auth::http::not_found_answer();
    refuse(error.status, error.code, &error.message)
}

/// The chunks of a request body that wait for the route: the HTTP side reads ahead by at most this many.
const BODY_CHUNKS: usize = 4;

/// The start of the name of a cookie that a route must not set, in lower case: the cookies of 1c (`__Host-fb_refresh`,
/// `__Host-fb_oauth`). A test compares it with the constants of 1c.
const RESERVED_COOKIE: &str = "__host-fb_";

/// Why a bearer gives no caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerRefusal {
    /// The code of the error body.
    pub code: &'static str,
    /// The HTTP status.
    pub status: u16,
    /// The message for the client.
    pub message: String,
    /// The seconds after which the client may send the request again (a 429 and a 503).
    pub retry_after: Option<u64>,
}

impl CallerRefusal {
    fn of(code: &'static str, status: u16, message: &str) -> CallerRefusal {
        CallerRefusal { code, status, message: message.to_string(), retry_after: None }
    }
}

/// Who the bearer of a route request is (ruling 8): the `Authenticator` of 1c, through [`AuthRouteCaller`].
pub trait RouteCaller: Send + Sync {
    /// The client address of a request from `peer` with the `X-Forwarded-For` value `forwarded_for`. The default reads
    /// no header and gives the canonical form of the peer (an IPv4 address in IPv6 form is the IPv4 address).
    fn client_address(&self, peer: IpAddr, _forwarded_for: Option<&str>) -> IpAddr {
        peer.to_canonical()
    }

    /// Counts one request of the client address `client` in the limit of each route (ruling 28), before the bearer is
    /// read. The default counts nothing.
    ///
    /// # Errors
    ///
    /// `rate_limited` (429) with the wait.
    fn admit(&self, _client: IpAddr) -> Result<(), CallerRefusal> {
        Ok(())
    }

    /// The caller of the bearer `token`.
    fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>>;

    /// The full identity of the bearer `token`, with its binding (the v1 data API, `api_caller`): a [`RouteIdentity`]
    /// has no binding. The default refuses each bearer (`invalid_token`, 401).
    fn identity<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = Result<Identity, CallerRefusal>> + Send + 'a>> {
        Box::pin(async { Err(invalid_token()) })
    }
}

/// The refusal of a bearer that gives no caller.
fn invalid_token() -> CallerRefusal {
    CallerRefusal::of("invalid_token", 401, "the token is not valid")
}

/// A caller source that refuses each bearer (`invalid_token`, 401): for a server with no auth service.
pub struct NoCallers;

impl RouteCaller for NoCallers {
    fn caller<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        Box::pin(async { Err(invalid_token()) })
    }
}

/// The caller of a route from the authenticator of 1c, on a blocking thread (fact F34): the read of a session is a read
/// of the database.
pub struct AuthRouteCaller {
    /// Who a token is.
    pub authenticator: Arc<dyn Authenticator>,
    /// The counters of 1c: each request of a route counts in class `G` by client address (ruling 28).
    throttle: Arc<Throttle>,
    /// The proxies whose `X-Forwarded-For` is read (the settings of 1c).
    trusted_proxies: Vec<IpNet>,
}

impl AuthRouteCaller {
    /// The caller source of the auth service `auth`: its authenticator, its counters, and its trusted proxies.
    #[must_use]
    pub fn of(auth: &Arc<Auth>) -> AuthRouteCaller {
        AuthRouteCaller {
            authenticator: Arc::new(AuthAuthenticator::new(auth.clone())),
            throttle: auth.throttle().clone(),
            trusted_proxies: auth.settings().trusted_proxies.clone(),
        }
    }
}

/// The keys of `tokens` and `codes` (plan 3b, ruling 23) from the master key of 1c: the sub-keys `RouteToken` and
/// `RouteCode`. The master key is read at each use, so a rotation applies at once: each token and each live code of
/// before it is invalid, as an OTP code of 1c is (the sub-keys change; no stored hash is sealed again).
///
/// The key holds the service weakly, so the pool does not keep it alive after its stop (the service stops before the
/// database). A use when the service is gone is refused with `server_busy`.
pub struct MasterTokenKey(Weak<Auth>);

impl MasterTokenKey {
    /// The keys of the auth service `auth`.
    #[must_use]
    pub fn of(auth: &Arc<Auth>) -> MasterTokenKey {
        MasterTokenKey(Arc::downgrade(auth))
    }

    fn mac(&self, label: MacLabel, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        master_mac(&self.0, label, parts)
    }
}

/// The MAC of `parts` under the sub-key `label` of the current master key. The master key is read at each use, and the
/// service is held weakly: a use when the service is gone is refused with `server_busy`.
pub(crate) fn master_mac(auth: &Weak<Auth>, label: MacLabel, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
    let auth = auth.upgrade().ok_or_else(|| DbError {
        code: "server_busy",
        message: "the server is stopping".to_string(),
        field: None,
        reason: None,
    })?;
    let master = auth.master();
    Ok(master.mac_key(label).mac(parts))
}

impl ferrobase_js::TokenKey for MasterTokenKey {
    fn token_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        self.mac(MacLabel::RouteToken, parts)
    }

    fn code_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        self.mac(MacLabel::RouteCode, parts)
    }
}

/// The purpose of a share token (plan 2d-3 ruling 17).
pub const SHARE_PURPOSE: &str = "yjs.share";

/// The share verifier of the binary (spec 2d section 14.5; plan 2d-3 ruling 17): a share token is a token of `tokens`
/// (purpose `yjs.share`) bound to its package, whose subject is that package and whose data is
/// `{ "c": collection, "i": row id, "f": field, "r": "read" | "edit", "s": [share collection, share row id] }`. The
/// share collection is a collection of the same package. The MAC covers the package, so the subject that chooses the
/// key cannot name another package. Each failure but the expiry is the one refusal `invalid_token`.
pub struct ShareTokens {
    key: Arc<dyn ferrobase_js::TokenKey>,
    clock: Arc<dyn Clock>,
}

impl ShareTokens {
    /// The verifier with the keys of `auth`, on the clock `clock` (the clock of the database, as `tokens.verify`).
    #[must_use]
    pub fn of(auth: &Arc<Auth>, clock: Arc<dyn Clock>) -> ShareTokens {
        ShareTokens::with_key(Arc::new(MasterTokenKey::of(auth)), clock)
    }

    /// The verifier with the token key `key`, on the clock `clock`.
    #[must_use]
    pub fn with_key(key: Arc<dyn ferrobase_js::TokenKey>, clock: Arc<dyn Clock>) -> ShareTokens {
        ShareTokens { key, clock }
    }
}

/// The claims of the data of a verified share token of `package` that ends at `expires_at`; `None` for data of another
/// shape, a role that is not `read` or `edit`, or a share collection of another package.
fn share_claims(package: &str, data: &Value, expires_at: i64) -> Option<ferrobase_sync::rooms::share::ShareClaims> {
    let text = |name: &str| data.get(name).and_then(Value::as_str);
    let collection = ferrobase_data::CollectionName::parse(text("c")?).ok()?;
    let record = text("i").filter(|id| !id.is_empty())?;
    let field = text("f").filter(|field| !field.is_empty())?;
    let edit = match text("r")? {
        "edit" => true,
        "read" => false,
        _ => return None,
    };
    let [share_collection, share_id] = data.get("s")?.as_array()?.as_slice() else { return None };
    let share_collection = ferrobase_data::CollectionName::parse(share_collection.as_str()?).ok()?;
    let share_id = share_id.as_str().filter(|id| !id.is_empty())?;
    if share_collection.package().map(PackageName::as_str) != Some(package) {
        return None;
    }
    Some(ferrobase_sync::rooms::share::ShareClaims {
        document: ferrobase_data::yjs::DocTarget { collection, record: ferrobase_data::RowId::from(record), field: field.to_string() },
        edit,
        share: (share_collection, ferrobase_data::RowId::from(share_id)),
        package: package.to_string(),
        expires_at,
    })
}

impl ferrobase_sync::rooms::share::ShareVerifier for ShareTokens {
    fn verify(&self, token: &str) -> Result<ferrobase_sync::rooms::share::ShareClaims, AuthRefusal> {
        let package = ferrobase_js::claimed_subject(token).ok_or(AuthRefusal::InvalidToken)?;
        let verified =
            ferrobase_js::verify(self.key.as_ref(), &package, token, SHARE_PURPOSE, self.clock.now_ms()).map_err(
                |refused| match refused.code {
                    "token_expired" => AuthRefusal::TokenExpired,
                    "server_busy" => AuthRefusal::Busy,
                    _ => AuthRefusal::InvalidToken,
                },
            )?;
        // The MAC covers the package: a verified token's subject is the package that signed it.
        if verified.subject != package {
            return Err(AuthRefusal::InvalidToken);
        }
        let claims = share_claims(&package, &verified.data, verified.expires_at).ok_or(AuthRefusal::InvalidToken)?;
        // Plan 2d-3 ruling 53 (owner decision): a package may share a document of another package. The line names the
        // two packages only: no token, no row and no user.
        let document_package = claims.document.collection.package().map(PackageName::as_str);
        if document_package != Some(package.as_str()) {
            // No parent span: a caller's span can name a user (review N1).
            tracing::info!(
                parent: None,
                minter = %package,
                document_package = document_package.unwrap_or("core"),
                "a share token for a document of another package"
            );
        }
        Ok(claims)
    }
}

/// The refusal of a bearer, by its code (fact F36): the map that Rust package routes use too.
fn refusal_of(refusal: &AuthRefusal) -> CallerRefusal {
    let refusal = bearer_refusal(refusal);
    CallerRefusal {
        code: refusal.code(),
        status: refusal.status(),
        message: refusal.message().to_string(),
        retry_after: refusal.retry_after(),
    }
}

fn storage_refusal() -> CallerRefusal {
    CallerRefusal::of("server_error", 500, "the server could not answer this request")
}

impl RouteCaller for AuthRouteCaller {
    /// The client of the request: behind a trusted proxy, the right-most entry of `X-Forwarded-For` that is not trusted.
    /// For the full rule (also the fallback when an entry is not an address, or when each entry is trusted), see
    /// [`ferrobase_auth::http::address::client_address`].
    fn client_address(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr {
        client_address(peer, forwarded_for, &self.trusted_proxies)
    }

    fn admit(&self, client: IpAddr) -> Result<(), CallerRefusal> {
        self.throttle.check(LimitClass::R, &ThrottleKey::Address(limit_key(client))).map_err(|error| CallerRefusal {
            code: error.code,
            status: error.status,
            message: error.message,
            retry_after: error.retry_after,
        })
    }

    fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        Box::pin(async move {
            let identity = authenticated(self.authenticator.clone(), Zeroizing::new(token.to_string())).await?;
            // The call reads the caller again before each write: the check holds the token for the life of the call.
            let recheck = recheck_of(self.authenticator.clone(), Zeroizing::new(token.to_string()));
            Ok(route_identity(identity, Some(recheck)))
        })
    }

    fn identity<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<Identity, CallerRefusal>> + Send + 'a>> {
        Box::pin(authenticated(self.authenticator.clone(), Zeroizing::new(token.to_string())))
    }
}

/// The identity of `token` from `authenticator`, read on a blocking thread (fact F34); a refusal through [`refusal_of`].
async fn authenticated(authenticator: Arc<dyn Authenticator>, token: Zeroizing<String>) -> Result<Identity, CallerRefusal> {
    let identity = match ferrobase_log::spawn_blocking(move || authenticator.authenticate(&token)).await {
        Ok(Ok(identity)) => identity,
        Ok(Err(refusal)) => return Err(refusal_of(&refusal)),
        Err(error) => {
            tracing::error!(%error, "the read of a session of a route request did not end");
            return Err(storage_refusal());
        }
    };
    // No token has the session kind of server code; a caller with it would act as server code. The same refusal as
    // `ferrobase_packages::package_auth` gives.
    if identity.user.session.kind == SessionKindValue::Server {
        tracing::error!("the authenticator gave a caller with the session kind of server code");
        return Err(storage_refusal());
    }
    Ok(identity)
}

/// The recheck of the caller of `token`, as a route runs it before each write (and a listener connection before each
/// call, plan 3c-2).
pub(crate) fn recheck_of(authenticator: Arc<dyn Authenticator>, token: Zeroizing<String>) -> Recheck {
    Recheck(Arc::new(TokenCheck { authenticator, token }))
}

/// The recheck of the caller of a socket connection that is bound to `binding`, before each write of a function that the
/// connection calls. It reads the row of the binding ([`Authenticator::recheck`]), not the `hello` token: the socket lives
/// for the session row (or the API token row), and the access token can end before it.
pub(crate) fn binding_recheck_of(authenticator: Arc<dyn Authenticator>, binding: Binding) -> Recheck {
    Recheck(Arc::new(BindingCheck { authenticator, binding }))
}

/// The identity of a route caller from the identity of the authenticator.
pub(crate) fn route_identity(identity: Identity, recheck: Option<Recheck>) -> RouteIdentity {
    let scopes = identity.scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
    let session = session_of(&identity.binding);
    RouteIdentity { user: identity.user, scopes, mark: identity.mark, session, recheck }
}

/// The id of the session row of `binding`; `None` for an API token.
pub(crate) fn session_of(binding: &Binding) -> Option<String> {
    match binding {
        Binding::Session { id, .. } => Some(id.clone()),
        Binding::ApiToken(_) => None,
    }
}

/// The caller of a token as it is now. Each refusal of the authenticator (an ended session, a disabled user, an actor who
/// may not act, a token that ended, a failed read) is a caller that is gone: a write fails closed.
struct TokenCheck {
    authenticator: Arc<dyn Authenticator>,
    token: Zeroizing<String>,
}

impl CallerCheck for TokenCheck {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        let identity = self.authenticator.authenticate(&self.token).map_err(gone_of)?;
        // As in `authenticated`: no token has the session kind of server code.
        if identity.user.session.kind == SessionKindValue::Server {
            tracing::error!("the authenticator gave a caller with the session kind of server code at a recheck");
            return Err(CallerGone::Fault);
        }
        Ok(route_identity(identity, None))
    }
}

/// The caller of a socket connection as it is now, from the row of its binding. Each refusal is a caller that is gone, as
/// for [`TokenCheck`].
struct BindingCheck {
    authenticator: Arc<dyn Authenticator>,
    binding: Binding,
}

impl CallerCheck for BindingCheck {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        self.authenticator.recheck(&self.binding).map(|identity| route_identity(identity, None)).map_err(gone_of)
    }
}

/// Why a recheck refused the caller: a fault of the read says nothing about the caller (the write is refused, and the
/// session is not ended); each other refusal is a caller that is gone.
fn gone_of(refusal: AuthRefusal) -> CallerGone {
    match refusal {
        AuthRefusal::Storage(detail) => {
            tracing::error!(%detail, "the recheck of the caller could not read its session");
            CallerGone::Fault
        }
        AuthRefusal::Busy => CallerGone::Fault,
        AuthRefusal::InvalidToken | AuthRefusal::TokenExpired | AuthRefusal::SessionEnded | AuthRefusal::UserDisabled => CallerGone::Ended,
    }
}

/// The default of `routes.streamGraceMs`: 30 s.
pub const DEFAULT_STREAM_GRACE: Duration = Duration::from_secs(30);

/// The default of `routes.streamMinBytesPerSecond`: 16 KiB each second (a slow phone on a poor network sends 30 to 50 KB).
pub const DEFAULT_STREAM_MIN_RATE: u64 = 16 * 1024;

/// The limits of the HTTP side of routes.
#[derive(Debug, Clone)]
pub struct RouteSettings {
    /// The most bytes of the body of a route that is not a `stream` route (1 MiB).
    pub body_limit: u64,
    /// The most bytes of the body of a `stream` route (1 GiB).
    pub stream_limit: u64,
    /// The limits of the call and of the wait for a place.
    pub limits: RouteLimits,
    /// The longest time to read the whole body of a route that is not a `stream` route (60 s). The body is read before
    /// the call takes a place, so a slow client holds a connection and a buffer, not a place of the pool.
    pub body_wait: Duration,
    /// The longest time between two frames of the body of a `stream` route (30 s): then the body is cut.
    pub stream_idle: Duration,
    /// The time that the body of a `stream` route has before its rate counts (30 s, `--route-stream-grace-ms`).
    pub stream_grace: Duration,
    /// The lowest rate of the body of a `stream` route after the grace, in bytes per second (16 KiB,
    /// `--route-stream-min-bytes-per-second`), in the last window of the grace's length. A call of a `stream` route holds
    /// its place while its body arrives, so a slower body ends with `408 request_timeout` and its call ends. The time in
    /// which the route reads no chunk does not count: only the time in which the server waits for the client.
    pub stream_min_rate: u64,
    /// The most bytes that the layer reads and drops after it refused a request with a body (1 MiB), so that the client
    /// reads the answer and not a reset.
    pub drain_bytes: u64,
    /// The longest time of that read (5 s).
    pub drain_wait: Duration,
}

impl RouteSettings {
    /// The defaults of the rulings 9 and 12: 1 MiB, 1 GiB, a wait of 5 s for a place, a call limit of `call` with a wall
    /// backstop of three times `call` (the default of `--call-wall-limit-ms`), and a call limit of 10 min for a
    /// `stream` route.
    #[must_use]
    pub fn standard(call: Duration) -> RouteSettings {
        RouteSettings {
            body_limit: 1024 * 1024,
            stream_limit: 1024 * 1024 * 1024,
            limits: RouteLimits {
                call,
                call_wall: ferrobase_js::call_backstop(call),
                stream_call: Duration::from_secs(600),
                wait: Duration::from_secs(5),
            },
            body_wait: Duration::from_secs(60),
            stream_idle: Duration::from_secs(30),
            stream_grace: DEFAULT_STREAM_GRACE,
            stream_min_rate: DEFAULT_STREAM_MIN_RATE,
            drain_bytes: 2 * 1024 * 1024,
            drain_wait: Duration::from_secs(5),
        }
    }
}

/// The end of a Rust function or a Rust rule at its wall limit ([`within_wall_limit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WallLimitPassed;

/// Runs `work` until the wall limit `limit` passes on `clock` (ruling 15 of g88: a Rust function and a Rust rule have no
/// CPU meter). The end is read on `clock` when this starts. `serve` gives the clock of the system, so the end is the
/// real time; a test gives a `TestClock` and moves it. At the limit `work` is dropped at its `.await`.
pub(crate) async fn within_wall_limit<T>(
    clock: Arc<dyn Clock>,
    limit: Duration,
    work: impl Future<Output = T>,
) -> Result<T, WallLimitPassed> {
    let limit_ms = i64::try_from(limit.as_millis()).unwrap_or(i64::MAX);
    let end = clock.sleep_until(clock.now_ms().saturating_add(limit_ms));
    tokio::select! {
        biased;
        value = work => Ok(value),
        () = end => Err(WallLimitPassed),
    }
}

/// What the route router needs. `pool` gives the pool of now (`dev` changes it at a rebuild).
pub struct RouteService {
    /// The pool of now; `None` when no backend runs.
    pub pool: Box<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>,
    /// Who the bearer is.
    pub caller: Arc<dyn RouteCaller>,
    /// The limits.
    pub settings: RouteSettings,
    /// The origin of `request.url`: the public URL of 1c (`dev` sets it to its own address).
    pub origin: String,
    /// Which peers may send a bearer over plain HTTP: the rule of `/api/auth`, for the routes too (default: loopback only).
    plain_http: PlainHttpPeers,
    /// The clock of the time limits of the body (the clock of the database, so that a test moves it).
    clock: Arc<dyn Clock>,
    /// The bytes of bodies that wait for a place, over all requests.
    buffered: AtomicU64,
    /// The routes of the Rust packages of now: a first segment that names one goes to its router.
    rust: RoutesSource,
    /// The count of the request ids that a route gives to the pool.
    next_request: AtomicU64,
    /// True for an `Origin` that may start a browser session (the rule of the auth guard; default: none).
    origins: Box<dyn Fn(&str) -> bool + Send + Sync>,
}

impl RouteService {
    /// A service. `clock` times the limits of the body of a request.
    #[must_use]
    pub fn new(
        pool: Box<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>,
        caller: Arc<dyn RouteCaller>,
        settings: RouteSettings,
        origin: String,
        clock: Arc<dyn Clock>,
    ) -> RouteService {
        RouteService {
            pool,
            caller,
            settings,
            origin,
            plain_http: PlainHttpPeers::loopback_only(),
            clock,
            buffered: AtomicU64::new(0),
            rust: Arc::new(RustRoutes::default),
            next_request: AtomicU64::new(1),
            origins: Box::new(|_| false),
        }
    }

    /// The service with the rule of the allowed origins of the server: a route request whose `Origin` it allows (and whose
    /// `Sec-Fetch-Site` is absent, `same-origin` or `none`) may start a browser session. The default allows none, so a
    /// browser start is `origin_refused`.
    #[must_use]
    pub fn with_origins(mut self, origins: Box<dyn Fn(&str) -> bool + Send + Sync>) -> RouteService {
        self.origins = origins;
        self
    }

    /// The service with the Rust packages of `rust` (the default has none): a request to `/api/<package>/` of one of them
    /// goes to its router, after the throttle and the rule of plain HTTP, and is answered 503 when the package is inactive.
    #[must_use]
    pub fn with_rust(mut self, rust: RoutesSource) -> RouteService {
        self.rust = rust;
        self
    }

    /// The service with the rule of plain HTTP of the server (`serve` or `dev`): a request that carries a bearer needs a peer that the rule allows.
    #[must_use]
    pub fn with_plain_http(mut self, plain_http: PlainHttpPeers) -> RouteService {
        self.plain_http = plain_http;
        self
    }

    /// The bytes of bodies that wait for a place now.
    #[must_use]
    pub fn buffered_bytes(&self) -> u64 {
        self.buffered.load(Ordering::SeqCst)
    }

    /// The id of a request of this service for the route `route`, as `route-1`.
    pub(crate) fn request_id(&self, route: &str) -> String {
        format!("{route}-{}", self.next_request.fetch_add(1, Ordering::Relaxed))
    }
}

/// The router of the one route `/api/{*rest}` for each method: it serves `/api/<package>`, `/api/<package>/` and
/// `/api/<package>/<path>` of each package of the generation (ruling 14), and gives the 404 JSON of
/// `ferrobase_auth::http::not_found_answer` for each other path. A route for each package is not possible: matchit
/// refuses `/api/{package}` beside `/api/{*rest}`, so this router has the one route, and the router of auth
/// (`api_without_rest`) has none.
pub fn router(service: Arc<RouteService>) -> Router {
    Router::new().route("/api/{*rest}", any(handle)).with_state(service).layer(axum::middleware::map_response(finish))
}

/// The headers of each answer of this router (ruling 14).
pub(crate) async fn finish(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !headers.contains_key(CACHE_CONTROL) {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// An error answer with no field, reason or wait.
pub(crate) fn refuse(status: u16, code: &str, message: &str) -> Response {
    error_answer(status, &json!({ "code": code, "message": message }), None)
}

/// `503 server_busy` with `Retry-After: 1`: a client sends the request again.
pub(crate) fn busy() -> Response {
    error_answer(503, &json!({ "code": "server_busy", "message": "the server is busy; send the request again", "retryAfter": 1 }), Some(1))
}

/// `503 read_only` with `Retry-After: 2` (plan 9-1, ruling 14): the app is read-only now, and the write did not run.
pub(crate) fn read_only() -> Response {
    let seconds = ferrobase_js::READ_ONLY_RETRY_AFTER_SECONDS;
    let error = json!({ "code": "read_only", "message": "the app is read-only now; send the request again later", "retryAfter": seconds });
    error_answer(503, &error, Some(seconds))
}

/// The code of an error answer, kept in the extensions of the answer (never sent): the log line of the v1 data API reads
/// it with no parse of the body.
#[derive(Debug, Clone)]
pub(crate) struct AnswerCode(pub String);

/// An error answer: `{"error": {...}}` with the JSON content type; `Retry-After` for a wait, `WWW-Authenticate` for a 401.
pub(crate) fn error_answer(status: u16, error: &Value, retry_after: Option<u64>) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = Response::new(Body::from(json!({ "error": error }).to_string()));
    if let Some(code) = error.get("code").and_then(Value::as_str) {
        response.extensions_mut().insert(AnswerCode(code.to_owned()));
    }
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(seconds) = retry_after {
        headers.insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    if status == StatusCode::UNAUTHORIZED {
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

/// The `Authorization` header: nothing, a bearer token, or the refusal to answer.
pub(crate) fn bearer(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    match parse_bearer(headers) {
        Ok(token) => Ok(token.map(|token| token.as_str().to_owned())),
        Err(refusal) => Err(Box::new(refuse(refusal.status(), refusal.code(), refusal.message()))),
    }
}

/// True for a method that reads: `GET` and `HEAD`. A request of such a method takes no body.
fn reads(method: &Method) -> bool {
    method == Method::GET || method == Method::HEAD
}

/// The answer of a refusal of the caller source; a wait gives `Retry-After` and `retryAfter` (ruling 13).
pub(crate) fn refused(refusal: &CallerRefusal) -> Response {
    let mut error = json!({ "code": refusal.code, "message": refusal.message });
    if let Some(seconds) = refusal.retry_after {
        error["retryAfter"] = json!(seconds);
    }
    error_answer(refusal.status, &error, refusal.retry_after)
}

/// [`refused`] for a request of the v1 data API with the id `request_id`: a 500 body also has `requestId`, the value of
/// its `X-Request-Id` (one id for each request).
pub(crate) fn refused_in(refusal: &CallerRefusal, request_id: &str) -> Response {
    let mut error = json!({ "code": refusal.code, "message": refusal.message });
    if let Some(seconds) = refusal.retry_after {
        error["retryAfter"] = json!(seconds);
    }
    if refusal.status == 500 {
        error["requestId"] = json!(request_id);
    }
    error_answer(refusal.status, &error, refusal.retry_after)
}

/// The caller of a bearer: the refusal of the caller, or of its scopes (an API token needs each scope of `needed`).
async fn caller_of(service: &RouteService, token: &str, needed: ScopeNeed) -> Result<RouteIdentity, Box<Response>> {
    caller_with(service.caller.as_ref(), token, needed).await
}

/// The caller of a bearer from the caller source `caller`, with the scope check of [`caller_of`]: the file, push and
/// help-value routes use it with no route service. Each entry point states its need: an answer that carries data needs
/// `read` (fix H). A session has each scope.
pub(crate) async fn caller_with(caller: &dyn RouteCaller, token: &str, needed: ScopeNeed) -> Result<RouteIdentity, Box<Response>> {
    caller_with_id(caller, token, needed, None).await
}

/// [`caller_with`] for an answer that a v1 file path makes too: with `request_id` (the id of the v1 request), a 500
/// refusal has it in its body ([`refused_in`]).
pub(crate) async fn caller_with_id(
    caller: &dyn RouteCaller,
    token: &str,
    needed: ScopeNeed,
    request_id: Option<&str>,
) -> Result<RouteIdentity, Box<Response>> {
    let identity = caller.caller(token).await.map_err(|refusal| {
        Box::new(match request_id {
            Some(id) => refused_in(&refusal, id),
            None => refused(&refusal),
        })
    })?;
    match RouteScopes::lacking(identity.scopes, needed) {
        None => Ok(identity),
        Some(scope) => Err(Box::new(refuse(403, "insufficient_scope", &format!("the token has no scope {scope}")))),
    }
}

/// [`caller_with`] for a route that binds a row to the credential of the caller: also the id of its session, or of its
/// API token, from the one check of the bearer.
pub(crate) async fn bound_caller(
    caller: &dyn RouteCaller,
    token: &str,
    needed: ScopeNeed,
) -> Result<(RouteIdentity, String), Box<Response>> {
    let identity = caller.identity(token).await.map_err(|refusal| Box::new(refused(&refusal)))?;
    let bound = match &identity.binding {
        Binding::Session { id, .. } | Binding::ApiToken(id) => id.clone(),
    };
    let identity = route_identity(identity, None);
    match RouteScopes::lacking(identity.scopes, needed) {
        None => Ok((identity, bound)),
        Some(scope) => Err(Box::new(refuse(403, "insufficient_scope", &format!("the token has no scope {scope}")))),
    }
}

/// The caller of a v1 data API request (ruling 30): the bearer of `headers` (the one parse of [`bearer`]), its full
/// identity from `caller`, and the scopes of `needed`. The entry point states its need; the HTTP method never sets it.
/// A session has each scope.
///
/// # Errors
///
/// The answer to send: no `Authorization` header is 401 `unauthenticated`; a header that does not parse is the refusal
/// of [`bearer`]; a bearer with no caller is the refusal of `caller`; a missing scope is 403 `insufficient_scope`, as
/// [`caller_with`] answers. A 500 refusal of `caller` has `request_id` in its body ([`refused_in`]).
pub(crate) async fn api_caller(
    caller: &dyn RouteCaller,
    headers: &HeaderMap,
    needed: ScopeNeed,
    request_id: &str,
) -> Result<Identity, Box<Response>> {
    let Some(token) = bearer(headers)?.map(Zeroizing::new) else {
        let missing = BearerRefusal::Missing;
        return Err(Box::new(refuse(missing.status(), missing.code(), missing.message())));
    };
    let identity = caller.identity(&token).await.map_err(|refusal| Box::new(refused_in(&refusal, request_id)))?;
    let scopes = identity.scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
    match RouteScopes::lacking(scopes, needed) {
        None => Ok(identity),
        Some(scope) => Err(Box::new(refuse(403, "insufficient_scope", &format!("the token has no scope {scope}")))),
    }
}

/// The answer is the last one on its connection: the client sends no more request on it.
pub(crate) fn closing(mut response: Response) -> Response {
    response.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
    response
}

/// Runs `future`, or gives `None` when `limit` passes first on `clock`.
pub(crate) async fn before<T>(clock: &dyn Clock, limit: Duration, future: impl Future<Output = T>) -> Option<T> {
    let at = clock.now_ms().saturating_add(i64::try_from(limit.as_millis()).unwrap_or(i64::MAX));
    let limit = clock.sleep_until(at);
    tokio::select! {
        biased;
        value = future => Some(value),
        () = limit => None,
    }
}

/// Reads and drops the rest of a body that the layer refused, at most `drain_bytes` and `drain_wait`, and then drops it.
/// A server that closes a connection with the request body unread makes the kernel reset it, and the client then often
/// loses the answer that the server sent (the lingering close of nginx).
async fn drain(frames: BodyStream<Body>, service: &RouteService) {
    let settings = &service.settings;
    // A route body is small (1 MiB): its drain has no idle limit of its own, only its bounds of bytes and of time.
    let limits = DrainLimits { bytes: settings.drain_bytes, wait: settings.drain_wait, idle: settings.drain_wait };
    drain_with(frames, service.clock.as_ref(), limits).await;
}

/// The bounds of a drain: it ends at the first of `bytes` read, `wait` in all, and `idle` with no frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DrainLimits {
    pub bytes: u64,
    pub wait: Duration,
    pub idle: Duration,
}

/// [`drain`] with its limits given: the file routes use it with no route service.
pub(crate) async fn drain_with(mut frames: BodyStream<Body>, clock: &dyn Clock, limits: DrainLimits) {
    let DrainLimits { bytes, wait, idle } = limits;
    let reading = async {
        let mut seen = 0_u64;
        while seen < bytes {
            match before(clock, idle, frames.next()).await {
                Some(Some(Ok(frame))) => seen = seen.saturating_add(frame.data_ref().map_or(0, |data| data.len() as u64)),
                _ => break,
            }
        }
    };
    let _ = before(clock, wait, reading).await;
}

/// Drains `body` on a task of its own, so that the answer goes out first.
fn drain_later(service: &Arc<RouteService>, frames: BodyStream<Body>) {
    let service = service.clone();
    ferrobase_log::spawn(async move { drain(frames, &service).await });
}

/// [`drain_later`] with the clock and the limits given: the file routes use it with no route service.
pub(crate) fn drain_later_with(frames: BodyStream<Body>, clock: Arc<dyn Clock>, limits: DrainLimits) {
    ferrobase_log::spawn(async move { drain_with(frames, clock.as_ref(), limits).await });
}

/// The bytes of one body that wait for a place: counted in the total of the service until the call has its answer.
struct Reservation<'a> {
    service: &'a RouteService,
    bytes: u64,
}

impl Reservation<'_> {
    /// Adds `more` bytes to the total; false (and nothing added) when the total would pass `cap`.
    fn grow(&mut self, more: u64, cap: u64) -> bool {
        let total = self.service.buffered.fetch_add(more, Ordering::SeqCst).saturating_add(more);
        if total > cap {
            self.service.buffered.fetch_sub(more, Ordering::SeqCst);
            return false;
        }
        self.bytes += more;
        true
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.service.buffered.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// The body of a request for the call, and the bytes of it that the call holds in the total.
struct Taken<'a> {
    body: Option<RouteBody>,
    bytes: Option<Reservation<'a>>,
    /// For a `stream` body: resolves when the body came too slowly ([`pump`]), and the call must end with 408.
    slow: Option<oneshot::Receiver<()>>,
}

/// How the whole body of a route that is not a `stream` route ended.
enum Gathered {
    Done(Vec<Bytes>),
    TooLarge,
    Cut,
    /// The bytes that wait for a place are over the cap of all requests.
    Busy,
}

/// Reads the frames of `frames` to the end, in chunks of at most `CHUNK_BYTES`.
async fn gather(frames: &mut BodyStream<Body>, limit: u64, cap: u64, bytes: &mut Reservation<'_>) -> Gathered {
    let mut chunks = Vec::new();
    let mut read = 0_u64;
    while let Some(frame) = frames.next().await {
        let mut data = match frame {
            Ok(frame) => match frame.into_data() {
                Ok(data) => data,
                // A trailer is no part of the body.
                Err(_) => continue,
            },
            Err(_) => return Gathered::Cut,
        };
        read += data.len() as u64;
        if read > limit {
            return Gathered::TooLarge;
        }
        if !bytes.grow(data.len() as u64, cap) {
            return Gathered::Busy;
        }
        while !data.is_empty() {
            chunks.push(data.split_to(data.len().min(CHUNK_BYTES)));
        }
    }
    Gathered::Done(chunks)
}

/// The body of the request for the call, or the refusal: `None` for `GET`, `HEAD` and a request with no body.
///
/// A route that is not a `stream` route has its whole body read here, before the call takes a place and under a time
/// limit: a slow client holds a connection and a buffer, not a place of the pool. The bytes that wait are capped over all
/// requests at `cap`. A `stream` route gets its body as it comes (`pump`).
async fn request_body<'a>(
    service: &'a Arc<RouteService>,
    method: &Method,
    headers: &HeaderMap,
    body: &mut Option<Body>,
    (stream, cap): (bool, u64),
) -> Result<Taken<'a>, Box<Response>> {
    let none = Taken { body: None, bytes: None, slow: None };
    if reads(method) || body.as_ref().is_none_or(axum::body::HttpBody::is_end_stream) {
        return Ok(none);
    }
    let Some(body) = body.take() else { return Ok(none) };
    let limit = if stream { service.settings.stream_limit } else { service.settings.body_limit };
    let mut frames = BodyStream::new(body);
    let declared = headers.get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit) {
        drain_later(service, frames);
        return Err(Box::new(closing(refuse(413, "too_large", "the body is larger than the limit of this route"))));
    }
    if stream {
        let (sender, chunks) = mpsc::channel(BODY_CHUNKS);
        let (too_slow, slow) = oneshot::channel();
        ferrobase_log::spawn(pump(frames, (sender, too_slow), limit, service.clone()));
        return Ok(Taken { body: Some(RouteBody { chunks, limit }), bytes: None, slow: Some(slow) });
    }
    let mut bytes = Reservation { service, bytes: 0 };
    let gathered = before(service.clock.as_ref(), service.settings.body_wait, gather(&mut frames, limit, cap, &mut bytes)).await;
    match gathered {
        None => Err(Box::new(closing(refuse(408, "request_timeout", "the body did not arrive in time")))),
        Some(Gathered::Done(chunks)) => {
            let (sender, receiver) = mpsc::channel(chunks.len().max(1));
            for chunk in chunks {
                // The channel has room for each chunk.
                let _ = sender.try_send(Ok(chunk));
            }
            Ok(Taken { body: Some(RouteBody { chunks: receiver, limit }), bytes: Some(bytes), slow: None })
        }
        Some(Gathered::TooLarge) => {
            drain_later(service, frames);
            Err(Box::new(closing(refuse(413, "too_large", "the body is larger than the limit of this route"))))
        }
        Some(Gathered::Busy) => {
            drain_later(service, frames);
            Err(Box::new(closing(busy())))
        }
        Some(Gathered::Cut) => Err(Box::new(closing(refuse(400, "invalid_request", "the body was cut")))),
    }
}

/// The marks of a window that are at most this part of it apart are one mark.
const RATE_MARKS: u64 = 32;

/// The lowest rate of a `stream` body in a window that slides. The window has the length of the grace. After the grace,
/// the bytes that came in the last window must be at least the rate times the window. A body that sends fast and then
/// only a trickle is cut at most one window after its fast bytes. Times are the ms of waiting for the client.
///
/// The marks are the bytes read by each step of the window: 1/32 of it, rounded up to whole ms (938 ms at the default
/// grace of 30 s). A byte counts at the end of its step. Thus a body has at most one step more than the rate gives. A
/// body that is not cut has its marks in one window and one step. A window has at most 32 steps (the step is rounded
/// up), so there are at most 32 + 2 marks at any grace.
#[derive(Debug)]
struct RateWindow {
    grace: u64,
    window: u64,
    step: u64,
    /// The bytes that the window must hold.
    need: u64,
    /// (the time at which the bytes count, the bytes read by then), the oldest first. The oldest mark is the last one
    /// whose bytes the window still needs.
    marks: VecDeque<(u64, u64)>,
}

impl RateWindow {
    /// `None` with no rate (a rate or a grace of 0, which no setting gives).
    fn new(grace: Duration, min_rate: u64) -> Option<Self> {
        let grace = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);
        if grace == 0 || min_rate == 0 {
            return None;
        }
        let need = u64::try_from(u128::from(min_rate) * u128::from(grace) / 1000).unwrap_or(u64::MAX);
        let step = grace.div_ceil(RATE_MARKS);
        Some(Self { grace, window: grace, step, need, marks: VecDeque::from([(0, 0)]) })
    }

    /// The body has `read` bytes after `waited` ms of waiting for the client.
    fn arrived(&mut self, waited: u64, read: u64) {
        let at = (waited / self.step).saturating_add(1).saturating_mul(self.step);
        match self.marks.back_mut() {
            Some(last) if last.0 == at => last.1 = read,
            _ => self.marks.push_back((at, read)),
        }
        // A mark whose bytes and the need are not more than `read` no longer counts: after it, the window has its need.
        while self.marks.len() > 1 && self.marks.front().is_some_and(|&(_, bytes)| bytes.saturating_add(self.need) <= read) {
            self.marks.pop_front();
        }
    }

    /// The time of waiting at which the body is too slow if no more bytes come.
    fn end(&self) -> u64 {
        let oldest = self.marks.front().map_or(0, |&(at, _)| at);
        self.grace.max(oldest.saturating_add(self.window))
    }
}

/// Reads the frames of `frames` into `sender` in chunks of at most `CHUNK_BYTES`. At `limit` bytes it sends
/// `BodyEnd::TooLarge`; a client that goes away gives `BodyEnd::Cut`, and so does a body that sends no frame for
/// `stream_idle`. A route that drops the receiver, and a body that is too large, end it with a drain of the rest.
///
/// A body whose rate, after the grace, is below `stream_min_rate` in the last window (`RateWindow`) resolves `too_slow`
/// (the call ends with 408 and frees its place), and then the route gets `BodyEnd::Cut`. The rate counts only the time
/// in which the pump waits for a frame of the client: a route that reads slowly does not make its client too slow.
async fn pump(
    mut frames: BodyStream<Body>,
    (sender, too_slow): (mpsc::Sender<Result<Bytes, BodyEnd>>, oneshot::Sender<()>),
    limit: u64,
    service: Arc<RouteService>,
) {
    let settings = &service.settings;
    let clock = service.clock.as_ref();
    let mut read = 0_u64;
    let mut rate = RateWindow::new(settings.stream_grace, settings.stream_min_rate);
    let mut waited = 0_u64;
    loop {
        let left = rate.as_ref().map(|rate| Duration::from_millis(rate.end().saturating_sub(waited)));
        let wait = left.map_or(settings.stream_idle, |left| left.min(settings.stream_idle));
        let start = clock.now_ms();
        let next = tokio::select! {
            biased;
            () = sender.closed() => return drain(frames, &service).await,
            next = before(clock, wait, frames.next()) => next,
        };
        waited = waited.saturating_add(u64::try_from(clock.now_ms().saturating_sub(start)).unwrap_or(0));
        let frame = match next {
            // The rate passed before the idle limit: the body is too slow.
            None if left.is_some_and(|left| left <= settings.stream_idle) => {
                let _ = too_slow.send(());
                let _ = sender.send(Err(BodyEnd::Cut)).await;
                return;
            }
            None => {
                let _ = sender.send(Err(BodyEnd::Cut)).await;
                return;
            }
            Some(None) => return,
            Some(Some(frame)) => frame,
        };
        let mut data = match frame {
            Ok(frame) => match frame.into_data() {
                Ok(data) => data,
                // A trailer is no part of the body.
                Err(_) => continue,
            },
            Err(_) => {
                let _ = sender.send(Err(BodyEnd::Cut)).await;
                return;
            }
        };
        if let Some(rate) = rate.as_mut() {
            rate.arrived(waited, read.saturating_add(data.len() as u64));
        }
        while !data.is_empty() {
            let room = usize::try_from(limit.saturating_sub(read)).unwrap_or(usize::MAX);
            if room == 0 {
                let _ = sender.send(Err(BodyEnd::TooLarge)).await;
                return drain(frames, &service).await;
            }
            let chunk = data.split_to(data.len().min(CHUNK_BYTES).min(room));
            read += chunk.len() as u64;
            if sender.send(Ok(chunk)).await.is_err() {
                return drain(frames, &service).await;
            }
        }
    }
}

/// The request headers for the JS, in order: no `authorization`, no `cookie`, and no header that can carry a client
/// address ([`ADDRESS_HEADERS`]: an untrusted peer can write each; a route reads `ctx.client`).
fn forwarded(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| *name != AUTHORIZATION && *name != COOKIE)
        .filter(|(name, _)| !ADDRESS_HEADERS.contains(&name.as_str()))
        .map(|(name, value)| (name.as_str().to_string(), latin1_text(value.as_bytes())))
        .collect()
}

/// The bytes of a header value as text, one character for each byte (U+0000 to U+00FF), as the Fetch standard reads
/// them. A UTF-8 decode is wrong here: a byte that is no part of UTF-8 becomes U+FFFD, which `Headers` refuses.
fn latin1_text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

/// The header value of `text`, one byte for each character: the reverse of [`latin1_text`]. `None` for a character
/// over U+00FF, or for a byte that hyper refuses.
fn latin1_value(text: &str) -> Option<HeaderValue> {
    let bytes: Option<Vec<u8>> = text.chars().map(|c| u8::try_from(c).ok()).collect();
    HeaderValue::from_bytes(&bytes?).ok()
}

/// The client address `ip` with its network for a limit, as a route reads it (`ctx.client`, or the extension of a Rust
/// package route).
pub(crate) fn client_of(ip: IpAddr) -> ClientAddress {
    ClientAddress { address: ip.to_canonical(), network: limit_key(ip) }
}

/// The client address of a request from `peer`: the one place that reads `X-Forwarded-For`, through the rule of `caller`.
pub(crate) fn request_client(caller: &dyn RouteCaller, headers: &HeaderMap, peer: IpAddr) -> IpAddr {
    caller.client_address(peer, forwarded_for(headers).as_deref())
}

/// The client address of a request, or its refusal before anything of it is read: the limit of 1c counts it (also one
/// that no route matches, ruling 28), and a bearer must not cross a plain HTTP link from a peer that the rule of the
/// server does not allow (as `/api/auth`). The routes of packages and the top-level paths of Rust packages take the same
/// two rules.
///
/// # Errors
///
/// The answer of the refusal (boxed: an answer is large).
pub(crate) fn admit_request(
    caller: &dyn RouteCaller,
    plain_http: &PlainHttpPeers,
    headers: &HeaderMap,
    extensions: &axum::http::Extensions,
    peer: IpAddr,
) -> Result<IpAddr, Box<Response>> {
    let client = request_client(caller, headers, peer);
    if let Err(refusal) = caller.admit(client) {
        return Err(Box::new(refused(&refusal)));
    }
    let tls = extensions.get::<TlsTransport>().is_some();
    if headers.contains_key(AUTHORIZATION) && !plain_http.allows(peer, tls, headers.contains_key(ORIGIN)) {
        return Err(Box::new(refuse(403, "insecure_transport", INSECURE_TRANSPORT)));
    }
    Ok(client)
}

/// `request` with the dot segments of its path below `/api/<package>` removed (Task 1b of dav-2), so that no route of a
/// package sees a dot segment. A path whose first segment is no package name is kept as it is (it is the 404 JSON).
///
/// # Errors
/// The request, when its path climbs above `/api/<package>` (`/api/crm/../x`): it is the 404 JSON of a package that is
/// not installed, and it does not reach the package.
fn without_dot_segments(request: Request) -> Result<Request, Box<Request>> {
    let Some((package, path)) = package_and_path(request.uri().path()) else { return Ok(request) };
    if path.is_empty() {
        return Ok(request);
    }
    let Some(normalized) = normalize_dot_segments(path) else { return Err(Box::new(request)) };
    let full = format!("{PREFIX}{package}{normalized}");
    with_path(request, &full)
}

async fn handle(State(service): State<Arc<RouteService>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let request = match without_dot_segments(request) {
        Ok(request) => request,
        Err(request) => return finish_unread_body(&service, Some(request.into_body()), not_found_json()),
    };
    let rust = (service.rust)();
    let package = package_and_path(request.uri().path()).map(|(package, _)| package.to_owned());
    if let Some(package) = package
        && let Some(route) = rust.package(&package)
    {
        let (mut parts, body) = request.into_parts();
        let admitted = admit_request(service.caller.as_ref(), &service.plain_http, &parts.headers, &parts.extensions, peer.ip());
        return match admitted {
            // The package reads its body itself; a refusal leaves it unread, as a refusal of a JavaScript route does.
            Err(refusal) => finish_unread_body(&service, Some(body), *refusal),
            Ok(client) => {
                // The package reads the client address of the server; it does not compute one of its own.
                parts.extensions.insert(client_of(client));
                RustRoutes::answer(route, &package, Request::from_parts(parts, body)).await
            }
        };
    }
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let response = serve(&service, &parts, peer.ip(), &mut body).await;
    finish_unread_body(&service, body, response)
}

/// A body that the answer did not read (a refusal before the body, a `GET` with a body) is read and dropped, and the
/// connection closes after the answer: no unread byte makes the kernel reset it.
fn finish_unread_body(service: &Arc<RouteService>, body: Option<Body>, response: Response) -> Response {
    match body {
        Some(body) if !axum::body::HttpBody::is_end_stream(&body) => {
            drain_later(service, BodyStream::new(body));
            closing(response)
        }
        _ => response,
    }
}

/// The client of a route request, as the auth routes read it: `ip`, the client address that [`admit_request`] gave
/// (through the trusted proxies of the caller of `service`), the user agent cut to [`USER_AGENT_CHARS`] characters with
/// no control character, whether the request comes from a browser (an `Origin`, a `Sec-Fetch-Site` or a
/// `Sec-Fetch-Mode`), whether its method may start a session, and whether its origin may start a browser session
/// ([`origin_allowed`]).
fn route_client(service: &RouteService, method: &Method, headers: &HeaderMap, ip: IpAddr) -> RouteClient {
    let user_agent = headers.get(axum::http::header::USER_AGENT).map_or_else(String::new, |value| {
        String::from_utf8_lossy(value.as_bytes()).chars().filter(|c| !c.is_control()).take(USER_AGENT_CHARS).collect()
    });
    // A browser sends the fetch metadata headers also when it sends no `Origin` (a same-origin GET): each marks one.
    let browser = [ORIGIN, HeaderName::from_static("sec-fetch-site"), HeaderName::from_static("sec-fetch-mode")]
        .iter()
        .any(|name| headers.contains_key(name));
    RouteClient {
        ip,
        user_agent,
        browser,
        start_method: [Method::POST, Method::PUT, Method::PATCH, Method::DELETE].contains(method),
        origin_allowed: origin_allowed(headers, service.origins.as_ref()),
    }
}

/// The check of the auth guard for a request with a method other than GET: one `Origin` that `origins` allows, and at
/// most one `Sec-Fetch-Site`, which is `same-origin` or `none`. A second value of either header fails, as in the guard.
fn origin_allowed(headers: &HeaderMap, origins: &(dyn Fn(&str) -> bool + Send + Sync)) -> bool {
    let site = HeaderName::from_static("sec-fetch-site");
    let mut origin_values = headers.get_all(ORIGIN).iter();
    let mut site_values = headers.get_all(&site).iter();
    let (Some(origin), None) = (origin_values.next(), origin_values.next()) else { return false };
    let site_allowed = match (site_values.next(), site_values.next()) {
        (None, _) => true,
        (Some(site), None) => matches!(site.as_bytes(), b"same-origin" | b"none"),
        (Some(_), Some(_)) => false,
    };
    site_allowed && origin.to_str().is_ok_and(origins)
}

/// The session slot of a route request on the HTTP side: when the answer goes out, it closes the slot and gives the
/// refresh cookie of a session that the answer carries, or ends the session that it does not carry. When the request is
/// dropped before its answer (the client went away), the drop closes the slot and ends the session.
struct SessionClose {
    slot: Arc<RouteSessionSlot>,
    sessions: Option<Arc<dyn AppSessions>>,
    closed: bool,
}

impl SessionClose {
    /// Closes the slot after the answer `answer`. A head of 200 to 499 carries the session: the `Set-Cookie` of a browser
    /// start, or none for another client. An error, a head of 500 or more, or a cookie that is no header value ends the
    /// session (reason `route_failed`) before the answer goes out.
    async fn close(mut self, answer: &RouteResponse) -> Option<HeaderValue> {
        self.closed = true;
        let started = self.slot.close()?;
        let carried = matches!(answer, RouteResponse::Head { status, .. } if (200..500).contains(status));
        if carried {
            match started.cookie.as_deref().map(|token| refresh_cookie(token, started.idle_days)) {
                None => return None,
                Some(Some(mut cookie)) => {
                    cookie.set_sensitive(true);
                    return Some(cookie);
                }
                Some(None) => tracing::error!("the refresh cookie of a route start is not a header value: the session ends"),
            }
        }
        match &self.sessions {
            Some(sessions) => sessions.end_started(started.id).await,
            None => tracing::error!("a route started a session with no sessions service to end it"),
        }
        None
    }
}

impl Drop for SessionClose {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let Some(started) = self.slot.close() else { return };
        match (&self.sessions, tokio::runtime::Handle::try_current()) {
            (Some(sessions), Ok(handle)) => {
                ferrobase_log::spawn_on(&handle, sessions.end_started(started.id));
            }
            (None, _) => {
                tracing::warn!("a dropped route request started a session, and no sessions service ends it: it ends at its limits");
            }
            (Some(_), Err(_)) => tracing::warn!("a dropped route request started a session, and no runtime ends it: it ends at its limits"),
        }
    }
}

async fn serve(service: &Arc<RouteService>, parts: &axum::http::request::Parts, peer: IpAddr, body: &mut Option<Body>) -> Response {
    // A first segment that is no package name is the 404 JSON of `/api/{*rest}`, which the limit of 1c did not count
    // before this layer either.
    let Some((package, path)) = package_and_path(parts.uri.path()) else { return not_found_json() };
    let client = match admit_request(service.caller.as_ref(), &service.plain_http, &parts.headers, &parts.extensions, peer) {
        Ok(client) => client,
        Err(refusal) => return *refusal,
    };
    // `dev` has no backend between a failed load and the next good one: the client sends the request again.
    let Some(pool) = (service.pool)() else { return busy() };
    // A name that is no package of this generation is no package here: the 404 JSON of `/api/{*rest}`.
    if !pool.access().is_installed(package) {
        return not_found_json();
    }
    let matched = match pool.find_route(package, parts.method.as_str(), path) {
        RouteLookup::Found(matched) => matched,
        RouteLookup::NotFound => return refuse(404, "not_found", "no such route"),
        RouteLookup::BadPath => return refuse(400, "invalid_request", "the path is not valid"),
        RouteLookup::MethodNotAllowed { allow } => {
            let mut response = refuse(405, "method_not_allowed", "this path has no route for this method");
            if let Ok(value) = HeaderValue::from_str(&allow.join(", ")) {
                response.headers_mut().insert(ALLOW, value);
            }
            return response;
        }
    };
    // A route answers data, so it needs `read`. A route of another method also needs `write`: it can write through
    // `ctx.admin.db`, which no inner check covers (fix H ruling R4).
    let needed = if reads(&parts.method) { ScopeNeed::Read } else { ScopeNeed::ReadWrite };
    let caller = match bearer(&parts.headers) {
        Err(refusal) => return *refusal,
        Ok(None) if !matched.entry.public => return refuse(401, "invalid_token", "sign in to use this route"),
        Ok(None) => None,
        Ok(Some(token)) => match caller_of(service, &token, needed).await {
            Ok(identity) => Some(identity),
            Err(refusal) => return *refusal,
        },
    };
    let cap = (pool.route_calls() as u64).saturating_mul(service.settings.body_limit);
    let taken = match request_body(service, &parts.method, &parts.headers, body, (matched.entry.stream, cap)).await {
        Ok(taken) => taken,
        Err(refusal) => return *refusal,
    };
    let path_and_query = parts.uri.path_and_query().map_or(parts.uri.path(), |path| path.as_str());
    let slot = RouteSessionSlot::new(route_client(service, &parts.method, &parts.headers, client));
    let session = SessionClose { slot: slot.clone(), sessions: pool.sessions(), closed: false };
    let route = RouteRequest {
        matched,
        method: parts.method.as_str().to_string(),
        url: format!("{}{path_and_query}", service.origin),
        headers: forwarded(&parts.headers),
        caller,
        client: Some(client_of(client)),
        body: taken.body,
        request_id: service.request_id("route"),
        session_slot: Some(slot),
    };
    // The bytes of the body count against the cap until the call has its place.
    let holding = pool.route_holding(route, service.settings.limits, taken.bytes);
    // A `stream` body that comes too slowly ends the call before its head: the drop of `holding` cuts the call and frees
    // its place. The signal comes before the route sees the cut body, so the answer is always the 408.
    let (answer, too_slow) = match taken.slow {
        Some(slow) => tokio::select! {
            biased;
            Ok(()) = slow => (too_slow_answer(), true),
            answer = holding => (answer, false),
        },
        None => (holding.await, false),
    };
    let cookie = session.close(&answer).await;
    let mut response = answer_of(answer, parts.method == Method::HEAD);
    if too_slow {
        response = closing(response);
    }
    // Only Rust writes the refresh cookie: `header_of` drops a route's own cookie of that name, and this one is the
    // cookie of the start of this call.
    if let Some(cookie) = cookie {
        response.headers_mut().append(SET_COOKIE, cookie);
    }
    response
}

/// The answer of a call whose `stream` body came below the lowest rate after the grace (`RouteSettings::stream_min_rate`).
fn too_slow_answer() -> RouteResponse {
    RouteResponse::Error {
        status: 408,
        code: "request_timeout".to_string(),
        message: "the body came too slowly".to_string(),
        field: None,
        reason: None,
        retry_after: None,
        seq: None,
    }
}

/// The HTTP answer of a route answer.
fn answer_of(answer: RouteResponse, head_only: bool) -> Response {
    match answer {
        RouteResponse::Error { status, code, message, field, reason, retry_after, seq } => {
            let mut error = json!({ "code": code, "message": message });
            for (name, value) in [("field", field), ("reason", reason)] {
                if let Some(value) = value {
                    error[name] = Value::String(value);
                }
            }
            if let Some(seconds) = retry_after {
                error["retryAfter"] = json!(seconds);
            }
            // A call that wrote before it failed says so: its writes stayed (owner decision D5).
            if let Some(seq) = seq {
                error["seq"] = json!(seq);
            }
            // The header too (owner ruling Q2): a client reads the seq of each route answer in one place.
            let mut response = error_answer(status, &error, retry_after);
            name_seq(response.headers_mut(), seq);
            response
        }
        RouteResponse::Head { status, headers, body, seq } => {
            let mut response = head_answer(status, headers, body, head_only);
            name_seq(response.headers_mut(), seq);
            expose_seq(response.headers_mut());
            response
        }
    }
}

/// The header of a route answer with the seq of the last commit of its call before the head.
const SEQ_HEADER: HeaderName = HeaderName::from_static("ferrobase-seq");

/// Sets `Ferrobase-Seq` to `seq`. Only the server names the commit: a route's own header of this name is dropped
/// (owner ruling (4) of Task 5).
fn name_seq(map: &mut HeaderMap, seq: Option<u64>) {
    map.remove(SEQ_HEADER);
    if let Some(seq) = seq {
        map.insert(SEQ_HEADER, HeaderValue::from(seq));
    }
}

/// A cross-origin answer (the route set `Access-Control-Allow-Origin`) lists `Ferrobase-Seq` in
/// `Access-Control-Expose-Headers`, or a browser hides it from the page (owner decision D12). The route's own list is
/// kept: the name is added to it, never in its place.
fn expose_seq(map: &mut HeaderMap) {
    if !map.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN) {
        return;
    }
    let own: Vec<&[u8]> = map.get_all(ACCESS_CONTROL_EXPOSE_HEADERS).iter().map(HeaderValue::as_bytes).collect();
    let named =
        own.iter().flat_map(|value| value.split(|byte| *byte == b',')).any(|name| name.trim_ascii().eq_ignore_ascii_case(b"ferrobase-seq"));
    if named {
        return;
    }
    let mut list = own.join(&b", "[..]);
    if !list.is_empty() {
        list.extend_from_slice(b", ");
    }
    list.extend_from_slice(b"Ferrobase-Seq");
    // Each byte comes from a value that was valid, plus ASCII, so the list is valid; a failure keeps the route's list.
    if let Ok(value) = HeaderValue::from_bytes(&list) {
        map.insert(ACCESS_CONTROL_EXPOSE_HEADERS, value);
    }
}

/// The name and value of a header of the route, or `None` for a header that hyper refuses or that the route must not set.
/// The value goes out one byte for each character, as the route read the request headers ([`latin1_text`]).
fn header_of(name: &str, value: &str) -> Option<(HeaderName, HeaderValue)> {
    let parsed = HeaderName::from_bytes(name.as_bytes()).ok().zip(latin1_value(value));
    let Some((header, text)) = parsed else {
        tracing::warn!(header = name, "a route set a header that hyper refuses: it is dropped");
        return None;
    };
    if header == SET_COOKIE && reserved_cookie(value) {
        tracing::warn!(header = name, "a route set a cookie of the prefix of the auth cookies: it is dropped");
        return None;
    }
    Some((header, text))
}

/// True when the cookie of a `Set-Cookie` value has a name that starts with the prefix of the refresh cookie of 1c.
/// A cookie with no name (`=__Host-ferrobase-x=1`) counts too: an older browser sends it as the cookie `__Host-ferrobase-x=1`.
fn reserved_cookie(value: &str) -> bool {
    let pair = value.split(';').next().unwrap_or_default();
    let (name, rest) = pair.split_once('=').unwrap_or((pair, ""));
    let name = name.trim().to_ascii_lowercase();
    let named = if name.is_empty() { rest.trim().to_ascii_lowercase() } else { name };
    named.starts_with(RESERVED_COOKIE)
}

fn head_answer(status: u16, headers: Vec<(String, String)>, body: RouteResponseBody, head_only: bool) -> Response {
    // The length of the body that a GET would send. A handler that gives a HEAD no body, or a stream, does not tell it.
    let length = match &body {
        RouteResponseBody::Bytes(bytes) => Some(bytes.len()),
        RouteResponseBody::Empty | RouteResponseBody::Stream(_) => None,
    };
    let body = match body {
        RouteResponseBody::Bytes(bytes) if !head_only => Body::from(bytes),
        RouteResponseBody::Stream(chunks) if !head_only => streamed(chunks),
        // With no known length the HEAD answer must not say 0.
        RouteResponseBody::Empty | RouteResponseBody::Stream(_) if head_only => crate::outer_route::unknown_length(),
        _ => Body::empty(),
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let map = response.headers_mut();
    for (name, value) in &headers {
        if let Some((name, value)) = header_of(name, value) {
            map.append(name, value);
        }
    }
    // A HEAD answer has the length of the body that a GET would send, when the route knows it.
    if head_only && let Some(length) = length {
        map.insert(CONTENT_LENGTH, HeaderValue::from(length));
    }
    response
}

/// The body of an answer from the chunks that the route writes: each chunk goes out when it comes, and an `Err` chunk cuts
/// the answer (the client sees a body that was cut, never a clean end; fact F53).
///
/// The cut comes one poll after the route gave it. hyper buffers the head and each chunk, and writes the buffer only
/// when the body gives `Pending`; an `Err` closes the connection with the buffer unwritten. So a chunk and a cut that
/// hyper reads in one pass would lose the chunk (and the head, when no chunk went out before). The `Pending` before the
/// cut lets hyper write what it holds. A client that reads slower than the route writes can still lose what the socket
/// did not take before the cut.
pub(crate) fn streamed(mut chunks: mpsc::Receiver<Result<Bytes, io::Error>>) -> Body {
    let mut cut: Option<io::Error> = None;
    let frames = futures_util::stream::poll_fn(move |context| {
        if let Some(error) = cut.take() {
            return std::task::Poll::Ready(Some(Err(error)));
        }
        match chunks.poll_recv(context) {
            std::task::Poll::Ready(Some(Err(error))) => {
                cut = Some(error);
                context.waker().wake_by_ref();
                std::task::Poll::Pending
            }
            other => other.map(|chunk| chunk.map(|chunk| chunk.map(Frame::data))),
        }
    });
    Body::new(StreamBody::new(frames))
}

#[cfg(test)]
mod tests {
    //! The time limits of the body, on the paused clock of tokio: the in-memory bodies make no real IO, so the clock moves
    //! only when every task waits for it, and no test waits for real time. The sockets are in `tests/routes_http.rs`,
    //! except for the cut of a streamed answer, whose chunk and cut must be in the channel before the server reads.
    use ferrobase_auth::settings::AuthSettings;
    use ferrobase_sync::auth::{SessionKind, session_user};
    use ferrobase_sync::test_support::TestClock;
    use tokio::time::Instant;

    use super::*;

    /// A token key whose MAC is SHA-256 over the parts, each with its length: a test needs no master key.
    struct FixedKey;

    impl ferrobase_js::TokenKey for FixedKey {
        fn token_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
            use sha2::Digest as _;
            let mut hash = sha2::Sha256::new();
            for part in parts {
                hash.update(u64::try_from(part.len()).unwrap().to_be_bytes());
                hash.update(part);
            }
            Ok(hash.finalize().into())
        }

        fn code_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
            self.token_mac(parts)
        }
    }

    /// A token of the form of `tokens.sign` (`fb1.<payload>.<mac>`) with the payload `payload`, signed for `package`.
    fn signed(package: &str, payload: &Value) -> String {
        use ferrobase_js::TokenKey as _;
        let payload = data_encoding::BASE64URL_NOPAD.encode(payload.to_string().as_bytes());
        let mac = FixedKey.token_mac(&[b"ferrobase-route-token", package.as_bytes(), payload.as_bytes()]).unwrap();
        format!("fb1.{payload}.{}", data_encoding::BASE64URL_NOPAD.encode(&mac))
    }

    /// The payload of a share token of `notes` with the data `data`, purpose `purpose`, that ends at `end`.
    fn share_payload(purpose: &str, subject: &str, data: &Value, end: i64) -> Value {
        json!({"p": purpose, "s": subject, "d": data, "e": end})
    }

    /// Plan 2d-3 ruling 17: the share verifier of the binary takes a `yjs.share` token of the package whose subject is the
    /// package, and parses its data. Each failure but the expiry is `invalid_token`: a MAC of another package, a changed
    /// payload, another purpose, a role that is not `read` or `edit`, a share collection of another package. The pass
    /// twin: the token as signed.
    #[test]
    fn the_share_verifier_takes_only_a_share_token_of_its_package() {
        use ferrobase_sync::rooms::share::ShareVerifier as _;
        let clock = Arc::new(TestClock::at(1_000_000));
        let verifier = ShareTokens::with_key(Arc::new(FixedKey), clock.clone());
        let data = json!({"c": "notes/docs", "i": "r1", "f": "body", "r": "edit", "s": ["notes/links", "l1"]});
        let good = signed("notes", &share_payload(SHARE_PURPOSE, "notes", &data, 2_000_000));
        let claims = verifier.verify(&good).unwrap();
        assert_eq!(claims.document.collection.to_string(), "notes/docs");
        assert_eq!((claims.document.record.as_str(), claims.document.field.as_str(), claims.edit), ("r1", "body", true));
        assert_eq!((claims.share.0.to_string(), claims.share.1.as_str()), ("notes/links".to_string(), "l1"));
        assert_eq!((claims.package.as_str(), claims.expires_at), ("notes", 2_000_000));
        let with = |field: &str, value: Value| {
            let mut changed = data.clone();
            changed[field] = value;
            changed
        };
        let read = json!({"c": "notes/docs", "i": "r1", "f": "body", "r": "read", "s": ["notes/links", "l1"]});
        let refused = [
            ("another package's MAC", signed("other", &share_payload(SHARE_PURPOSE, "notes", &data, 2_000_000))),
            ("a subject of another package", signed("notes", &share_payload(SHARE_PURPOSE, "other", &data, 2_000_000))),
            ("another purpose", signed("notes", &share_payload("other.purpose", "notes", &data, 2_000_000))),
            ("a role of no kind", signed("notes", &share_payload(SHARE_PURPOSE, "notes", &with("r", json!("admin")), 2_000_000))),
            (
                "a share of another package",
                signed("notes", &share_payload(SHARE_PURPOSE, "notes", &with("s", json!(["crm/links", "l1"])), 2_000_000)),
            ),
            ("no share", signed("notes", &share_payload(SHARE_PURPOSE, "notes", &with("s", json!(null)), 2_000_000))),
            ("a changed payload", {
                let other = signed("notes", &share_payload(SHARE_PURPOSE, "notes", &read, 2_000_000));
                let (head, rest) = good.split_at(4);
                let mac = rest.split('.').nth(1).unwrap();
                let payload = other.split('.').nth(1).unwrap();
                format!("{head}{payload}.{mac}")
            }),
            ("no token", "fb1.x.y".to_string()),
        ];
        for (what, token) in refused {
            assert_eq!(verifier.verify(&token), Err(AuthRefusal::InvalidToken), "{what}");
        }
        assert!(
            verifier.verify(&signed("notes", &share_payload(SHARE_PURPOSE, "notes", &read, 2_000_000))).is_ok_and(|claims| !claims.edit)
        );
        clock.set(2_000_000);
        assert_eq!(verifier.verify(&good), Err(AuthRefusal::TokenExpired), "at the end");
    }

    /// Plan 2d-3 ruling 53 (owner decision): a package may mint a share for a document of another package. The verifier
    /// takes it and logs one line with the minting package and the document's package, and no token value. The twin: a
    /// share of a document of its own package logs no such line.
    #[test]
    fn a_share_of_a_document_of_another_package_is_taken_and_logged() {
        use ferrobase_sync::rooms::share::ShareVerifier as _;
        let verifier = ShareTokens::with_key(Arc::new(FixedKey), Arc::new(TestClock::at(1_000_000)));
        let foreign = json!({"c": "crm/docs", "i": "r1", "f": "body", "r": "read", "s": ["notes/links", "l1"]});
        let own = json!({"c": "notes/docs", "i": "r1", "f": "body", "r": "read", "s": ["notes/links", "l1"]});
        let foreign_token = signed("notes", &share_payload(SHARE_PURPOSE, "notes", &foreign, 2_000_000));
        let own_token = signed("notes", &share_payload(SHARE_PURPOSE, "notes", &own, 2_000_000));
        // Review N1: a call from a span that names a user puts no user in the line.
        let (logs, (foreign_claims, own_claims)) = ferrobase_testlog::capture(|| {
            let _user = tracing::info_span!("connection", user.id = "u1-of-a-span").entered();
            (verifier.verify(&foreign_token), verifier.verify(&own_token))
        });
        assert_eq!(foreign_claims.map(|claims| claims.document.collection.to_string()), Ok("crm/docs".to_string()));
        assert!(own_claims.is_ok());
        let lines = logs.events_named("a share token for a document of another package");
        assert_eq!(lines.len(), 1, "one line, for the foreign document only: {lines:?}");
        assert_eq!((lines[0].field("minter"), lines[0].field("document_package")), (Some("notes"), Some("crm")), "{lines:?}");
        let text = format!("{:?}", lines[0]);
        assert!(lines[0].spans.is_empty(), "the line has no parent span: {text}");
        for secret in [foreign_token.as_str(), "r1", "l1", "u1-of-a-span"] {
            assert!(!text.contains(secret), "the line holds no token and no row: {text}");
        }
    }

    /// The recheck of a caller (of a route and of a socket call): a fault of the read (`storage`, and `server_busy` of a
    /// stop round) is a fault, so the write is refused with `server_busy` and no session ends. Each other refusal is a
    /// caller that is gone.
    #[test]
    fn a_read_fault_of_the_recheck_is_no_caller_that_is_gone() {
        let cases = [
            (AuthRefusal::Busy, CallerGone::Fault),
            (AuthRefusal::Storage("the read failed".to_string()), CallerGone::Fault),
            (AuthRefusal::InvalidToken, CallerGone::Ended),
            (AuthRefusal::TokenExpired, CallerGone::Ended),
            (AuthRefusal::SessionEnded, CallerGone::Ended),
            (AuthRefusal::UserDisabled, CallerGone::Ended),
        ];
        assert!(!cases.is_empty());
        for (refusal, gone) in cases {
            assert_eq!(gone_of(refusal.clone()), gone, "{refusal:?}");
        }
    }

    /// An authenticator of the tests of [`api_caller`]: the token names the scopes of its caller (`session` is a session);
    /// `server` is a caller with the session kind of server code (a fault of an authenticator); `revoked` and each other
    /// token are `invalid_token`.
    struct ScopeTable;

    impl Authenticator for ScopeTable {
        fn authenticate(&self, token: &str) -> Result<Identity, AuthRefusal> {
            if token == "server" {
                let user = ferrobase_data::User::server(ferrobase_data::test_id("ann").into(), "member".to_owned());
                let binding = Binding::Session { id: "s-server".to_owned(), generation: 0 };
                return Ok(Identity {
                    user,
                    kind: SessionKind::User,
                    mfa: false,
                    scopes: None,
                    binding,
                    expires_at: None,
                    mark: None,
                    user_tag: None,
                });
            }
            let scopes = |read, write, admin| Some(ferrobase_sync::auth::Scopes { read, write, admin });
            let scopes = match token {
                "session" => None,
                "read" => scopes(true, false, false),
                "write" => scopes(false, true, false),
                "read-write" => scopes(true, true, false),
                "admin" => scopes(false, false, true),
                _ => return Err(AuthRefusal::InvalidToken),
            };
            let (kind, binding) = match scopes {
                None => (SessionKind::User, Binding::Session { id: format!("s-{token}"), generation: 0 }),
                Some(_) => (SessionKind::ApiToken, Binding::ApiToken(format!("t-{token}"))),
            };
            let user = session_user(ferrobase_data::test_id("ann").into(), "member".to_owned(), kind, false, None, None);
            Ok(Identity { user, kind, mfa: false, scopes, binding, expires_at: None, mark: None, user_tag: None })
        }

        fn recheck(&self, _binding: &Binding) -> Result<Identity, AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }

        fn access_token(&self, _binding: &Binding) -> Result<(String, i64), AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }
    }

    /// The production caller source of the tests of [`api_caller`] and [`caller_with`], with the [`ScopeTable`]
    /// authenticator: the tests reach `AuthRouteCaller::identity` and `AuthRouteCaller::caller` themselves.
    fn table_callers() -> AuthRouteCaller {
        let layers = ferrobase_config::Layers {
            flags: vec![("http.publicUrl".into(), "https://app.example.test".into())],
            flag_names: AuthSettings::flag_names(),
            ..Default::default()
        };
        let settings = AuthSettings::load(&layers, &AuthSettings::test_registry()).unwrap();
        let throttle = Throttle::new(&settings, Arc::new(TestClock::at(1_700_000_000_000)));
        AuthRouteCaller { authenticator: Arc::new(ScopeTable), throttle: Arc::new(throttle), trusted_proxies: Vec::new() }
    }

    fn with_bearers(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    /// The binding of the caller of [`api_caller`], or the status and the error code of its refusal.
    type ApiAnswer = Result<Binding, (u16, String)>;

    /// The answer of [`api_caller`] for `headers` and `needed`.
    async fn api_answer(headers: &HeaderMap, needed: ScopeNeed) -> ApiAnswer {
        match api_caller(&table_callers(), headers, needed, "api-1").await {
            Ok(identity) => Ok(identity.binding),
            Err(response) => Err(status_and_code(*response).await),
        }
    }

    /// The status and the error code of a refusal.
    async fn status_and_code(response: Response) -> (u16, String) {
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        (status, body["error"]["code"].as_str().unwrap_or_default().to_owned())
    }

    /// G1: the scope of each need for each caller kind (ruling 30: the need comes from the entry point, never from the
    /// method). A session has each scope; an admin-only token has no data scope.
    #[tokio::test]
    async fn api_caller_scope_table() {
        let passes = [
            (ScopeNeed::Read, ["session", "read", "read-write"].as_slice()),
            (ScopeNeed::Write, ["session", "write", "read-write"].as_slice()),
            (ScopeNeed::ReadWrite, ["session", "read-write"].as_slice()),
        ];
        let tokens = ["session", "read", "write", "read-write", "admin"];
        for (needed, passing) in passes {
            for token in tokens {
                let answer = api_answer(&with_bearers(&[&format!("Bearer {token}")]), needed).await;
                if passing.contains(&token) {
                    let binding = if token == "session" {
                        Binding::Session { id: format!("s-{token}"), generation: 0 }
                    } else {
                        Binding::ApiToken(format!("t-{token}"))
                    };
                    assert_eq!(answer, Ok(binding), "{needed:?} with {token}");
                } else {
                    assert_eq!(answer, Err((403, "insufficient_scope".to_owned())), "{needed:?} with {token}");
                }
            }
        }
    }

    /// G2: the refusals before the scope check, each with a twin that passes.
    #[tokio::test]
    async fn api_caller_refusals() {
        let cases: [(&[&str], ApiAnswer); 6] = [
            (&[], Err((401, "unauthenticated".to_owned()))),
            (&["Bearer session"], Ok(Binding::Session { id: "s-session".to_owned(), generation: 0 })),
            (&["Bearer session", "Bearer session"], Err((400, "invalid_request".to_owned()))),
            (&["Basic session"], Err((401, "invalid_token".to_owned()))),
            (&["Bearer revoked"], Err((401, "invalid_token".to_owned()))),
            (&["Bearer read"], Ok(Binding::ApiToken("t-read".to_owned()))),
        ];
        for (values, expected) in cases {
            assert_eq!(api_answer(&with_bearers(values), ScopeNeed::Read).await, expected, "{values:?}");
        }
    }

    /// A caller with the session kind of server code is refused as `ferrobase_packages::package_auth` refuses it (500
    /// `server_error`), by `api_caller` and by `caller_with`: no token acts as server code. The twin: a session passes.
    #[tokio::test]
    async fn a_server_code_caller_is_refused() {
        let storage = BearerRefusal::Storage;
        let expected = (storage.status(), storage.code().to_owned());
        assert_eq!(api_answer(&with_bearers(&["Bearer server"]), ScopeNeed::Read).await, Err(expected.clone()));
        let refusal = caller_with(&table_callers(), "server", ScopeNeed::Read).await.map(|caller| caller.user).unwrap_err();
        assert_eq!(status_and_code(*refusal).await, expected);

        let session = Binding::Session { id: "s-session".to_owned(), generation: 0 };
        assert_eq!(api_answer(&with_bearers(&["Bearer session"]), ScopeNeed::Read).await, Ok(session));
        assert!(caller_with(&table_callers(), "session", ScopeNeed::Read).await.is_ok());
    }

    /// N2 of the final review: on a v1 path, the 500 of the caller check (a caller with the session kind of server code)
    /// has in its body the id of its `X-Request-Id`. Twin: the 401 of a token that is not valid has no `requestId`.
    #[tokio::test]
    async fn a_v1_caller_fault_has_the_id_of_its_header() {
        use tower::ServiceExt as _;
        let backend: crate::data_http::BackendSource = Arc::new(|| None);
        let clock = Arc::new(ferrobase_data::TestClock::at(0));
        let api = crate::data_http::DataApi::new(backend, Arc::new(table_callers()), PlainHttpPeers::loopback_only(), clock);
        let router = crate::data_http::router(Arc::new(api));
        let answer = |token: &'static str| {
            let router = router.clone();
            async move {
                let mut request = Request::builder()
                    .method("POST")
                    .uri("/api/ferrobase/v1/records/query")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"collection": "users"}"#))
                    .unwrap();
                request.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 40_000))));
                let response = router.oneshot(request).await.unwrap();
                let header = response.headers().get("x-request-id").and_then(|value| value.to_str().ok()).map(str::to_owned);
                let status = response.status().as_u16();
                let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
                (status, header, serde_json::from_slice::<Value>(&body).unwrap()["error"].clone())
            }
        };
        let (status, header, error) = answer("server").await;
        assert_eq!((status, error["code"].as_str()), (500, Some("server_error")), "{error}");
        assert!(header.is_some(), "the 500 has X-Request-Id");
        assert_eq!(error["requestId"].as_str(), header.as_deref(), "the body and the header have one id: {error}");

        let (status, header, error) = answer("revoked").await;
        assert_eq!((status, error["code"].as_str()), (401, Some("invalid_token")), "{error}");
        assert!(header.is_some(), "the 401 has X-Request-Id");
        assert_eq!(error.get("requestId"), None, "a 401 has no requestId: {error}");
    }

    /// M4 (item b) of the final review: the recheck of a token before a write refuses a caller with the session kind of
    /// server code, as [`authenticated`] does (a fault: the write is refused and no session ends). The twin: the
    /// recheck of a session passes.
    #[test]
    fn the_recheck_refuses_a_server_code_caller() {
        let check = |token: &str| recheck_of(Arc::new(ScopeTable), Zeroizing::new(token.to_owned())).0.check();
        assert_eq!(check("server").err(), Some(CallerGone::Fault));
        assert!(check("session").is_ok(), "a session passes the recheck");
    }

    /// The code lines of this file (before this test module) that name the `Authorization` header, in any case. Each
    /// is a line that does not read the value of the header; the one read is `parse_bearer` in [`bearer`]. A new line
    /// fails the test, so a person must look at it. Comment lines are not code.
    const HEADER_LINES: [&str; 3] = [
        "ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ALLOW, AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_LENGTH,",
        ".filter(|(name, _)| *name != AUTHORIZATION && *name != COOKIE)",
        "if headers.contains_key(AUTHORIZATION) && !plain_http.allows(peer, tls, headers.contains_key(ORIGIN)) {",
    ];

    /// The server parses the `Authorization` header in one place ([`bearer`] through `parse_bearer`): no other code of
    /// this file names the header, except the lines of [`HEADER_LINES`].
    #[test]
    fn the_bearer_is_parsed_in_one_place() {
        let source = include_str!("routes_http.rs");
        let (code, _tests) = source.split_once("#[cfg(test)]\nmod tests {").unwrap();
        let named: Vec<&str> = code
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//") && line.to_ascii_lowercase().contains("authorization"))
            .collect();
        assert_eq!(named, HEADER_LINES.to_vec());

        let parses: Vec<&str> = code.lines().map(str::trim).filter(|line| line.contains("parse_bearer(")).collect();
        assert_eq!(parses, ["match parse_bearer(headers) {"]);
        let (_, after) = code.split_once("pub(crate) fn bearer(headers: &HeaderMap)").unwrap();
        assert!(after.split_once("\n}\n").unwrap().0.contains("match parse_bearer(headers) {"), "the parse is not in `bearer`");
    }

    /// G19, R4 (ruling 11): the headers of a JavaScript route have no bearer, no cookie, and no header that can carry a
    /// client address.
    #[test]
    fn forwarded_drops_the_bearer_the_cookie_and_the_forwarded_chain() {
        let mut headers = HeaderMap::new();
        let names =
            ["authorization", "cookie", "x-forwarded-for", "forwarded", "x-real-ip", "true-client-ip", "cf-connecting-ip", "x-test"];
        for name in names {
            headers.insert(HeaderName::from_static(name), HeaderValue::from_static("203.0.113.9"));
        }
        let names: std::collections::BTreeSet<String> = forwarded(&headers).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, std::collections::BTreeSet::from(["x-test".to_string()]));
    }

    /// TinyCld G87: a route header goes out one byte for each character; a character over U+00FF, or NUL, CR or LF,
    /// drops the header (with a warning), as hyper would refuse it.
    #[test]
    fn a_route_header_is_one_byte_for_each_character_and_refuses_a_wide_or_a_control_character() {
        assert_eq!(header_of("x-a", "caf\u{e9}").map(|(_, value)| value.as_bytes().to_vec()), Some(b"caf\xE9".to_vec()));
        for bad in ["\u{4e2d}", "a\u{0}b", "a\rb", "a\nb"] {
            assert!(header_of("x-a", bad).is_none(), "{bad:?}");
        }
    }

    /// The default rule reads no header and gives the canonical peer.
    #[test]
    fn the_default_client_address_is_the_canonical_peer_and_reads_no_header() {
        let mapped: IpAddr = "::ffff:192.0.2.1".parse().unwrap();
        assert_eq!(NoCallers.client_address(mapped, Some("203.0.113.9")), "192.0.2.1".parse::<IpAddr>().unwrap());
    }

    fn service() -> Arc<RouteService> {
        Arc::new(RouteService::new(
            Box::new(|| None),
            Arc::new(NoCallers),
            RouteSettings::standard(Duration::from_secs(10)),
            String::new(),
            Arc::new(ferrobase_data::SystemClock),
        ))
    }

    /// Two services of one process each count their own request ids: the first id of each is `route-1`.
    #[test]
    fn each_service_counts_its_own_request_ids() {
        let (first, second) = (service(), service());
        assert_eq!(first.request_id("route"), "route-1");
        assert_eq!(second.request_id("route"), "route-1");
        assert_eq!(first.request_id("route"), "route-2");
    }

    /// A body that the test feeds, and the sender of its frames.
    fn fed() -> (mpsc::Sender<Result<Bytes, io::Error>>, BodyStream<Body>) {
        let (sender, mut receiver) = mpsc::channel(4);
        let frames = futures_util::stream::poll_fn(move |context| receiver.poll_recv(context));
        (sender, BodyStream::new(Body::from_stream(frames)))
    }

    /// The time that passed on the paused clock is the limit, up to the millisecond that the clock rounds to.
    fn assert_took(start: Instant, limit: Duration) {
        let took = start.elapsed();
        assert!(
            took >= limit - Duration::from_millis(5) && took <= limit + Duration::from_secs(1),
            "took {took:?}, the limit is {limit:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_body_with_no_frame_for_the_idle_limit_is_cut() {
        let service = service();
        let (_sender, frames) = fed();
        let (chunks, mut receiver) = mpsc::channel(BODY_CHUNKS);
        let start = Instant::now();
        ferrobase_log::spawn(pump(frames, (chunks, oneshot::channel().0), 1024, service.clone()));
        // The guard turns a missing cut into a failed assertion: the paused clock gets to it when the pump has no timer.
        let cut = tokio::time::timeout(service.settings.stream_idle * 2, receiver.recv()).await;
        assert!(matches!(cut, Ok(Some(Err(BodyEnd::Cut)))), "the body is cut at the idle limit: {cut:?}");
        assert_took(start, service.settings.stream_idle);
    }

    /// Task 11: the rate of a `stream` body counts after the grace, in the last window. A grace of 30 s and 1 KiB/s
    /// need 30 KiB in each window; a step is 938 ms.
    #[test]
    fn the_rate_window_ends_one_window_after_the_bytes_that_it_needs() {
        let mut rate = RateWindow::new(Duration::from_secs(30), 1024).unwrap();
        assert_eq!(rate.end(), 30_000, "no bytes: the grace");
        rate.arrived(10, 64 * 1024);
        assert_eq!(rate.end(), 938 + 30_000, "fast bytes count to one window after their step");
        rate.arrived(10_000, 64 * 1024 + 7);
        assert_eq!(rate.end(), 938 + 30_000, "a trickle does not move the end");
        rate.arrived(20_000, 128 * 1024);
        assert_eq!(rate.end(), 20_636 + 30_000, "the need of the window again: the end moves");
        assert!(rate.marks.len() <= 2, "old marks go: {:?}", rate.marks);
        // 1 KiB each second for 100 s, in steps of 1 ms: the rate, so the body is not cut.
        for waited in 0..100_000 {
            rate.arrived(20_000 + waited, 128 * 1024 + waited * 1024 / 1000);
            assert!(rate.end() > 20_000 + waited, "a body at the rate is not cut at {waited} ms");
        }
        assert!(rate.marks.len() <= 34, "at most 34 marks: {}", rate.marks.len());
        // A small grace (63 ms: a step of 2 ms) has at most 34 marks too: 1 byte each ms is the rate of 1,000 B/s.
        let mut small = RateWindow::new(Duration::from_millis(63), 1000).unwrap();
        for waited in 0..10_000 {
            small.arrived(waited, waited + 1);
            assert!(small.end() > waited, "a body at the rate is not cut at {waited} ms");
            assert!(small.marks.len() <= 34, "at most 34 marks at {waited} ms: {}", small.marks.len());
        }
        assert_eq!(RateWindow::new(Duration::MAX, 1).map(|rate| rate.end()), Some(u64::MAX), "no overflow");
        assert!(RateWindow::new(Duration::from_secs(30), 0).is_none(), "a rate of 0 is no rate");
    }

    /// M1: a route that stops reading ends the pump at the drain limit, not at the idle limit of a client that is quiet.
    #[tokio::test(start_paused = true)]
    async fn a_route_that_stops_reading_ends_the_pump_at_the_drain_limit() {
        let service = service();
        let (_sender, frames) = fed();
        let (chunks, receiver) = mpsc::channel(BODY_CHUNKS);
        drop(receiver);
        let start = Instant::now();
        let pumped = pump(frames, (chunks, oneshot::channel().0), 1024, service.clone());
        let ended = tokio::time::timeout(service.settings.drain_wait * 2, pumped).await;
        assert!(ended.is_ok(), "the pump ends at the drain limit");
        assert_took(start, service.settings.drain_wait);
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_over_the_limit_is_drained_up_to_the_bound_of_bytes() {
        let service = service();
        let (sender, frames) = fed();
        let (chunks, mut receiver) = mpsc::channel(BODY_CHUNKS);
        let start = Instant::now();
        let ended = ferrobase_log::spawn(pump(frames, (chunks, oneshot::channel().0), 10, service.clone()));
        sender.send(Ok(Bytes::from(vec![1_u8; 64]))).await.unwrap();
        assert!(matches!(receiver.recv().await, Some(Ok(chunk)) if chunk.len() == 10));
        assert!(matches!(receiver.recv().await, Some(Err(BodyEnd::TooLarge))));
        // The client goes on: the drain takes frames until the bound of bytes, then ends with the body still open.
        for _ in 0..4 {
            sender.send(Ok(Bytes::from(vec![1_u8; 600 * 1024]))).await.unwrap();
        }
        ended.await.unwrap();
        assert!(start.elapsed() < service.settings.drain_wait, "the bound of bytes ended the drain, not its time limit");
        assert!(sender.is_closed(), "the body is dropped after the drain");
    }

    #[tokio::test(start_paused = true)]
    async fn a_drain_of_a_quiet_client_ends_at_the_drain_limit() {
        let service = service();
        let (_sender, frames) = fed();
        let start = Instant::now();
        drain(frames, &service).await;
        assert_took(start, service.settings.drain_wait);
    }

    /// M3: a cookie with no name hides its value from a name check.
    #[test]
    fn a_cookie_of_the_auth_prefix_is_reserved_also_with_no_name() {
        let refresh = ferrobase_auth::http::session_routes::REFRESH_COOKIE;
        let flow = ferrobase_auth::oidc::flow::FLOW_COOKIE;
        for real in [refresh, flow] {
            assert!(reserved_cookie(&format!("{real}=x; Path=/")), "{real}");
            assert!(reserved_cookie(&format!("{real}=; Path=/; Max-Age=0")), "{real} cleared");
            assert!(reserved_cookie(&format!("={real}=x")), "{real} with no name");
            assert!(reserved_cookie(&format!("{}=1", real.to_ascii_uppercase())), "{real} in upper case");
        }
        for reserved in ["__HOST-FB_x=1", " __host-fb_=1", "=__Host-fb_refresh=x"] {
            assert!(reserved_cookie(reserved), "{reserved:?}");
        }
        for free in ["session=ok", "a=__Host-fb_refresh", "=session=1", "__Host-ferrobase-refresh=x", ""] {
            assert!(!reserved_cookie(free), "{free:?}");
        }
    }

    /// F53: the chunks before a cut reach the client, also when the cut is in the channel before the server writes them
    /// (the server then reads the chunk and the cut in one pass). The answer then has no last chunk. On a loopback socket:
    /// the bytes that the server buffers are only lost on a real connection.
    #[tokio::test]
    async fn the_chunks_before_a_cut_reach_the_client() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (sender, receiver) = mpsc::channel(4);
        sender.send(Ok(Bytes::from_static(b"partial"))).await.unwrap();
        sender.send(Err(io::Error::new(io::ErrorKind::ConnectionAborted, "cut"))).await.unwrap();
        drop(sender);
        let receiver = Arc::new(std::sync::Mutex::new(Some(receiver)));
        let router = Router::new().route(
            "/",
            any(move || {
                let receiver = receiver.lock().unwrap().take().unwrap();
                async move { head_answer(200, Vec::new(), RouteResponseBody::Stream(receiver), false) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        ferrobase_log::spawn(async move { axum::serve(listener, router).await });
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client.write_all(b"GET / HTTP/1.1\r\nhost: test\r\n\r\n").await.unwrap();
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.contains("\r\n7\r\npartial\r\n"), "the chunk before the cut is lost: {answer:?}");
        assert!(!answer.contains("\r\n0\r\n\r\n"), "a cut answer has no last chunk: {answer:?}");
    }
}
