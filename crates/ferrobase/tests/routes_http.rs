//! The HTTP layer of routes (plan 3b, Task 13, a security task): the bearer and the caller, the status of each refusal,
//! the body limits and the chunks of a body, an answer that streams or is cut, the headers that the layer sets and the
//! ones that it drops, and `serve` before 1c.
//!
//! The server is the route router of `ferrobase::routes_http` on a real socket, over the pool of the fixture app
//! `tests/fixtures/routes` (the test caller maps `t-alice` to a user). The client is `reqwest`.
//!
//! Test rules: no sleep, no bound on elapsed time. A request waits for its answer; `HANG_GUARD` is a failure path only.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod common;

use std::future::{Future, IntoFuture};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase::routes_http::{CallerRefusal, RouteCaller, RouteService, RouteSettings, router};
use ferrobase_data::User;
use ferrobase_js::{JobSettings, PoolSettings, RouteIdentity, RouteScopes};
use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use reqwest::header::{AUTHORIZATION, HeaderMap};
use serde_json::{Value, json};
use server_code::{Built, start_built};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// Gives the user alice for `t-alice` (a session: no scopes), for `t-read` and `t-write` (an API token with one scope),
/// and refuses each other bearer.
struct TestCaller;

fn alice(scopes: Option<RouteScopes>) -> RouteIdentity {
    RouteIdentity { user: User { id: test_id("alice").into(), role: "member".into() }, scopes }
}

impl RouteCaller for TestCaller {
    fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        Box::pin(async move {
            match token {
                "t-alice" => Ok(alice(None)),
                "t-read" => Ok(alice(Some(RouteScopes { read: true, write: false }))),
                "t-write" => Ok(alice(Some(RouteScopes { read: false, write: true }))),
                _ => Err(CallerRefusal { code: "invalid_token", status: 401, message: "the token is not valid".to_string() }),
            }
        })
    }
}

/// A route router on a socket, over the pool of the fixture.
struct Served {
    built: Built,
    base: String,
    client: reqwest::Client,
}

fn pool_settings(route_calls: usize) -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 2, route_calls, after_calls: 4, ..PoolSettings::default() }
}

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

async fn serve_routes() -> Served {
    serve_with(pool_settings(4), |settings| settings).await
}

/// As `serve_routes`, with the pool `pool` and the settings that `edit` changes.
async fn serve_with(pool: PoolSettings, edit: impl FnOnce(RouteSettings) -> RouteSettings) -> Served {
    let jobs = JobSettings::for_pool(&pool);
    let built = start_built("routes", pool, jobs).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let current = built.pool.clone();
    let service = Arc::new(RouteService {
        pool: Box::new(move || Some(current.clone())),
        caller: Arc::new(TestCaller),
        settings: edit(RouteSettings::standard(Duration::from_secs(10))),
        origin: base.clone(),
    });
    let app = router(service).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(axum::serve(listener, app).into_future());
    Served { built, base, client: reqwest::Client::new() }
}

impl Served {
    fn url(&self, path: &str) -> String {
        format!("{}/api/app{path}", self.base)
    }

    /// The request of `method` at `path` with the bearer `token`.
    fn request(&self, method: reqwest::Method, path: &str, token: Option<&str>) -> reqwest::RequestBuilder {
        let request = self.client.request(method, self.url(path));
        match token {
            Some(token) => request.header(AUTHORIZATION, format!("Bearer {token}")),
            None => request,
        }
    }

    async fn get(&self, path: &str, token: Option<&str>) -> reqwest::Response {
        guard("a GET", self.request(reqwest::Method::GET, path, token).send()).await.unwrap()
    }

    /// The rows of the table `_kv`: the fixture routes write one at the start of a call.
    fn kv_rows(&self) -> i64 {
        self.built.server.database.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _kv", [], |row| row.get(0))).unwrap()
    }
}

/// The status, the header `name` and the JSON body of an answer.
async fn json_of(response: reqwest::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let text = guard("a body", response.text()).await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or_else(|error| panic!("the body {text:?} is not JSON: {error}")))
}

/// The code of the error body.
fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code in {body}"))
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// A body of `count` chunks of 64 KiB, with no `Content-Length`.
fn chunked(count: usize) -> reqwest::Body {
    let chunks = (0..count).map(|_| Ok::<_, io::Error>(Bytes::from(vec![7_u8; 64 * 1024])));
    reqwest::Body::wrap_stream(futures_util::stream::iter(chunks))
}

/// H1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_private_route_with_a_good_bearer_answers_and_with_none_is_401_with_www_authenticate() {
    let served = serve_routes().await;
    let (status, body) = json_of(served.get("/me", Some("t-alice")).await).await;
    assert_eq!((status, body), (200, json!({ "id": test_id("alice") })));
    let answer = served.get("/me", None).await;
    assert_eq!(header(answer.headers(), "www-authenticate"), Some("Bearer"));
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (401, "invalid_token"));
    for bad in ["t-nobody", ""] {
        let answer = served.request(reqwest::Method::GET, "/me", None).header(AUTHORIZATION, format!("Bearer {bad}")).send().await.unwrap();
        let (status, body) = json_of(answer).await;
        assert_eq!((status, code(&body)), (401, "invalid_token"), "{bad:?}");
    }
    let answer = served.request(reqwest::Method::GET, "/me", None).header(AUTHORIZATION, "Basic abc").send().await.unwrap();
    assert_eq!(json_of(answer).await.0, 401);
}

/// H2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_path_is_404_json_and_a_wrong_method_is_405_with_allow_and_api_paths_never_fall_back_to_the_site() {
    let served = serve_routes().await;
    let answer = served.get("/nothing", Some("t-alice")).await;
    assert_eq!(header(answer.headers(), "content-type"), Some("application/json"));
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (404, "not_found"));

    let answer = served.request(reqwest::Method::DELETE, "/notes", Some("t-alice")).send().await.unwrap();
    assert_eq!(header(answer.headers(), "allow"), Some("GET, HEAD, POST"));
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (405, "method_not_allowed"));
    let answer = served.request(reqwest::Method::OPTIONS, "/notes", Some("t-alice")).send().await.unwrap();
    assert_eq!(json_of(answer).await.0, 405);

    for path in ["/api/nothing", "/api", "/api/", "/api/deep/er/path"] {
        let answer = guard("a GET", served.client.get(format!("{}{path}", served.base)).send()).await.unwrap();
        assert_eq!(header(answer.headers(), "content-type"), Some("application/json"), "{path}");
        let (status, body) = json_of(answer).await;
        assert_eq!((status, code(&body)), (404, "not_found"), "{path}");
    }
    // A path that is no valid name: 400, not a match.
    let (status, body) = json_of(served.get("/files/a%2F..%2Fb", Some("t-alice")).await).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));
}

/// H3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_public_route_answers_with_no_bearer_and_refuses_a_bad_bearer_with_401() {
    let served = serve_routes().await;
    let (status, body) = json_of(served.get("/pub", None).await).await;
    assert_eq!((status, body), (200, json!({ "user": null })));
    let (status, body) = json_of(served.get("/pub", Some("t-alice")).await).await;
    assert_eq!((status, body["user"]["id"].clone()), (200, json!(test_id("alice"))));
    let (status, body) = json_of(served.get("/pub", Some("t-stale")).await).await;
    assert_eq!((status, code(&body)), (401, "invalid_token"));
}

/// H4.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn head_sends_the_head_of_get_with_no_body() {
    let served = serve_routes().await;
    let get = served.get("/plain", None).await;
    let get_type = header(get.headers(), "content-type").map(str::to_string);
    assert_eq!(guard("a body", get.text()).await.unwrap(), "plain");
    let head = guard("a HEAD", served.request(reqwest::Method::HEAD, "/plain", None).send()).await.unwrap();
    assert_eq!(head.status().as_u16(), 200);
    assert_eq!(header(head.headers(), "content-type").map(str::to_string), get_type);
    assert_eq!(header(head.headers(), "content-length"), Some("5"));
    assert!(guard("a body", head.bytes()).await.unwrap().is_empty());
}

/// H5: the declared length is refused before the call. The request has its head only, so no body byte can have been read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_content_length_over_the_limit_is_413_before_the_call() {
    let served = serve_routes().await;
    let addr = served.base.trim_start_matches("http://").to_string();
    let mut socket = tokio::net::TcpStream::connect(&addr).await.unwrap();
    let head = format!(
        "POST /api/app/upload HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer t-alice\r\nContent-Length: 2000000\r\nConnection: close\r\n\r\n"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    let mut answer = String::new();
    guard("the answer", socket.read_to_string(&mut answer)).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
    assert!(answer.contains("\"too_large\""), "{answer}");
    assert_eq!(served.kv_rows(), 0, "the route did not start");

    let twin = served.request(reqwest::Method::POST, "/upload", Some("t-alice")).body("0123456789").send().await.unwrap();
    assert_eq!(json_of(twin).await, (200, json!({ "bytes": 10 })));
    assert_eq!(served.kv_rows(), 1, "a body under the limit starts the route");
}

/// H6 (Review Focus 4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chunked_body_over_the_limit_is_413_and_a_stream_route_reads_past_it() {
    let served = serve_routes().await;
    let answer =
        guard("an upload", served.request(reqwest::Method::POST, "/upload", Some("t-alice")).body(chunked(24)).send()).await.unwrap();
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (413, "too_large"));

    let answer = guard("an upload", served.request(reqwest::Method::POST, "/stream-upload", Some("t-alice")).body(chunked(24)).send())
        .await
        .unwrap();
    assert_eq!(json_of(answer).await, (200, json!({ "bytes": 1_572_864 })));

    let (status, _) = json_of(served.get("/me", Some("t-alice")).await).await;
    assert_eq!(status, 200, "the server goes on");
}

/// H7: the client sends its body only after it read the first chunk, so the route cannot have ended when the chunk
/// arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streamed_download_arrives_in_chunks_before_the_route_ends() {
    let served = serve_routes().await;
    let (sender, mut receiver) = mpsc::channel::<Result<Bytes, io::Error>>(1);
    let upload = reqwest::Body::wrap_stream(futures_util::stream::poll_fn(move |context| receiver.poll_recv(context)));
    let mut answer = guard("the head", served.request(reqwest::Method::POST, "/gate", Some("t-alice")).body(upload).send()).await.unwrap();
    assert_eq!(answer.status().as_u16(), 200);
    assert_eq!(guard("a chunk", answer.chunk()).await.unwrap().unwrap(), "one");
    sender.send(Ok(Bytes::from_static(b"go"))).await.unwrap();
    drop(sender);
    assert_eq!(guard("a chunk", answer.chunk()).await.unwrap().unwrap(), "two");
    assert_eq!(guard("the end", answer.chunk()).await.unwrap(), None);
}

/// The ledger rule: a body that the route cut (`OutgoingBody` with an `Err`) cuts the HTTP answer, never a clean end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_the_route_cut_cuts_the_http_answer() {
    let served = serve_routes().await;
    let mut answer = served.get("/cut", None).await;
    assert_eq!(answer.status().as_u16(), 200);
    assert_eq!(guard("a chunk", answer.chunk()).await.unwrap().unwrap(), "partial");
    let end = guard("the end", answer.chunk()).await;
    assert!(end.is_err(), "a cut body is an error for the client, not a clean end: {end:?}");
}

/// H8.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nosniff_and_no_store_are_set_and_a_route_cache_control_is_kept() {
    let served = serve_routes().await;
    let plain = served.get("/plain", None).await;
    assert_eq!(header(plain.headers(), "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(plain.headers(), "cache-control"), Some("no-store"));
    let cached = served.get("/cached", None).await;
    assert_eq!(header(cached.headers(), "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(cached.headers(), "cache-control"), Some("max-age=60"));
    for path in ["/nothing", "/me"] {
        let answer = served.get(path, None).await;
        assert_eq!(header(answer.headers(), "x-content-type-options"), Some("nosniff"), "{path}");
        assert_eq!(header(answer.headers(), "cache-control"), Some("no-store"), "{path}");
    }
}

/// H9.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorization_and_cookie_do_not_reach_the_route() {
    let served = serve_routes().await;
    let answer = served
        .request(reqwest::Method::GET, "/headers", Some("t-alice"))
        .header("cookie", "session=secret")
        .header("x-test", "one")
        .send()
        .await
        .unwrap();
    let (status, seen) = json_of(answer).await;
    assert_eq!(status, 200);
    assert_eq!(seen["x-test"], "one");
    assert!(seen.get("authorization").is_none() && seen.get("cookie").is_none(), "{seen}");

    let answer =
        served.request(reqwest::Method::GET, "/headers", Some("t-alice")).header(AUTHORIZATION, "Bearer t-alice").send().await.unwrap();
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));
}

/// H10.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_cookie_of_the_auth_prefix_is_dropped() {
    let served = serve_routes().await;
    let answer = served.get("/cookies", None).await;
    let cookies: Vec<&str> = answer.headers().get_all("set-cookie").iter().filter_map(|value| value.to_str().ok()).collect();
    assert_eq!(cookies, ["session=ok"]);
}

/// N4: the query is no part of a parameter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_string_is_not_a_part_of_a_path_parameter() {
    let served = serve_routes().await;
    let (status, body) = json_of(served.get("/files/a?b", None).await).await;
    assert_eq!((status, body), (200, json!({ "rest": "a" })));
    let (status, body) = json_of(served.get("/files/dir/a?x=%2F..", None).await).await;
    assert_eq!((status, body), (200, json!({ "rest": "dir/a" })));
    // An encoded `?` is a part of the name.
    let (status, body) = json_of(served.get("/files/a%3Fb", None).await).await;
    assert_eq!((status, body), (200, json!({ "rest": "a?b" })));
}

/// Minor 2: an API token needs `read` for `GET` and `HEAD` and `write` for each other method, and a refused request
/// never starts the route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_without_the_scope_of_the_method_is_403_and_the_route_does_not_run() {
    let served = serve_routes().await;
    let post = |token: &'static str| served.request(reqwest::Method::POST, "/upload", Some(token)).body("0123").send();
    let (status, body) = json_of(post("t-read").await.unwrap()).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"));
    let (status, body) = json_of(served.get("/me", Some("t-write")).await).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"));
    let head = served.request(reqwest::Method::HEAD, "/me", Some("t-write")).send().await.unwrap();
    assert_eq!(head.status().as_u16(), 403);
    assert_eq!(served.kv_rows(), 0, "no refused request started its route");
    assert_eq!(json_of(served.get("/me", Some("t-read")).await).await.0, 200);
    assert_eq!(json_of(post("t-write").await.unwrap()).await, (200, json!({ "bytes": 4 })));
    assert_eq!(served.kv_rows(), 1);
}

/// Minor 6 at the HTTP level: a 503 has `Retry-After` and `retryAfter`. One route call at one time, a zero wait, and a
/// call that holds the only place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_server_answers_503_with_retry_after() {
    let served = serve_with(pool_settings(1), |mut settings| {
        settings.limits.wait = Duration::ZERO;
        settings
    })
    .await;
    // `/gate` holds its place until its body comes.
    let (sender, mut receiver) = mpsc::channel::<Result<Bytes, io::Error>>(1);
    let upload = reqwest::Body::wrap_stream(futures_util::stream::poll_fn(move |context| receiver.poll_recv(context)));
    let mut held = guard("the head", served.request(reqwest::Method::POST, "/gate", Some("t-alice")).body(upload).send()).await.unwrap();
    assert_eq!(guard("a chunk", held.chunk()).await.unwrap().unwrap(), "one");

    let answer = served.get("/me", Some("t-alice")).await;
    assert_eq!(header(answer.headers(), "retry-after"), Some("1"));
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (503, "server_busy"));
    assert_eq!(body["error"]["retryAfter"], 1);
    drop(sender);
}

/// H12 (`serve` before 1c): each bearer is refused, so a private route is 401, and a public route answers with no bearer.
#[test]
fn serve_answers_private_routes_with_401_until_1c() {
    let app = common::example_copy();
    let index = app.path().join("server/index.ts");
    let mut code = std::fs::read_to_string(&index).unwrap();
    code.push_str(
        "\nimport { routes } from 'ferrobase:server'\n\
         routes.get('/secret', async () => new Response('secret'))\n\
         routes.get('/open', async () => new Response('open'), { public: true })\n",
    );
    std::fs::write(&index, code).unwrap();
    let data = tempfile::tempdir().unwrap();
    let server = common::start_app(app.path(), data.path());
    let get = |path: &str, bearer: Option<&str>| {
        let request = ureq::get(&format!("{}/api/app{path}", server.url));
        let request = match bearer {
            Some(token) => request.set("Authorization", &format!("Bearer {token}")),
            None => request,
        };
        match request.call() {
            Ok(response) => (response.status(), response.into_string().unwrap()),
            Err(ureq::Error::Status(status, response)) => (status, response.into_string().unwrap()),
            Err(error) => panic!("GET {path}: {error}"),
        }
    };
    for bearer in [None, Some("t-alice"), Some("any")] {
        let (status, body) = get("/secret", bearer);
        assert_eq!(status, 401, "{bearer:?}");
        assert!(body.contains("invalid_token"), "{body}");
    }
    assert_eq!(get("/open", None), (200, "open".to_string()));
    assert_eq!(get("/open", Some("any")).0, 401, "a public route checks a bearer too");
    let (status, body) = get("/nothing", None);
    assert_eq!(status, 404);
    assert!(body.contains("not_found"), "{body}");
}
