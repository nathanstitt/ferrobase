//! The routes `/api/push/devices` (part 1e-7, Task 8, a security task): a user registers, lists and removes its own
//! devices; another user's row is `404`, as an unknown id is; an impersonation session may read only; an API token needs
//! the scope of the method; the body is bounded; no answer holds a token.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only. Each data directory is a 0700 tempdir of `TestAuth`.
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use ferrobase::push_http::{DEVICE_BODY_BYTES, PushRoutes, router};
use ferrobase::routes_http::AuthRouteCaller;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_auth::test_support::{SettingsPatch, TestAuth, TestUser};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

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

struct Scene {
    auth: TestAuth,
    base: String,
    client: reqwest::Client,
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
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let current = auth.auth().clone();
        let routes = PushRoutes {
            auth: Box::new(move || Some(current.clone())),
            caller: Arc::new(AuthRouteCaller::of(auth.auth())),
            clock: Arc::new(auth.clock().clone()),
            apns_topic: apns_topic.map(str::to_owned),
            plain_http: PlainHttpPeers::Any,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(Arc::new(routes)).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(axum::serve(listener, app).into_future());
        Scene { auth, base, client: reqwest::Client::builder().no_proxy().build().unwrap() }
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

/// H6: the scopes of an API token.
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
