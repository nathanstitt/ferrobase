//! What a Rust package can reach of auth (plan dav-1a, rulings 19 and 20; plan mail-2, ruling 48): the Basic verify
//! handle and the bearer check of a route caller, and nothing else.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use ferrobase_auth::AuthAuthenticator;
use ferrobase_auth::app_passwords::BasicProtocol;
use ferrobase_auth::basic::{BasicRefusal, VerifiedUser};
use ferrobase_auth::service::Auth;
use ferrobase_data::{CommitMark, SessionKindValue, User};
use ferrobase_js::{RouteScopes, ScopeNeed};
use ferrobase_sync::auth::{AuthRefusal, Authenticator, Identity};
use zeroize::Zeroizing;

/// What a Rust package can reach of auth (ruling 19): the Basic verify handle and the bearer check only. It does not give
/// the `Auth` back, so a package cannot sign in, make a token or read a table of auth.
///
/// ```compile_fail
/// fn leak(auth: ferrobase_packages::package_auth::PackageAuth) -> std::sync::Arc<ferrobase_auth::service::Auth> {
///     auth.0
/// }
/// ```
///
/// The twin: the call that the handle gives compiles.
///
/// ```
/// async fn check(auth: &ferrobase_packages::package_auth::PackageAuth) {
///     let peer = std::net::IpAddr::from([127, 0, 0, 1]);
///     let _ = auth.verify_basic("name", "password", ferrobase_auth::app_passwords::BasicProtocol::Dav, peer).await;
/// }
/// ```
#[derive(Clone)]
pub struct PackageAuth(Arc<Auth>);

impl PackageAuth {
    /// The handle of `auth`.
    #[must_use]
    pub fn new(auth: Arc<Auth>) -> PackageAuth {
        PackageAuth(auth)
    }

    /// Checks the name and the password of an HTTP Basic header for `protocol`, as [`Auth::verify_basic`] does: `peer` is
    /// the address of the socket, which the throttle counts.
    ///
    /// # Errors
    /// [`BasicRefusal`]: `Invalid` for 401, `Throttled` for 429 and `Busy` for 503 (both with the seconds to wait), and
    /// `Storage` for 500.
    pub async fn verify_basic(
        &self,
        name: &str,
        password: &str,
        protocol: BasicProtocol,
        peer: IpAddr,
    ) -> Result<VerifiedUser, BasicRefusal> {
        self.0.verify_basic(name, password, protocol, peer).await
    }

    /// The check of a JS route caller (`caller_with` of the server, ruling 48): one `Authorization: Bearer <token>`
    /// header, the session or the API token read on a blocking thread, and the scopes of an API token. The route states
    /// its need (fix H): an answer that carries data needs `read`, a write needs `write`. The HTTP method does not set
    /// it. A session has each scope. The throttle of route requests ran before the package got the request.
    ///
    /// # Errors
    /// [`BearerRefusal`]: each refusal has the status and the code of a JS route.
    pub async fn verify_bearer(&self, headers: &HeaderMap, needed: ScopeNeed) -> Result<BearerCaller, BearerRefusal> {
        verify_with(Arc::new(AuthAuthenticator::new(self.0.clone())), headers, needed).await
    }
}

/// The caller of a bearer, as a JS route sees it. It never gives the token, and its user is never `User::server`. Its
/// fields are private: only [`PackageAuth::verify_bearer`] makes one, so package code cannot change the user, the scopes or
/// the mark of a checked caller.
///
/// ```compile_fail
/// fn forge(caller: &mut ferrobase_packages::package_auth::BearerCaller) {
///     caller.mark = None;
/// }
/// ```
///
/// The twin: the getters compile.
///
/// ```
/// fn read(caller: &ferrobase_packages::package_auth::BearerCaller) -> bool {
///     caller.user().id.as_str().is_empty() || caller.scopes().is_some() || caller.mark().is_some()
/// }
/// ```
#[derive(Clone)]
pub struct BearerCaller {
    user: User,
    scopes: Option<RouteScopes>,
    mark: Option<CommitMark>,
    /// The token and its authenticator, for [`BearerCaller::recheck`]. Private: the token never leaves this module.
    check: TokenCheck,
}

impl BearerCaller {
    /// The caller with the values of its session.
    #[must_use]
    pub fn user(&self) -> &User {
        &self.user
    }

    /// The `read` and `write` scopes of an API token; `None` for a session.
    #[must_use]
    pub fn scopes(&self) -> Option<RouteScopes> {
        self.scopes
    }

    /// The impersonation mark of the session of the caller; `None` else. Each write of the handle of
    /// [`crate::rust_package::PackageContext::as_caller`] carries it; a handle of `as_user` does not.
    #[must_use]
    pub fn mark(&self) -> Option<&CommitMark> {
        self.mark.as_ref()
    }

    /// Reads the caller again, as a JS route does before each write.
    ///
    /// # Errors
    /// The refusals of the recheck of a JS route (`CallerGone`): 401 `session_ended` when the session ended, the user is
    /// disabled or the token is no longer valid; 503 `server_busy` when the read failed.
    pub async fn recheck(&self) -> Result<(), BearerRefusal> {
        match identity_of(self.check.authenticator.clone(), self.check.token.clone()).await {
            Ok(_) => Ok(()),
            Err(BearerRefusal::Busy { .. } | BearerRefusal::Storage) => Err(BearerRefusal::Busy { retry_after: 1 }),
            Err(_) => Err(BearerRefusal::Refused { status: 401, code: "session_ended" }),
        }
    }
}

/// The debug text names the user, the scopes and the mark; never the token.
impl fmt::Debug for BearerCaller {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BearerCaller")
            .field("user", &self.user)
            .field("scopes", &self.scopes)
            .field("mark", &self.mark)
            .finish_non_exhaustive()
    }
}

/// The token of a caller and who checks it again.
#[derive(Clone)]
struct TokenCheck {
    authenticator: Arc<dyn Authenticator>,
    token: Arc<Zeroizing<String>>,
}

/// Why a bearer is refused. The status and the code are those of a JS route.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BearerRefusal {
    /// No `Authorization` header: 401 `unauthenticated`.
    #[error("no Authorization header")]
    Missing,
    /// Two headers (400 `invalid_request`), or not `Bearer <token>` (401 `invalid_token`).
    #[error("the Authorization header is refused: {code}")]
    Malformed {
        /// The HTTP status.
        status: u16,
        /// The error code.
        code: &'static str,
    },
    /// 401 `invalid_token`, `token_expired`, `session_ended`; 403 `user_disabled`.
    #[error("the bearer is refused: {code}")]
    Refused {
        /// The HTTP status.
        status: u16,
        /// The error code.
        code: &'static str,
    },
    /// An API token without a scope that the route needs (`read` or `write`): 403 `insufficient_scope`.
    #[error("the token has no scope {scope}")]
    Scope {
        /// The scope that the token does not have, `read` before `write`.
        scope: &'static str,
    },
    /// 503 `server_busy` with the seconds to wait.
    #[error("the server is busy")]
    Busy {
        /// The seconds after which the client may send the request again.
        retry_after: u64,
    },
    /// 500 `server_error` (the detail goes to the log only).
    #[error("the check of the bearer could not read its data")]
    Storage,
}

impl BearerRefusal {
    /// The HTTP status.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            BearerRefusal::Missing => 401,
            BearerRefusal::Malformed { status, .. } | BearerRefusal::Refused { status, .. } => *status,
            BearerRefusal::Scope { .. } => 403,
            BearerRefusal::Busy { .. } => 503,
            BearerRefusal::Storage => 500,
        }
    }

    /// The error code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            BearerRefusal::Missing => "unauthenticated",
            BearerRefusal::Malformed { code, .. } | BearerRefusal::Refused { code, .. } => code,
            BearerRefusal::Scope { .. } => "insufficient_scope",
            BearerRefusal::Busy { .. } => "server_busy",
            BearerRefusal::Storage => "server_error",
        }
    }

    /// The seconds to wait, for a 503.
    #[must_use]
    pub fn retry_after(&self) -> Option<u64> {
        match self {
            BearerRefusal::Busy { retry_after } => Some(*retry_after),
            _ => None,
        }
    }

    /// The message for the client: the message of a JS route.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            BearerRefusal::Missing => "send the header `Authorization: Bearer <token>`",
            BearerRefusal::Malformed { status: 400, .. } => "send at most one Authorization header",
            BearerRefusal::Malformed { .. } => "the Authorization header is not `Bearer <token>`",
            BearerRefusal::Refused { code, .. } => match *code {
                "token_expired" => "the token has expired",
                "session_ended" => "the session has ended",
                "user_disabled" => "the user is disabled",
                _ => "the token is not valid",
            },
            BearerRefusal::Scope { scope: "read" } => "the token has no scope read",
            BearerRefusal::Scope { .. } => "the token has no scope write",
            BearerRefusal::Busy { .. } => "the server is busy; send the request again",
            BearerRefusal::Storage => "the server could not answer this request",
        }
    }
}

/// The token of the `Authorization` header of a route request (the one parse of the server: JS routes and Rust package
/// routes): `None` for no header. The scheme `Bearer` has no case; the token is not empty and has no space.
///
/// # Errors
/// `Malformed`: 400 `invalid_request` for two headers or more, 401 `invalid_token` for another form.
pub fn parse_bearer(headers: &HeaderMap) -> Result<Option<Zeroizing<String>>, BearerRefusal> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let Some(value) = values.next() else { return Ok(None) };
    if values.next().is_some() {
        return Err(BearerRefusal::Malformed { status: 400, code: "invalid_request" });
    }
    value
        .to_str()
        .ok()
        .and_then(|text| text.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.contains(' '))
        .map(|(_, token)| Some(Zeroizing::new(token.to_owned())))
        .ok_or(BearerRefusal::Malformed { status: 401, code: "invalid_token" })
}

/// The refusal of the authenticator with the status and the code of a route request (the one map of the server: JS
/// routes and Rust package routes). The detail of a storage fault goes to the log only.
#[must_use]
pub fn bearer_refusal(refusal: &AuthRefusal) -> BearerRefusal {
    match refusal {
        AuthRefusal::InvalidToken => BearerRefusal::Refused { status: 401, code: "invalid_token" },
        AuthRefusal::TokenExpired => BearerRefusal::Refused { status: 401, code: "token_expired" },
        AuthRefusal::SessionEnded => BearerRefusal::Refused { status: 401, code: "session_ended" },
        AuthRefusal::UserDisabled => BearerRefusal::Refused { status: 403, code: "user_disabled" },
        AuthRefusal::Busy => BearerRefusal::Busy { retry_after: 1 },
        AuthRefusal::Storage(detail) => {
            tracing::error!(%detail, "a route request could not read its session");
            BearerRefusal::Storage
        }
    }
}

/// The caller of the bearer of `headers` with the scopes of `needed`, from `authenticator`. The scope check is the one of
/// a JS route (`RouteScopes::lacking`).
async fn verify_with(authenticator: Arc<dyn Authenticator>, headers: &HeaderMap, needed: ScopeNeed) -> Result<BearerCaller, BearerRefusal> {
    let token = bearer_token(headers)?;
    let identity = identity_of(authenticator.clone(), token.clone()).await?;
    let scopes = identity.scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
    if let Some(scope) = RouteScopes::lacking(scopes, needed) {
        return Err(BearerRefusal::Scope { scope });
    }
    Ok(BearerCaller { user: identity.user, scopes, mark: identity.mark, check: TokenCheck { authenticator, token } })
}

/// The token of the one `Authorization` header ([`parse_bearer`]); no header is `Missing`.
fn bearer_token(headers: &HeaderMap) -> Result<Arc<Zeroizing<String>>, BearerRefusal> {
    parse_bearer(headers)?.map(Arc::new).ok_or(BearerRefusal::Missing)
}

/// The identity of `token`, read on a blocking thread: the read of a session is a read of the database.
async fn identity_of(authenticator: Arc<dyn Authenticator>, token: Arc<Zeroizing<String>>) -> Result<Identity, BearerRefusal> {
    let identity = match ferrobase_spawn::spawn_blocking(move || authenticator.authenticate(&token)).await {
        Ok(Ok(identity)) => identity,
        Ok(Err(refusal)) => return Err(bearer_refusal(&refusal)),
        Err(error) => {
            tracing::error!(%error, "the read of the session of a package route request did not end");
            return Err(BearerRefusal::Storage);
        }
    };
    // No token has the session kind of server code; a caller with it would act as server code.
    if identity.user.session.kind == SessionKindValue::Server {
        tracing::error!("the authenticator gave a caller with the session kind of server code");
        return Err(BearerRefusal::Storage);
    }
    Ok(identity)
}

#[cfg(test)]
mod tests {
    //! The parts that the served tests of `fbtest` (`crates/ferrobase/tests/rust_routes.rs`, B1-B5) cannot reach: an
    //! authenticator that gives a server-code caller, and the debug text of a caller.
    use super::*;
    use axum::http::HeaderValue;
    use ferrobase_data::test_id;
    use ferrobase_sync::auth::{Binding, Scopes, SessionKind, session_user};

    const TOKEN: &str = "a-token-text-of-the-test";

    /// An authenticator that gives `user` for [`TOKEN`] and refuses each other token.
    struct Fixed {
        user: User,
    }

    impl Authenticator for Fixed {
        fn authenticate(&self, token: &str) -> Result<Identity, AuthRefusal> {
            Scoped { user: self.user.clone(), scopes: None }.authenticate(token)
        }

        fn recheck(&self, _binding: &Binding) -> Result<Identity, AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }

        fn access_token(&self, _binding: &Binding) -> Result<(String, i64), AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }
    }

    /// An authenticator that gives `user` with the API token scopes `scopes` for [`TOKEN`] (`None`: a session).
    struct Scoped {
        user: User,
        scopes: Option<Scopes>,
    }

    impl Authenticator for Scoped {
        fn authenticate(&self, token: &str) -> Result<Identity, AuthRefusal> {
            if token != TOKEN {
                return Err(AuthRefusal::InvalidToken);
            }
            Ok(Identity {
                user: self.user.clone(),
                kind: SessionKind::User,
                mfa: false,
                scopes: self.scopes,
                binding: Binding::Session { id: "s1".to_owned(), generation: 0 },
                expires_at: None,
                mark: None,
                user_tag: None,
            })
        }

        fn recheck(&self, _binding: &Binding) -> Result<Identity, AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }

        fn access_token(&self, _binding: &Binding) -> Result<(String, i64), AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }
    }

    fn headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {TOKEN}")).expect("a header value"));
        headers
    }

    fn signed_in() -> User {
        session_user(test_id("ann").into(), "member".to_owned(), SessionKind::User, false, None, None)
    }

    /// A caller with the session kind of server code is refused (500), never given to the route. The twin: a sign-in.
    #[tokio::test]
    async fn a_server_code_caller_is_refused() {
        let server = Arc::new(Fixed { user: User::server(test_id("ann").into(), "member".to_owned()) });
        let refusal = verify_with(server, &headers(), ScopeNeed::Read).await.map(|caller| caller.user).expect_err("server code");
        assert_eq!((refusal.status(), refusal.code()), (500, "server_error"));

        let user = Arc::new(Fixed { user: signed_in() });
        let caller = verify_with(user, &headers(), ScopeNeed::Read).await.expect("a signed-in caller");
        assert_eq!(caller.user, signed_in());
    }

    /// The route states its need (fix H): an API token needs each scope of it, `read` before `write`. The twins: a token
    /// with the scopes of the need, and a session, which has each scope.
    #[tokio::test]
    async fn the_need_of_the_route_sets_the_scopes() {
        let token = |read, write| Arc::new(Scoped { user: signed_in(), scopes: Some(Scopes { read, write, admin: false }) });
        let refused = |scope| Err(BearerRefusal::Scope { scope });
        let cases = [
            ((true, false), ScopeNeed::Read, Ok(())),
            ((true, false), ScopeNeed::Write, refused("write")),
            ((true, false), ScopeNeed::ReadWrite, refused("write")),
            ((false, true), ScopeNeed::Read, refused("read")),
            ((false, true), ScopeNeed::Write, Ok(())),
            ((false, true), ScopeNeed::ReadWrite, refused("read")),
            ((false, false), ScopeNeed::ReadWrite, refused("read")),
            ((true, true), ScopeNeed::ReadWrite, Ok(())),
        ];
        for ((read, write), needed, expected) in cases {
            let got = verify_with(token(read, write), &headers(), needed).await.map(drop);
            assert_eq!(got, expected, "read {read}, write {write}, need {needed:?}");
        }
        let refusal = verify_with(token(false, true), &headers(), ScopeNeed::Read).await.map(drop).expect_err("no read");
        assert_eq!((refusal.status(), refusal.code(), refusal.message()), (403, "insufficient_scope", "the token has no scope read"));
        let session = Arc::new(Scoped { user: signed_in(), scopes: None });
        assert!(verify_with(session, &headers(), ScopeNeed::ReadWrite).await.is_ok(), "a session has each scope");
    }

    /// An authenticator that gives `user` for [`TOKEN`] until `fault` is set, then a storage fault.
    struct Faulty {
        user: User,
        fault: std::sync::atomic::AtomicBool,
    }

    impl Authenticator for Faulty {
        fn authenticate(&self, token: &str) -> Result<Identity, AuthRefusal> {
            if self.fault.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AuthRefusal::Storage("a fault of the test".to_owned()));
            }
            Fixed { user: self.user.clone() }.authenticate(token)
        }

        fn recheck(&self, _binding: &Binding) -> Result<Identity, AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }

        fn access_token(&self, _binding: &Binding) -> Result<(String, i64), AuthRefusal> {
            Err(AuthRefusal::SessionEnded)
        }
    }

    /// A read fault in the recheck is 503 `server_busy`, as the recheck of a JS route (`CallerGone::Fault`). The twin: the
    /// recheck before the fault passes.
    #[tokio::test]
    async fn a_recheck_fault_is_server_busy() {
        let faulty = Arc::new(Faulty { user: signed_in(), fault: std::sync::atomic::AtomicBool::new(false) });
        let caller = verify_with(faulty.clone(), &headers(), ScopeNeed::ReadWrite).await.expect("a caller");
        assert_eq!(caller.recheck().await, Ok(()));
        faulty.fault.store(true, std::sync::atomic::Ordering::SeqCst);
        let refusal = caller.recheck().await.expect_err("a fault");
        assert_eq!((refusal.status(), refusal.code(), refusal.retry_after()), (503, "server_busy", Some(1)));
    }

    /// The parse of the header gives the messages of a JS route.
    #[test]
    fn the_refusals_of_the_parse_have_the_messages_of_a_js_route() {
        let mut two = headers();
        two.append(AUTHORIZATION, HeaderValue::from_static("Bearer x"));
        let refusal = parse_bearer(&two).expect_err("two headers");
        assert_eq!(
            (refusal.status(), refusal.code(), refusal.message()),
            (400, "invalid_request", "send at most one Authorization header")
        );
        let mut basic = HeaderMap::new();
        basic.insert(AUTHORIZATION, HeaderValue::from_static("Basic eA=="));
        let refusal = parse_bearer(&basic).expect_err("another scheme");
        assert_eq!(refusal.message(), "the Authorization header is not `Bearer <token>`");
        assert_eq!(parse_bearer(&HeaderMap::new()), Ok(None), "the twin: no header is no token");
    }

    /// The debug text of a caller names its user and not its token.
    #[tokio::test]
    async fn the_debug_text_has_no_token() {
        let caller = verify_with(Arc::new(Fixed { user: signed_in() }), &headers(), ScopeNeed::ReadWrite).await.expect("a caller");
        let text = format!("{caller:?}");
        assert!(text.contains(&test_id("ann")), "{text}");
        assert!(!text.contains(TOKEN), "{text}");
    }
}
