//! The keys of route tokens and one-time codes from the master key of 1c (plan 3b, Task 18, a security task): `tokens` and
//! `codes` use the sub-keys `ferrobase/1/mac/route-token` and `ferrobase/1/mac/route-code`, read at each use. A restart
//! with the same master key keeps each token and each live code; a master key rotation makes each of them invalid, as it
//! does for the OTP codes of 1c (spec 10: a keyed hash is not sealed again, the user asks for a new code). No key file
//! is made.
//!
//! The server is the route router of `ferrobase::routes_http` over the pool of the fixture app `tests/fixtures/route_keys`
//! and the auth service of a `TestAuth` of 1c. A request goes to the router with `oneshot`, so that no task of the test
//! holds the pool or the auth service after the scene is dropped (a restart needs the database closed).
//!
//! Test rules: no sleep, no bound on elapsed time. `HANG_GUARD` is a failure path only.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod common;

#[path = "common/key_routes.rs"]
mod key_routes;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use ferrobase::routes_http::{AuthRouteCaller, MasterTokenKey, RouteService, RouteSettings, router};
use ferrobase_auth::secrets::MacLabel;
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_data::{FrozenTimer, PackageName, Schema};
use ferrobase_js::{Bundle, Pool, PoolSettings, TokenKey};
use ferrobase_sync::test_support::{CORE_SCHEMA, HANG_GUARD};
use serde_json::{Value, json};

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// The fixture app, built once for a test: its bundle and its compiled schema.
struct Built {
    _app: tempfile::TempDir,
    bundle: Bundle,
    schema_json: String,
}

impl Built {
    async fn new() -> Built {
        let app = server_code::fixture_copy("route_keys");
        let bundle = server_code::built_bundle(app.path()).await;
        let script = ferrobase_build::build_schema_bundle(app.path(), "demo").await.unwrap_or_else(|error| panic!("{error}"));
        let schema_json = ferrobase_log::spawn_blocking(move || ferrobase_js::evaluate_pure(&script, ferrobase_js::LOAD_LIMIT))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the schema does not evaluate: {error}"));
        Built { _app: app, bundle, schema_json }
    }

    async fn auth(&self) -> TestAuth {
        TestAuth::start(SettingsPatch::default().app_schema(&self.schema_json)).await
    }
}

/// The pool and the route router of the fixture app on `auth`, with the key of tokens and codes of the master key.
struct Scene {
    auth: TestAuth,
    router: Router,
    pool: Arc<Pool>,
}

impl Scene {
    async fn on(built: &Built, auth: TestAuth) -> Scene {
        let mut schema = Schema::from_compiled(&PackageName::core(), CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), &built.schema_json).unwrap()).unwrap();
        let settings = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 2,
            route_calls: 4,
            after_calls: 4,
            ..PoolSettings::default()
        };
        let (bundle, schema, timer) = (built.bundle.clone(), Arc::new(schema), Arc::new(FrozenTimer::new()));
        let pool = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, timer))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(auth.database().clone());
        pool.hold_limits_for_tests();
        pool.attach_token_key(Arc::new(MasterTokenKey::of(auth.auth())));
        let current = pool.clone();
        let service = Arc::new(RouteService::new(
            Box::new(move || Some(current.clone())),
            Arc::new(AuthRouteCaller::of(auth.auth())),
            RouteSettings::standard(Duration::from_secs(10)),
            auth.auth().settings().public_origin(),
            Arc::new(auth.clock().clone()),
        ));
        Scene { auth, router: router(service), pool }
    }

    /// Ends the scene: the router and the pool go, so that the auth service can restart.
    async fn into_auth(self) -> TestAuth {
        let Scene { auth, router, pool } = self;
        drop(router);
        ferrobase_log::spawn_blocking(move || drop(pool)).await.unwrap();
        auth
    }

    /// One request to a route of the app, from a loopback peer with no bearer: the status and the JSON body.
    async fn call(&self, method: &str, path: &str) -> (u16, Value) {
        let mut request =
            axum::http::Request::builder().method(method).uri(format!("/api/demo{path}")).body(axum::body::Body::empty()).unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
        let response = guard("a request", tower::ServiceExt::oneshot(self.router.clone(), request)).await.unwrap();
        let status = response.status().as_u16();
        let bytes = guard("a body", axum::body::to_bytes(response.into_body(), usize::MAX)).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn sign(&self) -> String {
        let (status, body) = self.call("POST", "/keys/sign").await;
        assert_eq!(status, 200, "{body}");
        body["token"].as_str().unwrap_or_else(|| panic!("no token in {body}")).to_string()
    }

    async fn issue(&self) -> (String, String) {
        let (status, body) = self.call("POST", "/keys/issue").await;
        assert_eq!(status, 200, "{body}");
        let text = |name: &str| body[name].as_str().unwrap_or_else(|| panic!("no {name} in {body}")).to_string();
        (text("id"), text("code"))
    }

    /// The status of the verify of `token`, and the subject that a good token names.
    async fn verify(&self, token: &str) -> (u16, Value) {
        self.call("GET", &format!("/keys/verify/{token}")).await
    }

    async fn redeem(&self, id: &str, code: &str) -> (u16, Value) {
        self.call("GET", &format!("/keys/redeem/{id}/{code}")).await
    }

    async fn rotate_master_key(&self) {
        let rotated = self.auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
        assert_eq!(rotated["ok"], true, "{rotated}");
    }
}

const PARTS: &[&[u8]] = &[b"form", b"app", b"payload"];

/// A `MasterTokenKey` whose MACs are read as bytes (a refusal fails the test).
struct Keys(MasterTokenKey);

impl Keys {
    fn of(auth: &Arc<ferrobase_auth::Auth>) -> Keys {
        Keys(MasterTokenKey::of(auth))
    }

    fn token_mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        TokenKey::token_mac(&self.0, parts).unwrap_or_else(|error| panic!("{error:?}"))
    }

    fn code_mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        TokenKey::code_mac(&self.0, parts).unwrap_or_else(|error| panic!("{error:?}"))
    }
}

/// The key does not keep the auth service alive, and a use after the service has stopped is refused with `server_busy`
/// (a stop of the service comes before the stop of the database); with the service alive the same key answers.
#[tokio::test]
async fn a_key_use_after_the_auth_service_is_gone_is_refused_server_busy() {
    let built = Built::new().await;
    let auth = built.auth().await;
    let key = MasterTokenKey::of(auth.auth());
    assert!(key.token_mac(PARTS).is_ok() && key.code_mac(PARTS).is_ok(), "the positive control: the service is alive");
    let stopped = auth.stop().await;
    for refused in [key.token_mac(PARTS), key.code_mac(PARTS)] {
        let error = refused.expect_err("a use after the stop of the service");
        assert_eq!(error.code, "server_busy", "{error:?}");
    }
    drop(stopped);
}

/// I1: `serve` attaches the key (the real start path, not the hand-built scene): a route signs and verifies a token, and
/// issues and redeems a code.
#[test]
fn serve_gives_tokens_and_codes_a_key() {
    let app = common::example_copy();
    key_routes::add_key_routes(app.path());
    let data = tempfile::tempdir().unwrap();
    let server = common::start_app(app.path(), data.path());
    key_routes::assert_keys_work(&format!("{}/api/notes", server.url));
}

/// K1: a token and a live code that a route made verify and redeem after a restart with the same master key. The keys are
/// the two sub-keys of the master key, they differ, and they are the same bytes after the restart.
#[tokio::test]
async fn a_token_signed_by_a_route_verifies_after_a_restart() {
    let built = Built::new().await;
    let scene = Scene::on(&built, built.auth().await).await;
    let token = scene.sign().await;
    let (id, code) = scene.issue().await;
    assert_eq!(scene.verify(&token).await, (200, json!({ "subject": "who" })), "the positive control: before the restart");

    let key = Keys::of(scene.auth.auth());
    let master = scene.auth.auth().master();
    assert_eq!(key.token_mac(PARTS), master.mac_key(MacLabel::RouteToken).mac(PARTS), "the token key is the sub-key RouteToken");
    assert_eq!(key.code_mac(PARTS), master.mac_key(MacLabel::RouteCode).mac(PARTS), "the code key is the sub-key RouteCode");
    assert_ne!(key.token_mac(PARTS), key.code_mac(PARTS), "a token key that is the code key lets a MAC of one pass as the other");
    assert_ne!(key.token_mac(PARTS), master.mac_key(MacLabel::Code).mac(PARTS), "the token key is not the OTP key");
    let before = (key.token_mac(PARTS), key.code_mac(PARTS));
    drop((key, master));

    let restarted = Scene::on(&built, scene.into_auth().await.restart().await).await;
    let key = Keys::of(restarted.auth.auth());
    assert_eq!((key.token_mac(PARTS), key.code_mac(PARTS)), before, "the same master key gives the same keys");
    assert_eq!(restarted.verify(&token).await, (200, json!({ "subject": "who" })), "the token of before the restart");
    assert_eq!(restarted.redeem(&id, &code).await, (200, json!({ "subject": "who" })), "the code of before the restart");
    let (status, body) = restarted.redeem(&id, &code).await;
    assert_ne!(status, 200, "the twin: a code works one time: {body}");
}

/// K2 (spec 10, as for `otp_after_master_rotation`): a master key rotation makes each token and each live code of before it
/// invalid, with no restart, because the key is read at each use; a token and a code of after it work. The rotation does
/// not seal a stored hash again.
#[tokio::test]
async fn a_master_key_rotation_makes_old_tokens_and_codes_invalid() {
    let built = Built::new().await;
    let scene = Scene::on(&built, built.auth().await).await;
    let key = Keys::of(scene.auth.auth());
    let old = (key.token_mac(PARTS), key.code_mac(PARTS));
    let token = scene.sign().await;
    let (id, code) = scene.issue().await;
    assert_eq!(scene.verify(&token).await.0, 200, "the positive control: before the rotation");

    scene.rotate_master_key().await;

    assert_ne!(key.token_mac(PARTS), old.0, "the token key of the same handle changed");
    assert_ne!(key.code_mac(PARTS), old.1, "the code key of the same handle changed");
    let master = scene.auth.auth().master();
    assert_eq!(
        key.token_mac(PARTS),
        master.mac_key(MacLabel::RouteToken).mac(PARTS),
        "the new token key is the sub-key of the new master key"
    );
    assert_eq!(
        key.code_mac(PARTS),
        master.mac_key(MacLabel::RouteCode).mac(PARTS),
        "the new code key is the sub-key of the new master key"
    );
    let (status, body) = scene.verify(&token).await;
    assert_eq!((status, body["error"]["code"].as_str()), (401, Some("invalid_token")), "the old token: {body}");
    let (status, body) = scene.redeem(&id, &code).await;
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("invalid_code")), "the old code: {body}");

    let new_token = scene.sign().await;
    let (new_id, new_code) = scene.issue().await;
    assert_eq!(scene.verify(&new_token).await, (200, json!({ "subject": "who" })), "a token of after the rotation");
    assert_eq!(scene.redeem(&new_id, &new_code).await, (200, json!({ "subject": "who" })), "a code of after the rotation");
}

/// K3 (ruling 23 after 1c): the first start makes no key file for tokens and codes. The master key of 1c is the only key
/// file of the data directory.
#[test]
fn no_server_code_key_file_is_made() {
    let app = common::example_copy();
    let data = tempfile::tempdir().unwrap();
    drop(common::start_app(app.path(), data.path()));
    assert!(data.path().join("secret.key").exists(), "the positive control: the master key file is made");
    assert!(!data.path().join("server-code.key").exists(), "no file of a key for tokens and codes");
    let names: Vec<_> =
        std::fs::read_dir(data.path()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|name| name.contains("code") && name.ends_with(".key")), "{names:?}");
}
