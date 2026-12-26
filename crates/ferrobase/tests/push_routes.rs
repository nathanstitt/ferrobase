//! The routes `/api/push/devices` (part 1e-7, Task 8, a security task): a user registers, lists and removes its own
//! devices; another user's row is `404`, as an unknown id is; an impersonation session may read only; an API token needs
//! the scope of the method; the body is bounded; no answer holds a token.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only. Each data directory is a 0700 tempdir of `TestAuth`.
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use bytes::Bytes;
use ferrobase::push_http::{DEVICE_BODY_BYTES, PushRoutes, router};
use ferrobase::routes_http::AuthRouteCaller;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_auth::test_support::{SettingsPatch, TestAuth, TestUser};
use ferrobase_data::Clock;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tower::ServiceExt as _;

/// The iOS token of the tests: 64 lower-case hex characters. No answer may hold it.
fn token() -> String {
    "ab".repeat(32)
}

async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// The clock of the routes: the clock of the auth service that tells the length of each wait it is given, so that a test
/// moves the clock only after the route waits for its body (an event, never a poll or a sleep).
struct WatchedClock {
    inner: ferrobase_sync::test_support::TestClock,
    waits: mpsc::UnboundedSender<i64>,
}

impl Clock for WatchedClock {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        // The receiver is gone only when the scene is dropped.
        let _ = self.waits.send(at_ms - self.inner.now_ms());
        self.inner.sleep_until(at_ms)
    }
}

/// The wait of the route for the body of a registration: 30 s.
const BODY_WAIT_MS: i64 = 30_000;

struct Scene {
    auth: TestAuth,
    base: String,
    client: reqwest::Client,
    /// The same routes, for a request that a test sends with its own peer address or body.
    router: Router,
    waits: tokio::sync::Mutex<mpsc::UnboundedReceiver<i64>>,
}

/// A registration that waits for the rest of its body.
struct HeldBody {
    sender: mpsc::Sender<Result<Bytes, std::io::Error>>,
    answer: tokio::task::JoinHandle<(u16, Value)>,
}

impl HeldBody {
    /// Sends `rest`, ends the body, and gives the answer.
    async fn finish(self, rest: &'static [u8]) -> (u16, Value) {
        self.sender.send(Ok(Bytes::from_static(rest))).await.unwrap();
        drop(self.sender);
        guard("the held registration", self.answer).await.unwrap()
    }

    /// Gives the answer of a registration that the route ended by itself.
    async fn answer(self) -> (u16, Value) {
        guard("the held registration", self.answer).await.unwrap()
    }
}

/// What an answer was: the status, the JSON (`Null` for no body), and the raw text.
struct Answer {
    status: u16,
    json: Value,
    text: String,
}

impl Answer {
    fn code(&self) -> &str {
        self.json["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {}", self.text))
    }
}

impl Scene {
    async fn start(apns_topic: Option<&str>) -> Scene {
        Scene::start_with(apns_topic, PlainHttpPeers::loopback_only()).await
    }

    async fn start_with(apns_topic: Option<&str>, plain_http: PlainHttpPeers) -> Scene {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let current = auth.auth().clone();
        let (waits_in, waits) = mpsc::unbounded_channel();
        let routes = PushRoutes {
            auth: Box::new(move || Some(current.clone())),
            caller: Arc::new(AuthRouteCaller::of(auth.auth())),
            clock: Arc::new(WatchedClock { inner: auth.clock().clone(), waits: waits_in }),
            apns_topic: apns_topic.map(str::to_owned),
            plain_http,
            next_request: std::sync::atomic::AtomicU64::new(1),
        };
        let router = router(Arc::new(routes));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router.clone().into_make_service_with_connect_info::<SocketAddr>();
        ferrobase_log::spawn(axum::serve(listener, app).into_future());
        Scene {
            auth,
            base,
            client: ferrobase_client_tls::builder().unwrap().no_proxy().build().unwrap(),
            router,
            waits: tokio::sync::Mutex::new(waits),
        }
    }

    /// One request through the router with the peer address `peer`: the status and the JSON answer.
    async fn send_from(&self, peer: &str, request: Request<Body>) -> (u16, Value) {
        let mut request = request;
        request.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let response = guard("a request", self.router.clone().oneshot(request)).await.unwrap();
        let status = response.status().as_u16();
        let bytes = guard("a body", axum::body::to_bytes(response.into_body(), usize::MAX)).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// A registration whose body is a channel that the test fills; returns when the route waits for the body.
    async fn hold_body(&self, bearer: &str, first: &'static [u8]) -> HeldBody {
        let (sender, chunks) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
        let stream = futures_util::stream::unfold(chunks, |mut chunks| async move { chunks.recv().await.map(|item| (item, chunks)) });
        let request = Request::builder()
            .method("POST")
            .uri("/api/push/devices")
            .header("authorization", format!("Bearer {bearer}"))
            .header("content-type", "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
        let mut waits = self.waits.lock().await;
        while waits.try_recv().is_ok() {}
        let router = self.router.clone();
        let answer = ferrobase_log::spawn(async move {
            let mut request = request;
            request.extensions_mut().insert(ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
            let response = router.oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        });
        sender.send(Ok(Bytes::from_static(first))).await.unwrap();
        loop {
            let wait = guard("the wait of the route for the body", waits.recv()).await.expect("the clock lives");
            if wait == BODY_WAIT_MS {
                break;
            }
        }
        HeldBody { sender, answer }
    }

    async fn member(&self) -> (TestUser, String) {
        let user = self.auth.make_user("member").await;
        let access = self.auth.sign_in(&user).await.access_token;
        (user, access)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        bearer: Option<&str>,
        content_type: Option<&str>,
        body: Option<String>,
    ) -> Answer {
        let mut request = self.client.request(method, format!("{}{path}", self.base));
        if let Some(bearer) = bearer {
            request = request.header("authorization", format!("Bearer {bearer}"));
        }
        if let Some(content_type) = content_type {
            request = request.header("content-type", content_type);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = guard("a request", request.send()).await.unwrap();
        let status = response.status().as_u16();
        let text = guard("an answer", response.text()).await.unwrap();
        Answer { status, json: serde_json::from_str(&text).unwrap_or(Value::Null), text }
    }

    async fn post(&self, bearer: Option<&str>, content_type: Option<&str>, body: String) -> Answer {
        self.send(reqwest::Method::POST, "/api/push/devices", bearer, content_type, Some(body)).await
    }

    async fn register_body(&self, bearer: &str, body: String) -> Answer {
        self.send(reqwest::Method::POST, "/api/push/devices", Some(bearer), Some("application/json"), Some(body)).await
    }

    async fn register(&self, bearer: &str, token: &str) -> Answer {
        self.register_body(bearer, device(token)).await
    }

    async fn list(&self, bearer: &str) -> Answer {
        self.send(reqwest::Method::GET, "/api/push/devices", Some(bearer), None, None).await
    }

    async fn remove(&self, bearer: &str, id: &str) -> Answer {
        self.send(reqwest::Method::DELETE, &format!("/api/push/devices/{id}"), Some(bearer), None, None).await
    }

    /// The ids of the devices that `bearer` lists.
    async fn ids(&self, bearer: &str) -> Vec<String> {
        let answer = self.list(bearer).await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        answer.json["devices"].as_array().unwrap().iter().map(|device| device["id"].as_str().unwrap().to_string()).collect()
    }
}

fn device(token: &str) -> String {
    json!({ "platform": "ios", "token": token, "bundle": "org.example.app", "environment": "sandbox" }).to_string()
}

/// H1: register, list, remove, and no token in an answer.
#[tokio::test]
async fn register_list_remove() {
    let scene = Scene::start(None).await;
    let (_, a) = scene.member().await;
    let made = scene.register(&a, &token()).await;
    assert_eq!(made.status, 200, "{}", made.text);
    let view = &made.json["device"];
    assert_eq!(
        (view["platform"].as_str(), view["bundle"].as_str(), view["environment"].as_str()),
        (Some("ios"), Some("org.example.app"), Some("sandbox"))
    );
    let id = view["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 26);
    assert!(!made.text.contains("abab"), "no token in the answer of a registration: {}", made.text);
    assert!(view.as_object().unwrap().keys().all(|key| key != "token" && key != "user"), "{view}");

    let listed = scene.list(&a).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    assert_eq!(listed.json["devices"].as_array().unwrap().len(), 1);
    assert_eq!(listed.json["devices"][0]["id"], json!(id));
    assert!(!listed.text.contains("abab"), "no token in the list: {}", listed.text);

    let removed = scene.remove(&a, &id).await;
    assert_eq!((removed.status, removed.text.as_str()), (204, ""));
    let after = scene.list(&a).await;
    assert_eq!((after.status, after.json["devices"].clone()), (200, json!([])));
}

/// H2: a user removes its own rows only; "not yours" and "none" are one answer.
#[tokio::test]
async fn own_only() {
    let scene = Scene::start(None).await;
    let ((_, a), (_, b)) = (scene.member().await, scene.member().await);
    let id = scene.register(&a, &token()).await.json["device"]["id"].as_str().unwrap().to_string();

    let not_yours = scene.remove(&b, &id).await;
    assert_eq!((not_yours.status, not_yours.code()), (404, "not_found"));
    assert_eq!(scene.ids(&a).await, vec![id.clone()], "the row of A stays");
    // The same answer for an id that is no id, an id of the right form that no row has, and the id of another user.
    let short = scene.remove(&b, "abc").await;
    let unknown = scene.remove(&b, "01ARZ3NDEKTSV4RRFFQ69G5FAV").await;
    for other in [&short, &unknown] {
        assert_eq!((other.status, other.code()), (404, "not_found"));
        assert_eq!(other.json, not_yours.json, "one answer for every case of not found");
    }
    assert!(scene.ids(&b).await.is_empty(), "B does not see the row of A");
    // The twin: the owner removes the row.
    assert_eq!(scene.remove(&a, &id).await.status, 204);
    assert!(scene.ids(&a).await.is_empty());
}

/// H3: a token that another user registers moves with a new id.
#[tokio::test]
async fn the_token_moves() {
    let scene = Scene::start(None).await;
    let ((_, a), (_, b)) = (scene.member().await, scene.member().await);
    let old = scene.register(&a, &token()).await.json["device"]["id"].as_str().unwrap().to_string();
    let new = scene.register(&b, &token()).await;
    assert_eq!(new.status, 200, "{}", new.text);
    let new = new.json["device"]["id"].as_str().unwrap().to_string();
    assert_ne!(new, old);
    assert!(scene.ids(&a).await.is_empty());
    assert_eq!(scene.ids(&b).await, vec![new]);
    let gone = scene.remove(&a, &old).await;
    assert_eq!((gone.status, gone.code()), (404, "not_found"));
    let theirs = scene.remove(&b, &old).await;
    assert_eq!((theirs.status, theirs.code()), (404, "not_found"), "the old id names no row of B");
}

/// H4: the bad requests.
#[tokio::test]
async fn bad_requests() {
    let scene = Scene::start(None).await;
    let (_, a) = scene.member().await;

    let none = scene.post(None, Some("application/json"), device(&token())).await;
    assert_eq!((none.status, none.code()), (401, "invalid_token"));
    let get_none = scene.send(reqwest::Method::GET, "/api/push/devices", None, None, None).await;
    assert_eq!((get_none.status, get_none.code()), (401, "invalid_token"));
    let delete_none = scene.send(reqwest::Method::DELETE, "/api/push/devices/01ARZ3NDEKTSV4RRFFQ69G5FAV", None, None, None).await;
    assert_eq!((delete_none.status, delete_none.code()), (401, "invalid_token"));

    let plain = scene.post(Some(&a), Some("text/plain"), device(&token())).await;
    assert_eq!((plain.status, plain.code()), (400, "invalid_request"));
    let no_type = scene.post(Some(&a), None, device(&token())).await;
    assert_eq!((no_type.status, no_type.code()), (400, "invalid_request"));
    // The media type is exactly `application/json`, not a prefix of the text.
    for wrong in ["application/jsonx", "application/json-seq", "application/jsonx; charset=utf-8"] {
        let answer = scene.post(Some(&a), Some(wrong), device(&token())).await;
        assert_eq!((answer.status, answer.code()), (400, "invalid_request"), "{wrong}");
    }
    let upper = scene.post(Some(&a), Some("Application/JSON;charset=utf-8"), device(&token())).await;
    assert_eq!(upper.status, 200, "the media type has no case: {}", upper.text);
    // The twin: a content type with a parameter is JSON.
    let charset = scene.post(Some(&a), Some("application/json; charset=utf-8"), device(&token())).await;
    assert_eq!(charset.status, 200, "{}", charset.text);

    // The body limit: 4 097 bytes are refused, exactly 4 096 are read.
    let base = device(&"cd".repeat(32));
    let padded = |total: usize| format!("{base}{}", " ".repeat(total - base.len()));
    let big = scene.post(Some(&a), Some("application/json"), padded(DEVICE_BODY_BYTES + 1)).await;
    assert_eq!((big.status, big.code()), (400, "invalid_request"));
    let fits = scene.post(Some(&a), Some("application/json"), padded(DEVICE_BODY_BYTES)).await;
    assert_eq!(fits.status, 200, "{}", fits.text);
    // A body with no declared length is bounded too (a chunked body of 4 097 bytes).
    let chunk =
        |size: usize| reqwest::Body::wrap_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from(padded(size)))]));
    let send_chunked = |size: usize| {
        scene
            .client
            .post(format!("{}/api/push/devices", scene.base))
            .header("authorization", format!("Bearer {a}"))
            .header("content-type", "application/json")
            .body(chunk(size))
            .send()
    };
    let response = guard("a chunked request", send_chunked(DEVICE_BODY_BYTES + 1)).await.unwrap();
    assert_eq!(response.status().as_u16(), 400, "a chunked body over the limit");
    let response = guard("a chunked request", send_chunked(DEVICE_BODY_BYTES)).await.unwrap();
    assert_eq!(response.status().as_u16(), 200, "a chunked body at the limit");

    // A member that the body does not have, a body that is no JSON, a bad platform.
    let with_user = json!({ "platform": "ios", "token": token(), "bundle": "org.example.app", "environment": "sandbox", "user": "x" });
    let extra = scene.post(Some(&a), Some("application/json"), with_user.to_string()).await;
    assert_eq!((extra.status, extra.code()), (400, "invalid_request"));
    let broken = scene.post(Some(&a), Some("application/json"), "{".to_string()).await;
    assert_eq!((broken.status, broken.code()), (400, "invalid_request"));
    let platform = scene
        .post(
            Some(&a),
            Some("application/json"),
            json!({ "platform": "web", "token": token(), "bundle": "org.example.app", "environment": "sandbox" }).to_string(),
        )
        .await;
    assert_eq!((platform.status, platform.code()), (400, "invalid_request"));
    assert!(platform.json["error"]["message"].as_str().unwrap().contains("platform"), "{}", platform.text);
    for answer in [&none, &plain, &big, &extra, &broken, &platform] {
        assert!(!answer.text.contains("abab") && !answer.text.contains("cdcd"), "no token in an answer: {}", answer.text);
    }
}

/// H5: an impersonation session may read, and may not write.
#[tokio::test]
async fn impersonation_may_read_only() {
    let scene = Scene::start(None).await;
    let a = scene.auth.make_user("member").await;
    let admin = scene.auth.make_superuser().await;
    let own = scene.auth.sign_in(&a).await.access_token;
    let id = scene.register(&own, &token()).await.json["device"]["id"].as_str().unwrap().to_string();
    let acting = scene.auth.impersonation_session(&a, &admin).await.access_token;

    let read = scene.list(&acting).await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert_eq!(read.json["devices"][0]["id"], json!(id));
    let write = scene.register(&acting, &"cd".repeat(32)).await;
    assert_eq!((write.status, write.code()), (403, "not_allowed"));
    let delete = scene.remove(&acting, &id).await;
    assert_eq!((delete.status, delete.code()), (403, "not_allowed"));
    assert_eq!(scene.ids(&own).await, vec![id], "the rows of A are as before");
    // The twin: the owner session writes.
    assert_eq!(scene.register(&own, &"cd".repeat(32)).await.status, 200);
}

/// A package session may not list, register or remove a push device (the package-sessions rulings of 2026-12-23): a demo
/// user is shared, so each visitor's device would take the pushes of the others, and a list would show their devices.
#[tokio::test]
async fn a_package_session_cannot_use_push_devices() {
    let scene = Scene::start(None).await;
    let a = scene.auth.make_user("member").await;
    let own = scene.auth.sign_in(&a).await.access_token;
    let id = scene.register(&own, &token()).await.json["device"]["id"].as_str().unwrap().to_string();
    let package = scene.auth.package_session(&a, "demo", "a visit", ferrobase_auth::package_sessions::Proof::Demo).await.access_token;

    let read = scene.list(&package).await;
    assert_eq!((read.status, read.code()), (403, "not_allowed"), "{}", read.text);
    let write = scene.register(&package, &"cd".repeat(32)).await;
    assert_eq!((write.status, write.code()), (403, "not_allowed"), "{}", write.text);
    let delete = scene.remove(&package, &id).await;
    assert_eq!((delete.status, delete.code()), (403, "not_allowed"), "{}", delete.text);
    assert_eq!(scene.ids(&own).await, vec![id], "the rows of A are as before");
    // The twin: the user's own session writes.
    assert_eq!(scene.register(&own, &"cd".repeat(32)).await.status, 200);
}

/// A device that the route registers is bound to the session, or to the API token, of the request: it goes when that
/// one ends, and the device of another session stays.
#[tokio::test]
async fn a_device_of_the_route_ends_with_its_session_or_token() {
    let scene = Scene::start(None).await;
    let a = scene.auth.make_user("member").await;
    let kept = scene.auth.sign_in(&a).await.access_token;
    let ended = scene.auth.sign_in(&a).await.access_token;
    let script = scene.auth.api_token(&a, &["read", "write"]).await;
    let id_of = |answer: Answer| answer.json["device"]["id"].as_str().unwrap().to_string();
    let of_kept = id_of(scene.register(&kept, &token()).await);
    scene.register(&ended, &"cd".repeat(32)).await;
    let of_script = id_of(scene.register(&script, &"ef".repeat(32)).await);

    let out = scene.auth.http().with_bearer(&ended).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let left: std::collections::BTreeSet<String> = scene.ids(&kept).await.into_iter().collect();
    assert_eq!(left, std::collections::BTreeSet::from([of_kept.clone(), of_script]));

    let listed = scene.auth.http().with_bearer(&kept).get("/api/auth/tokens").await.json();
    let token_id = listed["tokens"][0]["id"].as_str().expect("the token id");
    let path = format!("/api/auth/tokens/{token_id}");
    let revoke = scene.auth.http().with_bearer(&kept).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    assert_eq!(revoke.status, 204, "{revoke:?}");
    assert_eq!(scene.ids(&kept).await, vec![of_kept]);
}

/// H6: the scopes of an API token. Register answers the stored row, so it needs `read` and `write`; list needs `read`;
/// remove needs `write` (fix H ruling R6).
#[tokio::test]
async fn api_token_scopes() {
    let scene = Scene::start(None).await;
    let a = scene.auth.make_user("member").await;
    let read = scene.auth.api_token(&a, &["read"]).await;
    let write = scene.auth.api_token(&a, &["read", "write"]).await;
    assert_eq!(scene.list(&read).await.status, 200);
    let refused = scene.register(&read, &token()).await;
    assert_eq!((refused.status, refused.code()), (403, "insufficient_scope"));
    assert!(scene.ids(&read).await.is_empty(), "the refused call wrote nothing");
    let made = scene.register(&write, &token()).await;
    assert_eq!(made.status, 200, "{}", made.text);
    let id = made.json["device"]["id"].as_str().unwrap().to_string();
    let refused = scene.remove(&read, &id).await;
    assert_eq!((refused.status, refused.code()), (403, "insufficient_scope"));
    assert_eq!(scene.ids(&read).await, vec![id.clone()]);
    assert_eq!(scene.remove(&write, &id).await.status, 204);

    let write_only = scene.auth.api_token(&a, &["write"]).await;
    let refused = scene.register(&write_only, &token()).await;
    assert_eq!((refused.status, refused.code()), (403, "insufficient_scope"), "{}", refused.text);
    assert!(scene.ids(&read).await.is_empty(), "the refused register wrote nothing");
    let refused = scene.list(&write_only).await;
    assert_eq!((refused.status, refused.code()), (403, "insufficient_scope"), "{}", refused.text);
    // The twin of the write-only path: a remove answers no data, so `write` is enough.
    let made = scene.register(&write, &token()).await;
    assert_eq!(made.status, 200, "{}", made.text);
    let id = made.json["device"]["id"].as_str().unwrap().to_string();
    assert_eq!(scene.remove(&write_only, &id).await.status, 204);
    assert!(scene.ids(&read).await.is_empty(), "the remove of a write-only token passes");
}

fn request(method: &str, path: &str, bearer: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {bearer}"))
        .header("content-type", "application/json")
        .body(body)
        .unwrap()
}

/// A bearer over plain HTTP from a peer that the rule refuses is `403 insecure_transport` before the token is read, for
/// each method (the model is U12 of the file routes). The twin: a loopback peer passes.
#[tokio::test]
async fn a_bearer_over_plain_http_from_a_refused_peer() {
    let scene = Scene::start_with(None, PlainHttpPeers::LoopbackAndProxies(vec!["198.51.100.0/24".parse().unwrap()])).await;
    let (_, a) = scene.member().await;
    let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    for (method, path) in
        [("POST", "/api/push/devices".to_string()), ("GET", "/api/push/devices".to_string()), ("DELETE", format!("/api/push/devices/{id}"))]
    {
        for bearer in [a.as_str(), "not-a-token"] {
            let (status, body) = scene.send_from("192.0.2.1:5000", request(method, &path, bearer, Body::from(device(&token())))).await;
            assert_eq!((status, body["error"]["code"].as_str()), (403, Some("insecure_transport")), "{method}: {body}");
        }
    }
    assert!(scene.ids(&a).await.is_empty(), "a refused request wrote nothing");
    let (status, body) = scene.send_from("127.0.0.1:5000", request("POST", "/api/push/devices", &a, Body::from(device(&token())))).await;
    assert_eq!(status, 200, "the twin: {body}");
    let (status, body) = scene.send_from("198.51.100.7:5000", request("GET", "/api/push/devices", &a, Body::empty())).await;
    assert_eq!(status, 200, "a trusted proxy peer: {body}");
}

/// The routes that `serve` builds (`serve_router`) take the rule of plain HTTP of `serve`: loopback and `http.trustedProxy`.
/// A peer that is neither gets `403 insecure_transport`; a loopback peer and a trusted proxy pass. A router that took any
/// peer would pass the first request.
#[tokio::test]
async fn the_routes_of_serve_take_the_rule_of_serve() {
    let auth = TestAuth::start(SettingsPatch::default().set("http.trustedProxy", "198.51.100.0/24")).await;
    let access = auth.sign_in(&auth.make_user("member").await).await.access_token;
    let router = ferrobase::push_http::serve_router(auth.auth(), Arc::new(auth.clock().clone()), None);
    let send_from = |peer: &'static str| {
        let router = router.clone();
        let access = access.clone();
        async move {
            let mut request = request("GET", "/api/push/devices", &access, Body::empty());
            request.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
            let response = guard("a request", router.oneshot(request)).await.unwrap();
            let status = response.status().as_u16();
            let bytes = guard("a body", axum::body::to_bytes(response.into_body(), usize::MAX)).await.unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        }
    };
    let (status, body) = send_from("192.0.2.9:5000").await;
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("insecure_transport")), "{body}");
    assert_eq!(send_from("127.0.0.1:5000").await.0, 200, "a loopback peer");
    assert_eq!(send_from("198.51.100.7:5000").await.0, 200, "a trusted proxy");
}

/// The body of a registration is read within 30 s of the clock: a body that stops is `408 request_timeout` (the model is
/// `a_body_that_stops_ends_after_the_wait` of the sign route). The twin: the clock at 29 s ends nothing, and the body that
/// then comes is read.
#[tokio::test]
async fn a_body_that_stops_ends_after_the_wait() {
    let scene = Scene::start(None).await;
    let (_, a) = scene.member().await;
    let head: &'static [u8] = br#"{"platform":"android","token":"tok-held","#;
    let rest: &'static [u8] = br#""bundle":"org.example.app","environment":"production"}"#;
    let held = scene.hold_body(&a, head).await;
    scene.auth.clock().advance(std::time::Duration::from_millis(29_000));
    let (status, body) = held.finish(rest).await;
    assert_eq!(status, 200, "the body came before the wait ended: {body}");

    let held = scene.hold_body(&a, head).await;
    scene.auth.clock().advance(std::time::Duration::from_millis(30_000));
    let (status, body) = held.answer().await;
    assert_eq!((status, body["error"]["code"].as_str()), (408, Some("request_timeout")), "{body}");
    assert_eq!(scene.ids(&a).await.len(), 1, "the late body made no row");
}

/// A fault of the database is `500 server_error` with a request id, and one log line has the same id, the route and the
/// cause (the database text, no value). The twin: the same request works while the table is there.
#[tokio::test]
async fn a_storage_fault_is_500_with_a_request_id_and_one_log_line() {
    ferrobase_testlog::keep_call_sites_open();
    let scene = Scene::start(None).await;
    let (_, a) = scene.member().await;
    let list = || request("GET", "/api/push/devices", &a, Body::empty());
    let (status, body) = scene.send_from("127.0.0.1:5000", list()).await;
    assert_eq!(status, 200, "the twin: {body}");

    scene
        .auth
        .database()
        .system_write(Vec::new(), |tx| {
            tx.execute("DROP TABLE _push_devices", [])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the table is dropped");
    let (captured, (status, body)) = ferrobase_testlog::capture_async(scene.send_from("127.0.0.1:5000", list())).await;
    assert_eq!((status, body["error"]["code"].as_str()), (500, Some("server_error")), "{body}");
    let id = body["error"]["requestId"].as_str().unwrap_or_else(|| panic!("no requestId in {body}"));
    assert!(id.starts_with("push-"), "{id}");
    assert!(!body.to_string().contains("_push_devices"), "no table name in the answer: {body}");
    let lines = captured.events_named("a push device request failed");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].field("request"), Some(id));
    assert_eq!(lines[0].field("route"), Some("push"));
    let cause = lines[0].field("cause").unwrap_or_default();
    assert!(cause.contains("no such table"), "the cause is kept: {cause}");
}

/// H7: the topic of an iOS registration.
#[tokio::test]
async fn the_topic_check() {
    let scene = Scene::start(Some("org.example.app")).await;
    let (_, a) = scene.member().await;
    let other = json!({ "platform": "ios", "token": token(), "bundle": "org.other", "environment": "production" }).to_string();
    let refused = scene.register_body(&a, other).await;
    assert_eq!((refused.status, refused.code()), (400, "invalid_request"));
    assert!(refused.json["error"]["message"].as_str().unwrap().contains("bundle"), "{}", refused.text);
    let android = json!({ "platform": "android", "token": "tok-1", "bundle": "org.other", "environment": "production" }).to_string();
    assert_eq!(scene.register_body(&a, android).await.status, 200);
    // The twin: the topic itself passes.
    assert_eq!(scene.register(&a, &token()).await.status, 200);
}
