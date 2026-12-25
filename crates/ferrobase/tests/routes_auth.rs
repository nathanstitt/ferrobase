//! The caller of a route from the authenticator of 1c (plan 3b, Task 17, a security task): a session, an API token and an
//! impersonation session each reach a route as the caller, with the values of its session; each refusal of a token has
//! its status; the scope of an API token holds for the method and for each write of `ctx.db`; the write of an
//! impersonation caller has its mark; each route request counts in the limit of class `G`.
//!
//! The server is the route router of `ferrobase::routes_http` on a real socket, over the pool of the fixture app
//! `tests/fixtures/routes_auth`, on the database and the auth service of a `TestAuth` of 1c (its clock is the clock of
//! the server, and a test moves it).
//!
//! Test rules: no sleep, no bound on elapsed time. A request waits for its answer; `HANG_GUARD` is a failure path only.
use crate::server_code;

use std::future::{Future, IntoFuture};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue};
use bytes::Bytes;
use ferrobase::page_frames::{FRAME_CALL_PERMITS, FRAME_QUEUE_LEN, FRAME_QUEUE_WAIT, FrameCalls, frame_policy};
use ferrobase::routes_http::{AuthRouteCaller, RouteCaller, RouteService, RouteSettings, router};
use ferrobase_auth::http::address::limit_key;
use ferrobase_auth::http::{PlainHttpPeers, TlsTransport};
use ferrobase_auth::test_support::{SettingsPatch, TestAuth, TestUser};
use ferrobase_auth::throttle::{LimitClass, ThrottleKey};
use ferrobase_data::{CollectionName, FrozenTimer, Op, PackageName, Row, Schema, Value as DataValue, WriteError};
use ferrobase_js::FrameAncestors;
use ferrobase_js::{Pool, PoolSettings};
use ferrobase_sync::test_support::{CORE_SCHEMA, HANG_GUARD, test_id};
use ferrobase_testlog::Capturing;
use futures_util::FutureExt;
use reqwest::header::{AUTHORIZATION, COOKIE, RETRY_AFTER};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// The compiled schema of the package `app` of the fixture copy `app`, as JSON text.
async fn compiled_schema(app: &std::path::Path) -> String {
    let script = ferrobase_build::build_schema_bundle(app, "demo").await.unwrap_or_else(|error| panic!("{error}"));
    ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT))
        .await
        .unwrap()
        .unwrap_or_else(|error| panic!("the schema does not evaluate: {error}"))
}

/// An auth server of 1c with the fixture app's database, and the route router of that app on a socket of its own.
struct Scene {
    auth: TestAuth,
    base: String,
    client: reqwest::Client,
    /// The service of the router on the socket: the frame policy of a page uses it too.
    service: Arc<RouteService>,
    /// The pool and the copy of the fixture stay as long as the scene.
    _pool: Arc<Pool>,
    _app: tempfile::TempDir,
}

impl Scene {
    async fn start() -> Scene {
        Scene::build(|patch| patch).await
    }

    /// As [`Scene::start`], with the trusted proxy range `range` (`http.trustedProxy`).
    async fn start_trusting(range: &str) -> Scene {
        Scene::build(|patch| patch.set("http.trustedProxy", range)).await
    }

    /// The scene, with the auth settings of `settings` on top of those of each scene.
    async fn build(settings: impl FnOnce(SettingsPatch) -> SettingsPatch) -> Scene {
        let app = server_code::fixture_copy("routes_auth");
        let bundle = server_code::built_bundle(app.path()).await;
        let schema_json = compiled_schema(app.path()).await;
        // Roles of the tests: `admin` is a role that a role change gives.
        let patch = settings(SettingsPatch::default().app_schema(&schema_json).set("auth.roles", "admin,member"));
        let auth = TestAuth::start(patch).await;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema_json).unwrap()).unwrap();
        let settings = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 2,
            route_calls: 4,
            after_calls: 4,
            ..PoolSettings::default()
        };
        let timer = Arc::new(FrozenTimer::new());
        let schema = Arc::new(schema);
        let pool = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, timer))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(auth.database().clone());
        pool.hold_limits_for_tests();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let current = pool.clone();
        let service = Arc::new(RouteService::new(
            Box::new(move || Some(current.clone())),
            Arc::new(AuthRouteCaller::of(auth.auth())),
            RouteSettings::standard(Duration::from_secs(10)),
            auth.auth().settings().public_origin(),
            Arc::new(auth.clock().clone()),
        ));
        let app_router = router(service.clone()).into_make_service_with_connect_info::<SocketAddr>();
        ferrobase_log::spawn(axum::serve(ferrobase_sync::server::listener(listener), app_router).into_future());
        Scene { auth, base, client: ferrobase_client_tls::builder().unwrap().build().unwrap(), service, _pool: pool, _app: app }
    }

    /// A route router of the same pool and auth service with the rule `plain_http`, for requests that a test sends with
    /// the peer address of its choice.
    fn router_with(&self, plain_http: PlainHttpPeers) -> axum::Router {
        let current = self._pool.clone();
        router(Arc::new(
            RouteService::new(
                Box::new(move || Some(current.clone())),
                Arc::new(AuthRouteCaller::of(self.auth.auth())),
                RouteSettings::standard(Duration::from_secs(10)),
                self.auth.auth().settings().public_origin(),
                Arc::new(self.auth.clock().clone()),
            )
            .with_plain_http(plain_http),
        ))
    }

    /// The number of rows of the table `table` of the app.
    fn count(&self, table: &'static str) -> i64 {
        let sql = match table {
            "demo_notes" => "SELECT count(*) FROM demo_notes",
            "demo_admins" => "SELECT count(*) FROM demo_admins",
            other => panic!("no count statement for {other}"),
        };
        self.auth.database().read_for_tests(|conn| conn.query_row(sql, [], |row| row.get(0))).unwrap()
    }

    /// A system write of `sql` with the text `id`: no auth function runs.
    async fn system_sql(&self, sql: &'static str, id: &str) {
        let (database, id) = (self.auth.database().clone(), id.to_string());
        ferrobase_log::spawn_blocking(move || {
            database.system_write(Vec::new(), move |tx| {
                tx.execute(sql, [&id])?;
                Ok::<(), WriteError>(())
            })
        })
        .await
        .unwrap()
        .unwrap();
    }

    /// A call of the route `path` (a `POST` of a stream route) that is open: it answered `ready` and waits for its body.
    async fn open_gate(&self, path: &str, token: &str) -> Gate {
        let (sender, mut receiver) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
        let body = reqwest::Body::wrap_stream(futures_util::stream::poll_fn(move |context| receiver.poll_recv(context)));
        let mut answer = guard("the head", self.request(reqwest::Method::POST, path, Some(token)).body(body).send()).await.unwrap();
        assert_eq!(answer.status().as_u16(), 200);
        assert_eq!(guard("a chunk", answer.chunk()).await.unwrap().unwrap(), "ready");
        Gate { answer, sender }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/demo{path}", self.base)
    }

    /// The request of `method` at `path` with the bearer `token`.
    fn request(&self, method: reqwest::Method, path: &str, token: Option<&str>) -> reqwest::RequestBuilder {
        let request = self.client.request(method, self.url(path));
        match token {
            Some(token) => request.header(AUTHORIZATION, format!("Bearer {token}")),
            None => request,
        }
    }

    async fn get(&self, path: &str, token: &str) -> (u16, Value) {
        json_of(guard("a GET", self.request(reqwest::Method::GET, path, Some(token)).send()).await.unwrap()).await
    }

    async fn post(&self, path: &str, token: &str) -> (u16, Value) {
        json_of(guard("a POST", self.request(reqwest::Method::POST, path, Some(token)).send()).await.unwrap()).await
    }

    /// The rows of `demo_notes`: (the commit number, the title).
    fn notes(&self) -> Vec<(i64, String)> {
        self.auth
            .database()
            .read_for_tests(|conn| {
                conn.prepare("SELECT _seq, title FROM demo_notes ORDER BY _seq")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect()
            })
            .unwrap()
    }

    /// The rows of `_impersonation_commits`: (seq, session, actor, user).
    fn marks(&self) -> Vec<(i64, String, String, String)> {
        self.auth
            .database()
            .auth_read(|conn| {
                conn.prepare("SELECT seq, session, actor, user FROM _impersonation_commits ORDER BY seq")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                    .collect()
            })
            .unwrap()
    }

    /// One row of `collection` of the package `app`, by a system write.
    async fn seed(&self, collection: &str, name: &str) {
        let row: Row = [("id".to_string(), DataValue::Text(test_id(name))), ("title".to_string(), DataValue::Text(name.to_string()))]
            .into_iter()
            .collect();
        let op = Op::Insert { collection: CollectionName::parse(collection).unwrap(), row };
        let database = self.auth.database().clone();
        ferrobase_log::spawn_blocking(move || database.system_write(vec![op], |_| Ok::<(), WriteError>(()))).await.unwrap().unwrap();
    }

    /// A member with a session, and the rows that the rules of `proved` and `kinds` show or hide.
    async fn member(&self) -> (TestUser, String) {
        let (user, signed) = self.member_signed().await;
        (user, signed.access_token)
    }

    async fn member_signed(&self) -> (TestUser, ferrobase_auth::test_support::Signed) {
        let user = self.auth.make_user("member").await;
        let signed = self.auth.sign_in(&user).await;
        (user, signed)
    }
}

/// An open call: the client sends its body and reads what the route did after the wait.
struct Gate {
    answer: reqwest::Response,
    sender: mpsc::Sender<Result<Bytes, std::io::Error>>,
}

impl Gate {
    /// Sends the first chunk of the body, ends it, and gives the next chunk of the answer.
    async fn go(mut self) -> String {
        self.sender.send(Ok(Bytes::from_static(b"go"))).await.unwrap();
        drop(self.sender);
        let chunk = guard("a chunk", self.answer.chunk()).await.unwrap().unwrap();
        String::from_utf8(chunk.to_vec()).unwrap()
    }
}

/// The status and the JSON body of an answer.
async fn json_of(response: reqwest::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let text = guard("a body", response.text()).await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or_else(|error| panic!("the body {text:?} is not JSON: {error}")))
}

/// The code of the error body.
fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code in {body}"))
}

/// A1: the user of a route is the user of the session with its role, and the rules see the session of the caller: a
/// session of kind `user` reads a row that is for its kind; an API token and an impersonation session do not. A token of
/// a user whose role changed gets the new role.
#[tokio::test]
async fn a_signed_in_caller_reaches_a_private_route_as_itself_with_its_role_and_session() {
    let scene = Scene::start().await;
    scene.seed("demo/kinds", "kind row").await;
    let (user, token) = scene.member().await;
    let (status, body) = scene.get("/me", &token).await;
    assert_eq!((status, &body), (200, &json!({ "id": user.id, "role": "member" })));
    assert_eq!(scene.get("/seen", &token).await.1["kinds"], 1, "a session of kind user reads the row for its kind");
    let api = scene.auth.api_token(&user, &["read"]).await;
    let (status, body) = scene.get("/seen", &api).await;
    assert_eq!((status, &body["kinds"]), (200, &json!(0)), "an API token has the kind api_token: {body}");
    let actor = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&user, &actor).await;
    let (status, body) = scene.get("/seen", &acting.access_token).await;
    assert_eq!((status, &body["kinds"]), (200, &json!(0)), "impersonation has its own kind: {body}");
    let changed = scene.auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": user.id, "role": "admin"}})).await;
    assert_eq!(changed["ok"], true, "{changed}");
    let (status, body) = scene.get("/me", &token).await;
    assert_eq!((status, body["role"].as_str()), (200, Some("admin")), "the role of now: {body}");
}

/// A2.
#[tokio::test]
async fn an_expired_token_is_401_token_expired() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    assert_eq!(scene.get("/me", &token).await.0, 200, "the positive control");
    scene.auth.clock().advance(Duration::from_secs(24 * 60 * 60));
    let (status, body) = scene.get("/me", &token).await;
    assert_eq!((status, code(&body)), (401, "token_expired"), "{body}");
}

/// A3.
#[tokio::test]
async fn a_token_of_an_ended_session_is_401_session_ended() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    assert_eq!(scene.get("/me", &token).await.0, 200, "the positive control");
    let out = scene.auth.http().with_bearer(&token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let (status, body) = scene.get("/me", &token).await;
    assert_eq!((status, code(&body)), (401, "session_ended"), "{body}");
}

/// A4: the disable has been written and the worker that ends the sessions failed, so the session is live and its user is
/// disabled.
#[tokio::test]
async fn a_disabled_user_is_403_user_disabled() {
    let scene = Scene::start().await;
    let (user, token) = scene.member().await;
    assert_eq!(scene.get("/me", &token).await.0, 200, "the positive control");
    scene.auth.auth().fail_next_user_change();
    let (database, id) = (scene.auth.database().clone(), user.id.clone());
    ferrobase_log::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&id])?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .unwrap()
    .unwrap();
    scene.auth.user_changes_settled().await;
    let (status, body) = scene.get("/me", &token).await;
    assert_eq!((status, code(&body)), (403, "user_disabled"), "{body}");
}

/// A5: a token with `read` calls a `GET` route and gets 403 on a `POST` route. A token with `write` only gets 403 on both:
/// a route answer carries data, so each route needs `read` (fix H ruling R4), and the refused `POST` writes nothing. The
/// twin: a token with `read` and `write` calls the `POST` route.
#[tokio::test]
async fn an_api_token_with_read_calls_get_and_gets_403_insufficient_scope_on_post() {
    let scene = Scene::start().await;
    let (user, _) = scene.member().await;
    let read = scene.auth.api_token(&user, &["read"]).await;
    assert_eq!(scene.get("/me", &read).await.0, 200);
    let (status, body) = scene.post("/write-post", &read).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"), "{body}");
    assert!(scene.notes().is_empty(), "the refused request wrote nothing");
    let write = scene.auth.api_token(&user, &["write"]).await;
    let (status, body) = scene.get("/me", &write).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"), "{body}");
    let (status, body) = scene.post("/write-post", &write).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"), "{body}");
    assert!(scene.notes().is_empty(), "the refused request wrote nothing");
    let both = scene.auth.api_token(&user, &["read", "write"]).await;
    assert_eq!(scene.post("/write-post", &both).await.0, 200, "the twin: a token that may read and write");
    assert_eq!(scene.notes().len(), 1);
}

/// Fix H: a `POST` route that only reads answers rows. A token with `write` only gets 403 `insufficient_scope` and no
/// rows. The twin: a token with `read` and `write` gets the titles.
#[tokio::test]
async fn a_write_only_token_gets_no_data_from_a_post_route() {
    let scene = Scene::start().await;
    let (user, session) = scene.member().await;
    assert_eq!(scene.post("/write-post", &session).await.0, 200, "the session writes the row");
    let write = scene.auth.api_token(&user, &["write"]).await;
    let (status, body) = scene.post("/titles-post", &write).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"), "{body}");
    let both = scene.auth.api_token(&user, &["read", "write"]).await;
    let (status, body) = scene.post("/titles-post", &both).await;
    assert_eq!((status, body.clone()), (200, json!(["by post"])), "{body}");
}

/// A6: a write of a route call of an impersonation caller has the mark of 1c with the commit's number: also a write of
/// `ctx.admin.db` in that call.
#[tokio::test]
async fn a_write_of_an_impersonation_caller_has_its_mark() {
    let scene = Scene::start().await;
    let (user, _) = scene.member().await;
    let actor = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&user, &actor).await;
    assert_eq!(scene.post("/write-post", &acting.access_token).await.0, 200);
    assert_eq!(scene.post("/write-admin", &acting.access_token).await.0, 200);
    let notes = scene.notes();
    assert_eq!(notes.len(), 2, "{notes:?}");
    let expected: Vec<(i64, String, String, String)> =
        notes.iter().map(|(seq, _)| (*seq, acting.session.clone(), actor.id.clone(), user.id.clone())).collect();
    assert_eq!(scene.marks(), expected, "one mark for each write of the caller, the admin write too");
    // The write of the user's own session has none.
    let (_, own) = scene.member().await;
    assert_eq!(scene.post("/write-post", &own).await.0, 200);
    assert_eq!(scene.marks().len(), 2, "a write of an own session has no mark");
}

/// A7: a rule on `session.mfa` refuses a session with no second factor through `ctx.db`; `ctx.admin.db` has full
/// authority.
#[tokio::test]
async fn a_rule_on_session_mfa_sees_the_session_of_the_caller() {
    let scene = Scene::start().await;
    scene.seed("demo/proved", "proved row").await;
    let (_, token) = scene.member().await;
    let (status, body) = scene.get("/seen", &token).await;
    assert_eq!((status, &body["proved"], &body["provedAdmin"]), (200, &json!(0), &json!(1)), "{body}");
}

/// A8: the counters are those of 1c, in the class of the routes (R). A request that no route matches counts too, and the
/// answer past the limit is 429 with `Retry-After` and `retryAfter`.
#[tokio::test]
async fn the_throttle_answers_429_after_the_limit_of_class_r() {
    let scene = Scene::start().await;
    let key = ThrottleKey::Address(limit_key(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    // The limit of class R is 3000 requests: two are left for the route requests below.
    for _ in 0..2998 {
        scene.auth.auth().throttle().check(LimitClass::R, &key).unwrap();
    }
    for _ in 0..2 {
        let (status, body) = json_of(guard("a request", scene.request(reqwest::Method::GET, "/nothing", None).send()).await.unwrap()).await;
        assert_eq!((status, code(&body)), (404, "not_found"), "{body}");
    }
    let response = guard("a request", scene.request(reqwest::Method::GET, "/nothing", None).send()).await.unwrap();
    let retry = response.headers().get(RETRY_AFTER).and_then(|value| value.to_str().ok()).map(str::to_string);
    let (status, body) = json_of(response).await;
    assert_eq!((status, code(&body)), (429, "rate_limited"), "{body}");
    assert!(retry.as_ref().is_some_and(|seconds| seconds.parse::<u64>().is_ok_and(|seconds| seconds > 0)), "Retry-After: {retry:?}");
    assert!(body["error"]["retryAfter"].as_u64().is_some_and(|seconds| seconds > 0), "{body}");
}

/// A9: a public route with a valid bearer has `ctx.user`; with no bearer it has none; a bearer that is refused is 401
/// also on a public route.
#[tokio::test]
async fn a_public_route_with_a_refused_bearer_is_401() {
    let scene = Scene::start().await;
    let (user, token) = scene.member().await;
    let (status, body) = scene.get("/pub", &token).await;
    assert_eq!((status, body["user"]["id"].as_str()), (200, Some(user.id.as_str())), "{body}");
    let anonymous = json_of(guard("a GET", scene.request(reqwest::Method::GET, "/pub", None).send()).await.unwrap()).await;
    assert_eq!(anonymous, (200, json!({ "user": null })));
    let (status, body) = scene.get("/pub", "not a token").await;
    assert_eq!((status, code(&body)), (401, "invalid_token"), "{body}");
}

/// A10: `request.url` has the public origin of 1c, the path and the query.
#[tokio::test]
async fn request_url_has_the_public_url() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    let (status, body) = scene.get("/url?x=1", &token).await;
    assert_eq!((status, body["url"].as_str()), (200, Some("https://app.example.test/api/demo/url?x=1")), "{body}");
}

/// A11 (pre-flight B2): a token with only `read` calls a `GET` route that writes through `ctx.db`: the write is refused
/// and no row is written. The twin with a token that may write does write.
#[tokio::test]
async fn a_read_token_on_a_get_route_that_writes_through_ctx_db_is_403() {
    let scene = Scene::start().await;
    let (user, _) = scene.member().await;
    let read = scene.auth.api_token(&user, &["read"]).await;
    let (status, body) = scene.get("/write-get", &read).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"), "{body}");
    assert!(scene.notes().is_empty(), "the write of a read token is refused");
    let both = scene.auth.api_token(&user, &["read", "write"]).await;
    assert_eq!(scene.get("/write-get", &both).await.0, 200, "the twin");
    assert_eq!(scene.notes().len(), 1);
}

/// A12: a cookie never gives a caller, and neither `Authorization` nor `Cookie` reaches the route.
#[tokio::test]
async fn a_cookie_gives_no_caller_and_the_bearer_and_the_cookie_never_reach_the_route() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    let cookie_only = scene.request(reqwest::Method::GET, "/me", None).header(COOKIE, "__Host-fb_refresh=x");
    let (status, body) = json_of(guard("a GET", cookie_only.send()).await.unwrap()).await;
    assert_eq!((status, code(&body)), (401, "invalid_token"), "{body}");
    let both = scene.request(reqwest::Method::GET, "/headers", Some(&token)).header(COOKIE, "a=b");
    let (status, names) = json_of(guard("a GET", both.send()).await.unwrap()).await;
    assert_eq!(status, 200);
    let names: Vec<&str> = names.as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(!names.contains(&"authorization") && !names.contains(&"cookie"), "{names:?}");
    assert!(names.contains(&"host"), "the positive control: other headers arrive: {names:?}");
}

/// One request to `router` as the peer `peer`, with a bearer, over plain HTTP or over TLS. The answer: status and JSON.
async fn from_peer(router: &axum::Router, peer: &str, path: &str, token: Option<&str>, tls: bool) -> (u16, Value) {
    let mut request = axum::http::Request::builder().uri(format!("/api/demo{path}"));
    if let Some(token) = token {
        request = request.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let mut request = request.body(axum::body::Body::empty()).unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    if tls {
        request.extensions_mut().insert(TlsTransport);
    }
    let response = guard("a request", tower::ServiceExt::oneshot(router.clone(), request)).await.unwrap();
    let status = response.status().as_u16();
    let bytes = guard("a body", axum::body::to_bytes(response.into_body(), usize::MAX)).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// I1 (ruling after Task 17, and the plain HTTP plan of 2026-12-14): over plain HTTP, a request that carries a bearer
/// from a peer that the rule refuses (the dev rule: not loopback and not listed; the serve rule: not loopback and not
/// in a trusted range) is `insecure_transport` before any route runs; no bearer, an allowed peer, TLS and loopback pass.
#[tokio::test]
async fn a_bearer_over_plain_http_from_an_unlisted_peer_is_refused_insecure_transport() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    let lan = scene.router_with(PlainHttpPeers::LoopbackAnd(vec!["192.168.1.7".parse().unwrap()]));
    let (status, body) = from_peer(&lan, "192.168.1.9:5000", "/me", Some(&token), false).await;
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("insecure_transport")), "{body}");
    let (status, body) = from_peer(&lan, "192.168.1.9:5000", "/pub", Some("not a token"), false).await;
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("insecure_transport")), "a public route too: {body}");
    assert_eq!(from_peer(&lan, "192.168.1.9:5000", "/pub", None, false).await.0, 200, "no bearer: the route is public");
    assert_eq!(from_peer(&lan, "192.168.1.7:5000", "/me", Some(&token), false).await.0, 200, "a listed device");
    assert_eq!(from_peer(&lan, "192.168.1.9:5000", "/me", Some(&token), true).await.0, 200, "TLS");
    assert_eq!(from_peer(&lan, "127.0.0.1:5000", "/me", Some(&token), false).await.0, 200, "loopback");
    let proxied = scene.router_with(PlainHttpPeers::LoopbackAndProxies(vec!["192.168.1.0/24".parse().unwrap()]));
    assert_eq!(from_peer(&proxied, "192.168.1.9:5000", "/me", Some(&token), false).await.0, 200, "a trusted proxy");
    let (status, body) = from_peer(&proxied, "192.168.2.9:5000", "/me", Some(&token), false).await;
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("insecure_transport")), "outside the ranges: {body}");
    assert_eq!(from_peer(&proxied, "192.168.2.9:5000", "/pub", None, false).await.0, 200, "no bearer: the route is public");
    assert_eq!(from_peer(&proxied, "192.168.2.9:5000", "/me", Some(&token), true).await.0, 200, "TLS");
}

/// I2: `can` and `authorize` of `ctx.user` read the session of the caller, as `ctx.db` does: a rule on `session.kind` and
/// one on `session.mfa` give the same answer through the three.
#[tokio::test]
async fn can_and_authorize_of_the_caller_see_its_session_as_ctx_db_does() {
    let scene = Scene::start().await;
    scene.seed("demo/kinds", "kind row").await;
    scene.seed("demo/proved", "proved row").await;
    let (user, signed) = scene.member_signed().await;
    let (_, body) = scene.get("/can", &signed.access_token).await;
    assert_eq!(body, json!({ "can": true, "authorized": true, "db": 1, "canProved": false, "dbProved": 0 }), "a session of kind user");
    scene.system_sql("UPDATE _sessions SET mfa_at = 1 WHERE id = ?1", &signed.session).await;
    let (_, body) = scene.get("/can", &signed.access_token).await;
    assert_eq!(body["canProved"], true, "a session that proved a second factor: {body}");
    assert_eq!(body["dbProved"], 1, "{body}");
    let api = scene.auth.api_token(&user, &["read"]).await;
    let (status, body) = scene.get("/can", &api).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({ "can": false, "authorized": false, "db": 0, "canProved": false, "dbProved": 0 }), "an API token: {body}");
    let actor = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&user, &actor).await;
    let (_, body) = scene.get("/can", &acting.access_token).await;
    assert_eq!(body, json!({ "can": false, "authorized": false, "db": 0, "canProved": false, "dbProved": 0 }), "impersonation: {body}");
}

/// I3 control: a call that changes nothing while it is open writes after its wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_call_of_an_unchanged_caller_writes() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    assert_eq!(scene.open_gate("/gated?to=notes", &token).await.go().await, "wrote");
    assert_eq!(scene.count("demo_notes"), 1);
}

/// I3: the session ends while the call is open: the next write is refused with `session_ended`, and so is the next begin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_the_session_ended_is_refused_session_ended() {
    let scene = Scene::start().await;
    for to in ["notes", "begin"] {
        let (_, token) = scene.member().await;
        let gate = scene.open_gate(&format!("/gated?to={to}"), &token).await;
        let out = scene.auth.http().with_bearer(&token).post("/api/auth/sign-out", &json!({})).await;
        assert_eq!(out.status, 204, "{out:?}");
        assert_eq!(gate.go().await, "refused:session_ended", "{to}");
    }
    assert_eq!(scene.count("demo_notes"), 0);
}

/// I3: the user is disabled while the call is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_the_user_was_disabled_is_refused_session_ended() {
    let scene = Scene::start().await;
    let (user, token) = scene.member().await;
    let gate = scene.open_gate("/gated?to=notes", &token).await;
    scene.auth.auth().fail_next_user_change();
    scene.system_sql("UPDATE users SET disabled = 1 WHERE id = ?1", &user.id).await;
    scene.auth.user_changes_settled().await;
    assert_eq!(gate.go().await, "refused:session_ended");
    assert_eq!(scene.count("demo_notes"), 0);
}

/// I3: the actor of an impersonation caller is no superuser any more while the call is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_the_actor_was_demoted_is_refused_session_ended() {
    let scene = Scene::start().await;
    let (user, _) = scene.member().await;
    let actor = scene.auth.make_superuser().await;
    // The last superuser cannot be demoted.
    let _other = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&user, &actor).await;
    let gate = scene.open_gate("/gated?to=notes", &acting.access_token).await;
    scene.auth.auth().fail_next_user_change();
    scene.system_sql("UPDATE users SET superuser = 0 WHERE id = ?1", &actor.id).await;
    scene.auth.user_changes_settled().await;
    assert_eq!(gate.go().await, "refused:session_ended");
    assert_eq!(scene.count("demo_notes"), 0);
}

/// I3: a write after a role change uses the new role: a member is refused by the rule of `admins`; the same call after
/// the role became `admin` writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_a_role_change_uses_the_new_role() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    assert_eq!(scene.open_gate("/gated?to=admins", &token).await.go().await, "refused:rule_denied", "the member role");
    let (user, token) = scene.member().await;
    let gate = scene.open_gate("/gated?to=admins", &token).await;
    let changed = scene.auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": user.id, "role": "admin"}})).await;
    assert_eq!(changed["ok"], true, "{changed}");
    assert_eq!(gate.go().await, "wrote", "the role of now");
    assert_eq!(scene.count("demo_admins"), 1);
}

/// Minor 1: `X-Forwarded-For` of a peer that is no trusted proxy is not read: it cannot move a request to another bucket.
#[tokio::test]
async fn a_forwarded_for_header_of_an_untrusted_peer_does_not_change_the_counted_address() {
    let scene = Scene::start().await;
    let key = ThrottleKey::Address(limit_key(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    for _ in 0..2999 {
        scene.auth.auth().throttle().check(LimitClass::R, &key).unwrap();
    }
    let forged = || scene.request(reqwest::Method::GET, "/nothing", None).header("x-forwarded-for", "10.9.9.9");
    assert_eq!(json_of(guard("a request", forged().send()).await.unwrap()).await.0, 404, "the 3000th request passes");
    assert_eq!(json_of(guard("a request", forged().send()).await.unwrap()).await.0, 429, "the forged address gives no new bucket");
}

/// R2: behind a trusted proxy the client is the right-most untrusted entry; an untrusted peer is itself, header or not.
#[tokio::test]
async fn the_client_address_of_a_trusted_proxy_peer_is_the_forwarded_client() {
    let scene = Scene::start_trusting("127.0.0.1/32").await;
    let caller = AuthRouteCaller::of(scene.auth.auth());
    let ip = |text: &str| text.parse::<IpAddr>().unwrap();
    assert_eq!(caller.client_address(ip("127.0.0.1"), Some("198.51.100.1, 203.0.113.9")), ip("203.0.113.9"));
    assert_eq!(caller.client_address(ip("127.0.0.1"), Some("::ffff:203.0.113.9")), ip("203.0.113.9"));
    assert_eq!(caller.client_address(ip("127.0.0.1"), None), ip("127.0.0.1"));
    assert_eq!(caller.client_address(ip("192.0.2.1"), Some("203.0.113.9")), ip("192.0.2.1"), "an untrusted peer");
}

/// R2: the class-R count of a request behind a trusted proxy is the count of the forwarded client.
#[tokio::test]
async fn a_request_behind_a_trusted_proxy_counts_for_the_forwarded_client() {
    let scene = Scene::start_trusting("127.0.0.1/32").await;
    let key = ThrottleKey::Address(limit_key("203.0.113.9".parse::<IpAddr>().unwrap()));
    for _ in 0..2999 {
        scene.auth.auth().throttle().check(LimitClass::R, &key).unwrap();
    }
    let from = |client: &str| scene.request(reqwest::Method::GET, "/nothing", None).header("x-forwarded-for", client);
    let status = |builder: reqwest::RequestBuilder| async { json_of(guard("a request", builder.send()).await.unwrap()).await.0 };
    assert_eq!(status(from("203.0.113.9")).await, 404, "the 3000th request of the forwarded client passes");
    assert_eq!(status(from("203.0.113.9")).await, 429, "the forwarded client is over its limit");
    assert_eq!(status(from("203.0.113.10")).await, 404, "another forwarded client has its own count");
    let direct = scene.request(reqwest::Method::GET, "/nothing", None);
    assert_eq!(status(direct).await, 404, "a request with no header counts for the proxy 127.0.0.1");
}

/// I2 of the final review: route requests and the sign-in of 1c have each their own budget for one address.
#[tokio::test]
async fn route_requests_and_auth_requests_do_not_spend_one_budget() {
    let scene = Scene::start().await;
    let key = ThrottleKey::Address(limit_key(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    let throttle = scene.auth.auth().throttle();
    for _ in 0..3000 {
        throttle.check(LimitClass::R, &key).unwrap();
    }
    let (status, body) = json_of(guard("a request", scene.request(reqwest::Method::GET, "/nothing", None).send()).await.unwrap()).await;
    assert_eq!((status, code(&body)), (429, "rate_limited"), "the budget of the routes is spent: {body}");
    // Sign-in and refresh of 1c count in class G (`/api/auth` checks it per request).
    throttle.check(LimitClass::G, &key).expect("the budget of 1c (sign-in, refresh) is not spent by the routes");
}

/// I2, the reverse: a spent budget of 1c does not stop the routes.
#[tokio::test]
async fn a_spent_budget_of_1c_does_not_stop_the_routes() {
    let scene = Scene::start().await;
    let key = ThrottleKey::Address(limit_key(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    for _ in 0..600 {
        scene.auth.auth().throttle().check(LimitClass::G, &key).unwrap();
    }
    assert!(scene.auth.auth().throttle().check(LimitClass::G, &key).is_err(), "the positive control: class G is spent");
    let (status, body) = json_of(guard("a request", scene.request(reqwest::Method::GET, "/nothing", None).send()).await.unwrap()).await;
    assert_eq!((status, code(&body)), (404, "not_found"), "{body}");
}

/// Minor 2: the positive control of A7: a session that proved a second factor reads the row.
#[tokio::test]
async fn a_session_with_a_second_factor_reads_a_row_that_a_rule_on_mfa_guards() {
    let scene = Scene::start().await;
    scene.seed("demo/proved", "proved row").await;
    let (_, signed) = scene.member_signed().await;
    scene.system_sql("UPDATE _sessions SET mfa_at = 1 WHERE id = ?1", &signed.session).await;
    let (_, body) = scene.get("/seen", &signed.access_token).await;
    assert_eq!(body["proved"], 1, "{body}");
}

/// Minor 3: the commit of a transaction of an impersonation caller has the mark.
#[tokio::test]
async fn a_transaction_of_an_impersonation_caller_has_its_mark() {
    let scene = Scene::start().await;
    let (user, _) = scene.member().await;
    let actor = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&user, &actor).await;
    assert_eq!(scene.post("/write-tx", &acting.access_token).await.0, 200);
    let notes = scene.notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(scene.marks(), vec![(notes[0].0, acting.session.clone(), actor.id.clone(), user.id.clone())]);
}

/// The header names that may carry a client address: a route never sees one of them (ruling 11).
const ADDRESS_HEADERS: [&str; 5] = ["x-forwarded-for", "forwarded", "x-real-ip", "true-client-ip", "cf-connecting-ip"];

/// G19, R1: with no trusted proxy, `ctx.client` of a route is the socket peer, and a spoofed `X-Forwarded-For` has no
/// effect. The value is frozen.
#[tokio::test]
async fn ctx_client_of_a_route_is_the_peer_and_a_spoofed_header_has_no_effect() {
    let scene = Scene::start().await;
    let spoofed = scene.request(reqwest::Method::GET, "/client", None).header("x-forwarded-for", "203.0.113.9");
    let (status, body) = json_of(guard("a GET", spoofed.send()).await.unwrap()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({ "client": { "address": "127.0.0.1", "network": "127.0.0.1/32" }, "frozen": true }));
}

/// G19, R2 (security checklist 1): with no trusted proxy, one request with a spoofed `X-Forwarded-For` gets the peer as
/// `ctx.client` and counts in class R for the peer. The two values come from one computation.
#[tokio::test]
async fn a_spoofed_forwarded_for_from_an_untrusted_peer_changes_neither_ctx_client_nor_the_limit_key() {
    let scene = Scene::start().await;
    let throttle = scene.auth.auth().throttle();
    let peer = ThrottleKey::Address(limit_key(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    let spoofed = ThrottleKey::Address(limit_key("203.0.113.9".parse::<IpAddr>().unwrap()));
    let before = throttle.count_for_tests(LimitClass::R, &peer);
    let request = scene.request(reqwest::Method::GET, "/client", None).header("x-forwarded-for", "203.0.113.9");
    let (status, body) = json_of(guard("a GET", request.send()).await.unwrap()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["client"], json!({ "address": "127.0.0.1", "network": "127.0.0.1/32" }));
    assert_eq!(throttle.count_for_tests(LimitClass::R, &peer), before + 1, "the request counts for the peer");
    assert_eq!(throttle.count_for_tests(LimitClass::R, &spoofed), 0, "the spoofed address has no count");
}

/// G19, R1 and Review Focus 1: behind a trusted proxy, `ctx.client` is the forwarded client with its `/64`; an IPv4 peer
/// in IPv6 form that is not trusted is the IPv4 address with its `/32`.
#[tokio::test]
async fn ctx_client_behind_a_trusted_proxy_is_the_forwarded_client() {
    let scene = Scene::start_trusting("127.0.0.1/32").await;
    let forwarded = scene.request(reqwest::Method::GET, "/client", None).header("x-forwarded-for", "2001:db8:1:2::5");
    let (status, body) = json_of(guard("a GET", forwarded.send()).await.unwrap()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["client"], json!({ "address": "2001:db8:1:2::5", "network": "2001:db8:1:2::/64" }));
    let (status, body) =
        from_peer(&scene.router_with(PlainHttpPeers::loopback_only()), "[::ffff:192.0.2.7]:5000", "/client", None, false).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["client"], json!({ "address": "192.0.2.7", "network": "192.0.2.7/32" }));
}

/// G19, R4 (ruling 11): no header that can carry a client address reaches a route; the server gives `ctx.client`.
#[tokio::test]
async fn the_forwarded_headers_never_reach_a_route() {
    let scene = Scene::start().await;
    let (_, token) = scene.member().await;
    let mut request = scene.request(reqwest::Method::GET, "/headers", Some(&token)).header("x-test", "one");
    for name in ADDRESS_HEADERS {
        request = request.header(name, "203.0.113.9");
    }
    let (status, names) = json_of(guard("a GET", request.send()).await.unwrap()).await;
    assert_eq!(status, 200, "{names}");
    let names: Vec<&str> = names.as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(names.contains(&"x-test"), "the positive control: other headers arrive: {names:?}");
    for name in ADDRESS_HEADERS {
        assert!(!names.contains(&name), "{name} reached the route: {names:?}");
    }
}

/// The headers of a page load with the `X-Forwarded-For` value `value`.
fn headers_with_xff(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", HeaderValue::from_str(value).unwrap());
    headers
}

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// The frame policy of `path` for the headers `headers` from `peer`, with a cap of its own that is free.
async fn framed(scene: &Scene, path: &str, headers: &HeaderMap, peer: Option<IpAddr>) -> Option<FrameAncestors> {
    let calls = FrameCalls::default();
    guard("a frame policy", frame_policy(&scene.service, &calls, path, headers, peer)).await
}

/// Fills 2999 hits of class R for `client`: the next hit is the last one that passes.
fn fill_class_r(scene: &Scene, client: &str) {
    let key = ThrottleKey::Address(limit_key(client.parse::<IpAddr>().unwrap()));
    for _ in 0..2999 {
        scene.auth.auth().throttle().check(LimitClass::R, &key).unwrap();
    }
}

/// G11, ruling 3: a page whose path matches a page pattern counts once in class R by the client address of PR 1 (the
/// forwarded client of a trusted proxy), before the call; a refused count calls no function and gives `'none'`.
#[tokio::test]
async fn a_framed_page_counts_once_in_class_r_by_the_client_address() {
    let scene = Scene::start_trusting("127.0.0.1/32").await;
    fill_class_r(&scene, "203.0.113.9");
    let headers = headers_with_xff("203.0.113.9");
    assert_eq!(framed(&scene, "/p/forms/x", &headers, Some(LOOPBACK)).await, Some(FrameAncestors::Any), "the 3000th hit passes");
    assert_eq!(framed(&scene, "/p/forms/x", &headers, Some(LOOPBACK)).await, Some(FrameAncestors::None), "the count is refused");
    let other = headers_with_xff("203.0.113.10");
    assert_eq!(framed(&scene, "/p/forms/x", &other, Some(LOOPBACK)).await, Some(FrameAncestors::Any), "another client has its own count");
}

/// G11, ruling 3: a page that no pattern matches is not counted (as before the frame policy).
#[tokio::test]
async fn a_page_with_no_pattern_is_not_counted() {
    let scene = Scene::start_trusting("127.0.0.1/32").await;
    fill_class_r(&scene, "203.0.113.11");
    let headers = headers_with_xff("203.0.113.11");
    assert_eq!(framed(&scene, "/a", &headers, Some(LOOPBACK)).await, None, "no pattern matches");
    assert_eq!(framed(&scene, "/p/forms/x", &headers, Some(LOOPBACK)).await, Some(FrameAncestors::Any), "this is the 3000th hit");
}

/// Security checklist 1: an `X-Forwarded-For` of a peer that is not a trusted proxy changes nothing: the peer is counted.
#[tokio::test]
async fn a_spoofed_forwarded_for_of_an_untrusted_peer_counts_the_peer() {
    let scene = Scene::start().await;
    fill_class_r(&scene, "127.0.0.1");
    let headers = headers_with_xff("10.9.9.9");
    assert_eq!(framed(&scene, "/p/forms/x", &headers, Some(LOOPBACK)).await, Some(FrameAncestors::Any), "the 3000th hit of the peer");
    assert_eq!(framed(&scene, "/p/forms/x", &headers, Some(LOOPBACK)).await, Some(FrameAncestors::None), "the peer is over its limit");
}

/// A matched page with no peer address cannot be counted: no call, `'none'`.
#[tokio::test]
async fn a_page_with_no_peer_gives_none() {
    let scene = Scene::start().await;
    assert_eq!(framed(&scene, "/p/forms/x", &HeaderMap::new(), None).await, Some(FrameAncestors::None));
}

/// The number of permits of `permits`, as `try_acquire_many` takes it.
fn all(permits: usize) -> u32 {
    u32::try_from(permits).unwrap()
}

/// Ruling C1 and G136: at most `FRAME_CALL_PERMITS` frame calls run at one time. A page load that gets no permit in
/// `FRAME_QUEUE_WAIT` gives `'none'`, calls no function (the function of `/p/counted/:token` writes one note for each
/// run) and logs `frame_calls_busy`. The clock of Tokio is paused while the test holds the permits.
#[tokio::test]
async fn a_page_load_past_the_queue_wait_gets_none_and_a_log() {
    let scene = Scene::start().await;
    let calls = FrameCalls::default();
    let headers = HeaderMap::new();
    let policy = || frame_policy(&scene.service, &calls, "/p/counted/x", &headers, Some(LOOPBACK));
    assert_eq!(guard("a frame policy", policy()).await, Some(FrameAncestors::Any), "the positive control: a free permit");
    assert_eq!(scene.count("demo_notes"), 1, "the positive control: the function ran once");
    let held = calls.places.try_acquire_many(all(FRAME_CALL_PERMITS)).unwrap();
    let log = Capturing::start();
    tokio::time::pause();
    let mut load = pin!(policy());
    assert_eq!(futures_util::poll!(load.as_mut()), Poll::Pending, "no permit: the page load waits for one");
    tokio::time::advance(FRAME_QUEUE_WAIT - Duration::from_millis(1)).await;
    assert_eq!(futures_util::poll!(load.as_mut()), Poll::Pending, "1 ms before the end of the wait");
    tokio::time::advance(Duration::from_millis(2)).await;
    assert_eq!(load.as_mut().now_or_never(), Some(Some(FrameAncestors::None)), "the wait ended: no origin can frame the page");
    tokio::time::resume();
    let lines = log.named("frame_ancestors_failed");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].message.contains("frame_calls_busy"), "{lines:?}");
    assert_eq!(scene.count("demo_notes"), 1, "no permit: the function did not run");
    assert_eq!(calls.queue.available_permits(), FRAME_QUEUE_LEN, "the load left the queue");
    drop(held);
    assert_eq!(guard("a frame policy", policy()).await, Some(FrameAncestors::Any), "a free permit again runs the function");
    assert_eq!(scene.count("demo_notes"), 2);
}

/// G136: at most `FRAME_QUEUE_LEN` page loads wait. A load that finds the queue full gives `'none'` at its first poll.
/// The log has at most one `frame_calls_busy` line each second, with the number of lines that it left out.
#[tokio::test]
async fn a_page_load_when_the_queue_is_full_gets_none_at_once() {
    let scene = Scene::start().await;
    let calls = FrameCalls::default();
    let headers = HeaderMap::new();
    let policy = || frame_policy(&scene.service, &calls, "/p/counted/x", &headers, Some(LOOPBACK));
    let held = calls.places.try_acquire_many(all(FRAME_CALL_PERMITS)).unwrap();
    let log = Capturing::start();
    tokio::time::pause();
    let mut waiting: Vec<_> = (0..FRAME_QUEUE_LEN).map(|_| Box::pin(policy())).collect();
    for load in &mut waiting {
        assert_eq!(futures_util::poll!(load.as_mut()), Poll::Pending, "a place of the queue");
    }
    for _ in 0..3 {
        assert_eq!(policy().now_or_never(), Some(Some(FrameAncestors::None)), "the queue is full");
    }
    assert_eq!(log.named("frame_ancestors_failed").len(), 1, "one line in one second");
    drop(waiting);
    tokio::time::advance(Duration::from_secs(1)).await;
    let queued = calls.queue.try_acquire_many(all(FRAME_QUEUE_LEN)).unwrap();
    assert_eq!(policy().now_or_never(), Some(Some(FrameAncestors::None)), "the queue is full");
    let lines = log.named("frame_ancestors_failed");
    assert_eq!(lines.len(), 2, "a new second has a new line: {lines:?}");
    assert_eq!(lines[1].field("skipped"), Some("2"), "{lines:?}");
    assert_eq!(scene.count("demo_notes"), 0, "no load ran the function");
    tokio::time::resume();
    drop((held, queued));
    assert_eq!(guard("a frame policy", policy()).await, Some(FrameAncestors::Any), "a free permit runs the function");
}
