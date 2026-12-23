//! `ctx.auth.events` with the binary's service (the read of the audit log by managers, Task 4, a security task): a route
//! of the fixture app `tests/fixtures/routes_auth` calls it for its caller, over the auth service of a `TestAuth` of 1c.
//! A manager reads the manager view, a member is `forbidden`, a superuser reads each row, an API token is `forbidden`, the
//! filter has the checks of R48, each call counts in class G by the caller's user id, and an impersonation caller reads
//! as the user it acts as.
//!
//! Test rules: no sleep, no bound on elapsed time. A request waits for its answer; `HANG_GUARD` is a failure path only.
use crate::server_code;

use std::future::{Future, IntoFuture};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::auth_events_service::AuthEventsService;
use ferrobase::routes_http::{AuthRouteCaller, RouteService, RouteSettings, router};
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_auth::throttle::{LimitClass, ThrottleKey};
use ferrobase_data::{FrozenTimer, PackageName, Schema};
use ferrobase_js::{Pool, PoolSettings};
use ferrobase_sync::test_support::{CORE_SCHEMA, HANG_GUARD};
use reqwest::header::AUTHORIZATION;
use serde_json::Value;

async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

async fn compiled_schema(app: &std::path::Path) -> String {
    let script = ferrobase_build::build_schema_bundle(app, "demo").await.unwrap_or_else(|error| panic!("{error}"));
    ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT))
        .await
        .unwrap()
        .unwrap_or_else(|error| panic!("the schema does not evaluate: {error}"))
}

/// An auth server of 1c with TinyCld's roles, and the route router of the fixture app over a pool that has the binary's
/// read of the audit log.
struct Scene {
    auth: TestAuth,
    base: String,
    client: reqwest::Client,
    _pool: Arc<Pool>,
    _app: tempfile::TempDir,
}

impl Scene {
    async fn start() -> Scene {
        let app = server_code::fixture_copy("routes_auth");
        let bundle = server_code::built_bundle(app.path()).await;
        let schema_json = compiled_schema(app.path()).await;
        let patch = SettingsPatch::default()
            .app_schema(&schema_json)
            .set("auth.roles", "owner,admin,member")
            .set("auth.managerRoles", "owner,admin")
            .set("auth.firstRole", "owner");
        let auth = TestAuth::start(patch).await;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema_json).unwrap()).unwrap();
        let settings = PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 2, route_calls: 4, ..PoolSettings::default() };
        let (timer, schema) = (Arc::new(FrozenTimer::new()), Arc::new(schema));
        let pool = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, timer))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(auth.database().clone());
        pool.attach_auth_events(Arc::new(AuthEventsService::of(auth.auth())));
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
        let app_router = router(service).into_make_service_with_connect_info::<SocketAddr>();
        ferrobase_log::spawn(axum::serve(ferrobase_sync::server::listener(listener), app_router).into_future());
        Scene { auth, base, client: ferrobase_client_tls::builder().unwrap().build().unwrap(), _pool: pool, _app: app }
    }

    /// The JSON body of `GET /api/demo/events<query>` with the bearer `token`; the answer must be 200 (the route catches
    /// each throw and answers its code).
    async fn events(&self, query: &str, token: &str) -> Value {
        let request = self.client.get(format!("{}/api/demo/events{query}", self.base)).header(AUTHORIZATION, format!("Bearer {token}"));
        let response = guard("a GET", request.send()).await.unwrap();
        let status = response.status().as_u16();
        let text = guard("a body", response.text()).await.unwrap();
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("the body {text:?} is not JSON: {error}"))
    }
}

/// The subjects (`user`) of the rows of a page.
fn subjects(page: &Value) -> Vec<String> {
    let events = page["events"].as_array().unwrap_or_else(|| panic!("no page: {page}"));
    events.iter().map(|event| event["user"].as_str().unwrap_or("").to_string()).collect()
}

/// E1: a manager's route call reads the manager view (its own rows and its member's, no row about a superuser); a member
/// is `forbidden`; a superuser reads each row; a superuser's API token is `forbidden`; a `user` outside the view is an
/// empty page; a filter value that R48 refuses is `invalid_request`.
#[tokio::test]
async fn a_route_reads_the_auth_event_log_for_its_caller() {
    let scene = Scene::start().await;
    let root = scene.auth.make_superuser().await;
    let manager = scene.auth.make_user("admin").await;
    let member = scene.auth.make_user("member").await;
    let root_token = scene.auth.sign_in(&root).await.access_token;
    let manager_token = scene.auth.sign_in(&manager).await.access_token;
    let member_token = scene.auth.sign_in(&member).await.access_token;

    let page = scene.events("", &manager_token).await;
    let seen = subjects(&page);
    assert!(seen.contains(&member.id), "the manager reads its member's rows: {page}");
    assert!(seen.contains(&manager.id), "the manager reads its own rows: {page}");
    assert!(seen.iter().all(|user| *user == manager.id || *user == member.id), "no row about anyone else: {page}");

    let refused = scene.events("", &member_token).await;
    assert_eq!(refused["code"], "forbidden", "{refused}");

    let all = scene.events("", &root_token).await;
    assert!(subjects(&all).contains(&root.id), "a superuser reads each row: {all}");

    let api = scene.auth.api_token(&root, &["read", "write"]).await;
    let token_refused = scene.events("", &api).await;
    assert_eq!(token_refused["code"], "forbidden", "{token_refused}");

    let outside = scene.events(&format!("?user={}", root.id), &manager_token).await;
    assert_eq!(outside["events"], serde_json::json!([]), "a user outside the view is an empty page: {outside}");

    let bad = scene.events("?since=0", &manager_token).await;
    assert_eq!(bad["code"], "invalid_request", "{bad}");
    assert!(bad["message"].as_str().unwrap().contains("since must be a whole number"), "{bad}");
}

/// E3: an impersonation caller reads as the user it acts as, never as the superuser that impersonates. A superuser that
/// impersonates a member is `forbidden`; one that impersonates a manager reads the manager view: no row about the
/// superuser (a row that only a superuser reads) is in it. The twin: the superuser's own session reads its own rows.
#[tokio::test]
async fn an_impersonation_caller_reads_as_its_target() {
    let scene = Scene::start().await;
    let root = scene.auth.make_superuser().await;
    let manager = scene.auth.make_user("admin").await;
    let member = scene.auth.make_user("member").await;
    let root_token = scene.auth.sign_in(&root).await.access_token;
    scene.auth.sign_in(&manager).await;
    scene.auth.sign_in(&member).await;

    let as_member = scene.auth.impersonation_session(&member, &root).await.access_token;
    let refused = scene.events("", &as_member).await;
    assert_eq!(refused["code"], "forbidden", "{refused}");

    let as_manager = scene.auth.impersonation_session(&manager, &root).await.access_token;
    let page = scene.events("", &as_manager).await;
    let seen = subjects(&page);
    assert!(seen.contains(&manager.id) && seen.contains(&member.id), "the manager view: {page}");
    assert!(!seen.contains(&root.id), "no row about the superuser: {page}");
    let of_root = scene.events(&format!("?user={}", root.id), &as_manager).await;
    assert_eq!(of_root["events"], serde_json::json!([]), "{of_root}");

    let all = scene.events(&format!("?user={}", root.id), &root_token).await;
    assert!(!subjects(&all).is_empty(), "the twin: the superuser reads its own rows: {all}");
}

/// E2: each call counts in class G by the caller's user id, in the server's own counters; over the limit the call is
/// `rate_limited` with the message of the throttle. Another user's count is its own.
#[tokio::test]
async fn each_call_counts_in_class_g_by_user_id() {
    let scene = Scene::start().await;
    let manager = scene.auth.make_user("admin").await;
    let other = scene.auth.make_user("admin").await;
    let token = scene.auth.sign_in(&manager).await.access_token;
    let other_token = scene.auth.sign_in(&other).await.access_token;
    let throttle = scene.auth.auth().throttle().clone();
    let key = ThrottleKey::User(manager.id.clone());
    assert_eq!(throttle.count_for_tests(LimitClass::G, &key), 0);
    assert!(scene.events("", &token).await["events"].is_array());
    assert_eq!(throttle.count_for_tests(LimitClass::G, &key), 1, "the call counted under the caller's user id");
    while throttle.check(LimitClass::G, &key).is_ok() {}
    let limited = scene.events("", &token).await;
    assert_eq!(limited["code"], "rate_limited", "{limited}");
    assert!(limited["message"].as_str().unwrap().contains("too many attempts"), "{limited}");
    assert!(scene.events("", &other_token).await["events"].is_array(), "another user is not limited");
}
