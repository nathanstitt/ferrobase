//! The scene of the operator route tests (plan G16 PR 2, Task 6). It has a `TestAuth` with the roles `owner` and
//! `member`. Only `member` holds a group (`backups`). The v1 router has the operator service over the `TestAuth`.
//! The router has no backend. Thus a request that reaches the work of a data path is `503 server_busy`. The router
//! and the auth service use one clock: a test moves both with `clock().advance`.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use ferrobase::data_http::limit::LimitSettings;
use ferrobase::data_http::{BackendSource, DataApi, router};
use ferrobase::operator_http::{AuthSource, OperatorService, RunBoard};
use ferrobase::routes_http::AuthRouteCaller;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_auth::test_support::{SettingsPatch, Signed, TestAuth, TestUser};
use ferrobase_data::{CollectionName, Op, Value as Cell};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::{Capturing, Event};
use serde_json::Value;

/// The target of the log line of an operator request.
pub const OPERATOR_TARGET: &str = "ferrobase::operator_api";

/// The settings of the scene: two roles, `member` holds `backups`, `owner` holds no group, a proof lasts 10 minutes,
/// and an access token lasts one hour (so a test can move the clock past the proof with the same token).
pub fn patch() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", r#"{"member": ["backups"]}"#)
        .set("auth.stepUpMinutes", "10")
        .set("auth.accessTokenSeconds", "3600")
}

/// One answer: the status, the headers and the JSON body (`null` for an empty body).
pub type Answer = (u16, HeaderMap, Value);

pub struct OperatorScene {
    pub auth: TestAuth,
    router: Router,
    log: Capturing,
    /// The run notifier of the service.
    pub board: Arc<RunBoard>,
}

/// The numbers of the run polls that a test changes.
#[derive(Default)]
pub struct Limits {
    /// The requests in flight of each credential.
    pub in_flight: Option<usize>,
    /// The polls that wait at the same time.
    pub max_waiting: Option<usize>,
    /// The longest wait of a poll.
    pub poll_wait: Option<Duration>,
}

impl OperatorScene {
    /// The scene with the settings of [`patch`].
    pub async fn start() -> OperatorScene {
        OperatorScene::start_with(patch()).await
    }

    /// The scene with the settings `patch`.
    pub async fn start_with(patch: SettingsPatch) -> OperatorScene {
        OperatorScene::start_limited(patch, Limits::default()).await
    }

    /// The scene with the settings `patch` and the limits `limits`.
    pub async fn start_limited(patch: SettingsPatch, limits: Limits) -> OperatorScene {
        let log = Capturing::start();
        let auth = TestAuth::start(patch).await;
        let backend: BackendSource = Arc::new(|| None);
        let held = auth.auth().clone();
        let source: AuthSource = Arc::new(move || Some(held.clone()));
        let board = RunBoard::new();
        let mut service = OperatorService::new(source).with_board(board.clone());
        if let Some(most) = limits.max_waiting {
            service = service.with_max_waiting(most);
        }
        if let Some(wait) = limits.poll_wait {
            service = service.with_poll_wait(wait);
        }
        let mut api = DataApi::new(
            backend,
            Arc::new(AuthRouteCaller::of(auth.auth())),
            PlainHttpPeers::loopback_only(),
            Arc::new(auth.clock().clone()),
        )
        .with_operator(Arc::new(service));
        if let Some(in_flight) = limits.in_flight {
            api = api.with_limits(LimitSettings { in_flight, ..LimitSettings::STANDARD });
        }
        OperatorScene { auth, router: router(Arc::new(api)), log, board }
    }

    /// The scene with no operator service.
    pub async fn start_without_operator() -> OperatorScene {
        let log = Capturing::start();
        let auth = TestAuth::start(patch()).await;
        let backend: BackendSource = Arc::new(|| None);
        let api = DataApi::new(
            backend,
            Arc::new(AuthRouteCaller::of(auth.auth())),
            PlainHttpPeers::loopback_only(),
            Arc::new(auth.clock().clone()),
        );
        OperatorScene { auth, router: router(Arc::new(api)), log, board: RunBoard::new() }
    }

    /// One request below `/api/ferrobase/v1/` with the body `body`, from a loopback peer.
    pub async fn send_body(&self, method: &str, path: &str, bearer: Option<&str>, headers: &[(&str, &str)], body: Body) -> Answer {
        let mut request = Request::builder().method(method).uri(format!("/api/ferrobase/v1/{path}"));
        if let Some(token) = bearer {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut request = request.body(body).expect("a request");
        request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().expect("an address")));
        let response = tokio::time::timeout(HANG_GUARD, tower::ServiceExt::oneshot(self.router.clone(), request))
            .await
            .expect("an answer before the guard")
            .expect("an answer");
        let (parts, body) = response.into_parts();
        let bytes = tokio::time::timeout(HANG_GUARD, axum::body::to_bytes(body, usize::MAX))
            .await
            .expect("a body before the guard")
            .expect("a body");
        (parts.status.as_u16(), parts.headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// One request with the JSON body `body` (none: an empty body).
    pub async fn send(&self, method: &str, path: &str, bearer: Option<&str>, headers: &[(&str, &str)], body: Option<&Value>) -> Answer {
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        let mut all = headers.to_vec();
        all.push(("content-type", "application/json"));
        self.send_body(method, path, bearer, &all, body).await
    }

    /// A signed-in session of a new superuser.
    pub async fn superuser(&self) -> (TestUser, Signed) {
        let user = self.auth.make_superuser().await;
        let signed = self.auth.sign_in(&user).await;
        (user, signed)
    }

    /// A signed-in session of a new user of `role`.
    pub async fn user(&self, role: &str) -> (TestUser, Signed) {
        let user = self.auth.make_user(role).await;
        let signed = self.auth.sign_in(&user).await;
        (user, signed)
    }

    /// Sets the superuser flag of `user` with a write to the users row, as an admin change does. The server keeps at
    /// least one superuser, so a test makes a second one before it takes the flag away.
    pub async fn set_superuser(&self, user: &TestUser, on: bool) {
        let users = CollectionName::parse("users").expect("users");
        let set = [("superuser".to_string(), Cell::Bool(on))].into_iter().collect();
        let op = Op::Update { collection: users, id: user.id.clone().into(), set };
        self.auth.database().system_write(vec![op], |_| Ok(())).expect("the change of the superuser flag");
        self.auth.user_changes_settled().await;
    }

    /// The log lines of the operator routes so far.
    pub fn lines(&self) -> Vec<Event> {
        self.log.all().into_iter().filter(|event| event.target == OPERATOR_TARGET).collect()
    }

    /// Each log line so far.
    pub fn all_lines(&self) -> Vec<Event> {
        self.log.all()
    }
}

/// The error code of an answer body.
pub fn code(body: &Value) -> &str {
    body.pointer("/error/code").and_then(Value::as_str).unwrap_or_else(|| panic!("no error code in {body}"))
}

/// The status and the error code of an answer.
pub fn refusal(answer: &Answer) -> (u16, &str) {
    (answer.0, code(&answer.2))
}
