//! The HTTP layer of routes (plan 3b, Task 13, a security task): the bearer and the caller, the status of each refusal,
//! the body limits and the chunks of a body, an answer that streams or is cut, the headers that the layer sets and the
//! ones that it drops, and `serve` before 1c.
//!
//! The server is the route router of `ferrobase::routes_http` on a real socket, over the pool of the fixture app
//! `tests/fixtures/routes` (the test caller maps `t-alice` to a user). The client is `reqwest`.
//!
//! Test rules: no sleep, no bound on elapsed time. A request waits for its answer; `HANG_GUARD` is a failure path only.
use crate::server_code;

use crate::common;

use std::future::{Future, IntoFuture};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase::routes_http::{CallerRefusal, RouteCaller, RouteService, RouteSettings, router};
use ferrobase_js::{JobSettings, PoolSettings, RouteIdentity, RouteScopes};
use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use reqwest::header::{AUTHORIZATION, HeaderMap};
use serde_json::{Value, json};
use server_code::{Built, start_built};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// Gives the user alice for `t-alice` (a session: no scopes), for `t-read` and `t-write` (an API token with one scope),
/// for `t-both` (an API token with `read` and `write`), and refuses each other bearer.
struct TestCaller;

fn alice(scopes: Option<RouteScopes>) -> RouteIdentity {
    RouteIdentity { user: ferrobase_data::test_user(test_id("alice"), "member"), scopes, mark: None, session: None, recheck: None }
}

impl RouteCaller for TestCaller {
    fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        Box::pin(async move {
            match token {
                "t-alice" => Ok(alice(None)),
                "t-read" => Ok(alice(Some(RouteScopes { read: true, write: false }))),
                "t-write" => Ok(alice(Some(RouteScopes { read: false, write: true }))),
                "t-both" => Ok(alice(Some(RouteScopes { read: true, write: true }))),
                _ => Err(CallerRefusal {
                    code: "invalid_token",
                    status: 401,
                    message: "the token is not valid".to_string(),
                    retry_after: None,
                }),
            }
        })
    }
}

/// A route router on a socket, over the pool of the fixture.
struct Served {
    built: Built,
    base: String,
    addr: SocketAddr,
    service: Arc<RouteService>,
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
    let addr = listener.local_addr().unwrap();
    let service = Arc::new(RouteService::new(
        Box::new(move || Some(current.clone())),
        Arc::new(TestCaller),
        edit(RouteSettings::standard(Duration::from_secs(10))),
        base.clone(),
        built.clock.clone(),
    ));
    let app = router(service.clone()).into_make_service_with_connect_info::<SocketAddr>();
    ferrobase_log::spawn(axum::serve(ferrobase_sync::server::listener(listener), app).into_future());
    Served { built, base, addr, service, client: ferrobase_client_tls::builder().unwrap().build().unwrap() }
}

impl Served {
    fn url(&self, path: &str) -> String {
        format!("{}/api/notes{path}", self.base)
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
        "POST /api/notes/upload HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer t-alice\r\nContent-Length: 2000000\r\nConnection: close\r\n\r\n"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    // The server reads the rest of a refused body for a while before it closes (so that the client gets the answer, not a
    // reset), and this client sends none: it reads the answer as far as the body, not to the end of the connection.
    let mut answer = String::new();
    guard("the answer", async {
        let mut buffer = [0_u8; 1024];
        while !answer.contains("\"too_large\"") {
            let read = socket.read(&mut buffer).await.unwrap();
            assert!(read > 0, "the connection closed before the answer: {answer:?}");
            answer.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
    })
    .await;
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

/// TinyCld G87: a header value is bytes, and a route reads each byte as one character (U+0000 to U+00FF, as the Fetch
/// standard does), also a byte that is no part of UTF-8. A header that the route sets with such characters goes out as
/// the same bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_header_value_is_read_one_byte_for_each_character_and_goes_back_as_the_same_bytes() {
    let served = serve_routes().await;
    let wide = "中".as_bytes();
    let answer = served
        .request(reqwest::Method::GET, "/headers", None)
        .header("user-agent", reqwest::header::HeaderValue::from_bytes(b"caf\xE9").unwrap())
        .header("x-wide", reqwest::header::HeaderValue::from_bytes(wide).unwrap())
        .send()
        .await
        .unwrap();
    let (status, seen) = json_of(answer).await;
    assert_eq!(status, 200, "{seen}");
    assert_eq!(seen["user-agent"], "caf\u{e9}");
    assert_eq!(seen["x-wide"], "\u{e4}\u{b8}\u{ad}");

    for sent in [&b"caf\xE9"[..], wide] {
        let answer = served
            .request(reqwest::Method::GET, "/echo", None)
            .header("x-test", reqwest::header::HeaderValue::from_bytes(sent).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status().as_u16(), 200);
        assert_eq!(answer.headers().get("x-echo").map(reqwest::header::HeaderValue::as_bytes), Some(sent));
    }
}

/// A header value with NUL, CR or LF is still refused before a route runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_header_value_with_nul_or_a_bare_line_end_is_refused() {
    let served = serve_routes().await;
    for bad in [&b"a\0b"[..], b"a\rb", b"a\nb"] {
        let mut socket = served.connect().await;
        let mut head = b"GET /api/notes/headers HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Test: ".to_vec();
        head.extend_from_slice(bad);
        head.extend_from_slice(b"\r\n\r\n");
        socket.write_all(&head).await.unwrap();
        let answer = guard("the answer", Served::read_to_close(socket)).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 400"), "{bad:?}: {answer}");
    }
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

impl Served {
    /// The status and the JSON body of `GET path`, sent as raw bytes: `reqwest` removes the dot segments of a URL before it
    /// sends it.
    async fn raw_get(&self, path: &str) -> (u16, Value) {
        let mut socket = self.connect().await;
        socket.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let answer = guard("the answer", Self::read_to_close(socket)).await.unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or_else(|| panic!("{path}: no head in {answer:?}"));
        let status = head.split(' ').nth(1).and_then(|status| status.parse().ok()).unwrap_or_else(|| panic!("{path}: {head}"));
        (status, serde_json::from_str(body).unwrap_or_else(|error| panic!("{path}: the body {body:?} is not JSON: {error}")))
    }
}

/// Fix round 1 of Task 1b of dav-2: the path below `/api/<package>` has no dot segment when the route sees it, and a path
/// that climbs above `/api/<package>` is the 404 JSON of a package that is not installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dot_segments_below_a_package_are_removed_before_the_route() {
    let served = serve_routes().await;
    for (path, rest) in [
        ("/api/notes/files/a/../b", "b"),
        ("/api/notes/files/./b", "b"),
        ("/api/notes/a/../files/x", "x"),
        ("/api/notes/files/%2e%2E/files/y?q=1", "y"),
        ("/api/notes/files/c", "c"),
    ] {
        assert_eq!(served.raw_get(path).await, (200, json!({ "rest": rest })), "{path}");
    }
    let unknown = served.raw_get("/api/nopackage/x").await;
    assert_eq!((unknown.0, code(&unknown.1)), (404, "not_found"));
    for path in ["/api/notes/../x", "/api/notes/files/../../x", "/api/notes/%2e%2e/files/x", "/api/notes/.."] {
        assert_eq!(served.raw_get(path).await, unknown, "{path}");
    }
}

/// Minor 2 and fix H ruling R4: an API token needs `read` for each route (its answer carries data), and also `write` for
/// a method that is not `GET` or `HEAD`; a refused request never starts the route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_without_both_scopes_of_the_method_is_403_and_the_route_does_not_run() {
    let served = serve_routes().await;
    let post = |token: &'static str| served.request(reqwest::Method::POST, "/upload", Some(token)).body("0123").send();
    let (status, body) = json_of(post("t-read").await.unwrap()).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"));
    let (status, body) = json_of(served.get("/me", Some("t-write")).await).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"));
    let head = served.request(reqwest::Method::HEAD, "/me", Some("t-write")).send().await.unwrap();
    assert_eq!(head.status().as_u16(), 403);
    let (status, body) = json_of(post("t-write").await.unwrap()).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"));
    assert_eq!(served.kv_rows(), 0, "no refused request started its route");
    assert_eq!(json_of(served.get("/me", Some("t-read")).await).await.0, 200);
    assert_eq!(json_of(post("t-both").await.unwrap()).await, (200, json!({ "bytes": 4 })));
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

/// G121-(3), owner decision D5: the error body of a route call that committed has `seq`, the seq of its last commit, as
/// the RPC error body has; the body of a call with no commit has no `seq` key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_error_body_of_a_route_that_committed_has_its_seq() {
    let served = serve_routes().await;
    let post = |path: &'static str| guard("a POST", served.request(reqwest::Method::POST, path, Some("t-alice")).send());
    let (status, body) = json_of(post("/fails-after-write").await.unwrap()).await;
    assert_eq!((status, code(&body)), (500, "server_error"));
    assert_eq!(body["error"]["seq"], json!(served.built.server.database.seq().unwrap()), "{body}");
    let (status, body) = json_of(post("/fails-early").await.unwrap()).await;
    assert_eq!((status, code(&body)), (500, "server_error"));
    assert!(body["error"].get("seq").is_none(), "no commit, no seq key: {body}");
}

/// Owner ruling (4) of Task 5: a route's own answer of any status after a commit has the header `Ferrobase-Seq`, the
/// seq of the last commit before its head. A route with no commit has no such header, also when it sets one itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_answer_after_a_commit_has_the_seq_header() {
    let served = serve_routes().await;
    let post = |path: String| guard("a POST", served.request(reqwest::Method::POST, &path, Some("t-alice")).send());
    for status in [200_u16, 409] {
        let answer = post(format!("/writes/{status}")).await.unwrap();
        let seq = served.built.server.database.seq().unwrap().to_string();
        assert_eq!((answer.status().as_u16(), header(answer.headers(), "ferrobase-seq")), (status, Some(seq.as_str())));
    }
    let forged = post("/forged-seq".to_string()).await.unwrap();
    assert_eq!((forged.status().as_u16(), header(forged.headers(), "ferrobase-seq")), (200, None), "a route cannot set the seq");
}

/// Owner ruling Q2 of Task 5: the error answer of a route that committed has the header too, with the seq of its body.
/// A HEAD of a route that commits has the header, as its GET has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_error_answer_and_a_head_answer_after_a_commit_have_the_seq_header() {
    let served = serve_routes().await;
    let failed = guard("a POST", served.request(reqwest::Method::POST, "/fails-after-write", Some("t-alice")).send()).await.unwrap();
    let named = header(failed.headers(), "ferrobase-seq").map(str::to_owned);
    let (status, body) = json_of(failed).await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(named, Some(body["error"]["seq"].to_string()), "the header and the body have one seq: {body}");

    let head = guard("a HEAD", served.request(reqwest::Method::HEAD, "/writes-get", Some("t-alice")).send()).await.unwrap();
    let seq = served.built.server.database.seq().unwrap().to_string();
    assert_eq!((head.status().as_u16(), header(head.headers(), "ferrobase-seq")), (200, Some(seq.as_str())));
}

/// Owner ruling Q1 of Task 5: a public route with no caller that writes names no seq, in no header and in no body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_public_route_with_no_caller_names_no_seq() {
    let served = serve_routes().await;
    let answered = guard("a POST", served.request(reqwest::Method::POST, "/public-writes/answers", None).send()).await.unwrap();
    assert_eq!((answered.status().as_u16(), header(answered.headers(), "ferrobase-seq")), (200, None));
    let failed = guard("a POST", served.request(reqwest::Method::POST, "/public-writes/fails", None).send()).await.unwrap();
    assert_eq!(header(failed.headers(), "ferrobase-seq"), None);
    let (status, body) = json_of(failed).await;
    assert_eq!(status, 500, "{body}");
    assert!(body["error"].get("seq").is_none(), "no seq in the body: {body}");

    // The same route with a signed-in caller names the seq: the rule is the caller, not the route.
    let signed_in = guard("a POST", served.request(reqwest::Method::POST, "/public-writes/answers", Some("t-alice")).send()).await.unwrap();
    let seq = served.built.server.database.seq().unwrap().to_string();
    assert_eq!((signed_in.status().as_u16(), header(signed_in.headers(), "ferrobase-seq")), (200, Some(seq.as_str())));
}

/// Owner decision D12: a route answer with `Access-Control-Allow-Origin` exposes `Ferrobase-Seq`. A route's own expose
/// list keeps each of its names, and gets the seq header added.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cross_origin_route_answer_exposes_the_seq_header() {
    let served = serve_routes().await;
    let exposed = |answer: &reqwest::Response| -> Vec<String> {
        let values = answer.headers().get_all("access-control-expose-headers");
        let names = values.iter().filter_map(|value| value.to_str().ok()).flat_map(|text| text.split(','));
        names.map(|name| name.trim().to_ascii_lowercase()).filter(|name| !name.is_empty()).collect()
    };
    let plain = guard("a POST", served.request(reqwest::Method::POST, "/cors/none", Some("t-alice")).send()).await.unwrap();
    assert!(header(plain.headers(), "ferrobase-seq").is_some());
    assert_eq!(exposed(&plain), ["ferrobase-seq"]);
    let own = guard("a POST", served.request(reqwest::Method::POST, "/cors/own", Some("t-alice")).send()).await.unwrap();
    assert_eq!(exposed(&own), ["x-own", "ferrobase-seq"], "the route's list is kept, the seq header is added");
    let named = guard("a POST", served.request(reqwest::Method::POST, "/cors/named", Some("t-alice")).send()).await.unwrap();
    assert_eq!(exposed(&named), ["x-own", "ferrobase-seq"], "a list that names the seq header already gets it once");
    let same_origin = guard("a POST", served.request(reqwest::Method::POST, "/writes/200", Some("t-alice")).send()).await.unwrap();
    assert!(exposed(&same_origin).is_empty(), "no Allow-Origin, no expose list");
}

/// Yields until `ready`; a condition that never comes fails the test at `HANG_GUARD`.
async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    guard(what, async {
        while !ready() {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

impl Served {
    async fn connect(&self) -> tokio::net::TcpStream {
        tokio::net::TcpStream::connect(self.addr).await.unwrap()
    }

    /// The text that the server sends on `socket` until it closes, read on a task.
    fn read_to_close(mut socket: tokio::net::TcpStream) -> tokio::task::JoinHandle<String> {
        ferrobase_log::spawn(async move {
            let mut out = Vec::new();
            let _ = socket.read_to_end(&mut out).await;
            String::from_utf8_lossy(&out).into_owned()
        })
    }

    /// Moves the clock of the layer by `step` again and again until `reader` ends. Each move ends the waits that are due,
    /// whatever the order in which the server made them.
    async fn advance_until_done(&self, step: Duration, reader: tokio::task::JoinHandle<String>) -> String {
        guard("the connection", async {
            while !reader.is_finished() {
                self.built.clock.advance(step);
                tokio::task::yield_now().await;
            }
        })
        .await;
        reader.await.unwrap()
    }
}

const UPLOAD_HEAD: &str = "POST /api/notes/upload HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t-alice\r\n";

/// Review of Task 13, I1. The body is sent in full to a route that refuses it. A server that closes with the body unread
/// makes the kernel reset the connection, and the client loses the 413: a loop, as the race is a matter of timing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_over_limit_body_that_is_sent_in_full_gets_the_413_every_time() {
    let served = serve_with(pool_settings(4), |mut settings| {
        settings.body_limit = 64 * 1024;
        settings
    })
    .await;
    // 16 times the limit, and within the bound of the drain.
    for round in 0..20 {
        let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
        let answer = client
            .post(served.url("/upload"))
            .header(AUTHORIZATION, "Bearer t-alice")
            .body(vec![7_u8; 1024 * 1024])
            .send()
            .await
            .unwrap_or_else(|error| panic!("round {round}, a Content-Length body: {error:?}"));
        assert_eq!(answer.status().as_u16(), 413, "round {round}, a Content-Length body");
    }
    for round in 0..20 {
        let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
        let answer = client
            .post(served.url("/upload"))
            .header(AUTHORIZATION, "Bearer t-alice")
            .body(chunked(16))
            .send()
            .await
            .unwrap_or_else(|error| panic!("round {round}, a chunked body: {error:?}"));
        assert_eq!(answer.status().as_u16(), 413, "round {round}, a chunked body");
    }
    // The same for each refusal before the body: no bearer.
    for round in 0..20 {
        let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
        let answer = client
            .post(served.url("/upload"))
            .body(vec![7_u8; 1024 * 1024])
            .send()
            .await
            .unwrap_or_else(|error| panic!("round {round}, no bearer: {error:?}"));
        assert_eq!(answer.status().as_u16(), 401, "round {round}, no bearer");
    }
    assert_eq!(served.kv_rows(), 0, "no refused request started its route");
}

/// Review of Task 13, I2(a): a route that is not a `stream` route has its body read before the call takes a place, so a
/// slow body holds no place; and it ends at its time limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_body_holds_no_route_place_and_ends_at_the_time_limit_of_the_body() {
    let served = serve_with(pool_settings(1), |mut settings| {
        settings.limits.wait = Duration::ZERO;
        settings
    })
    .await;
    let mut slow = served.connect().await;
    slow.write_all(format!("{UPLOAD_HEAD}Content-Length: 1000\r\n\r\nx").as_bytes()).await.unwrap();
    until("the first byte is read", || served.service.buffered_bytes() == 1).await;
    // One route place: a slow request that held it would make this 503.
    assert_eq!(json_of(served.get("/pub", None).await).await.0, 200);
    let answer = served.advance_until_done(Duration::from_secs(60), Served::read_to_close(slow)).await;
    assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
    until("the bytes are given back", || served.service.buffered_bytes() == 0).await;
    assert_eq!(served.kv_rows(), 0, "the route never started");
}

/// Review of Task 13, I2(a): the bytes that wait for a place are capped over all requests (`route_calls` times the body
/// limit); past the cap the answer is 503 with `Retry-After`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bodies_that_wait_for_a_place_are_capped_over_all_requests() {
    let served = serve_with(pool_settings(1), |mut settings| {
        settings.body_limit = 64 * 1024;
        settings.limits.wait = Duration::ZERO;
        settings
    })
    .await;
    let mut slow = served.connect().await;
    slow.write_all(format!("{UPLOAD_HEAD}Content-Length: 60000\r\n\r\n").as_bytes()).await.unwrap();
    slow.write_all(&[7_u8; 40_000]).await.unwrap();
    until("the bytes are read", || served.service.buffered_bytes() == 40_000).await;

    // 40,000 more bytes would pass the cap of 65,536.
    let answer = served.request(reqwest::Method::POST, "/upload", Some("t-alice")).body(vec![7_u8; 40_000]).send().await.unwrap();
    assert_eq!(header(answer.headers(), "retry-after"), Some("1"));
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (503, "server_busy"));
    assert_eq!(served.service.buffered_bytes(), 40_000, "the refused request gave its bytes back");

    drop(slow);
    until("the bytes are given back", || served.service.buffered_bytes() == 0).await;
}

/// Review of Task 14, m9: the bytes of a body count against the cap while they wait for a place, not while the call runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bytes_of_a_body_are_given_back_when_the_call_has_its_place() {
    let served = serve_with(pool_settings(2), |mut settings| {
        settings.body_limit = 64 * 1024;
        settings
    })
    .await;
    let mut socket = served.connect().await;
    let head = UPLOAD_HEAD.replace("/upload", "/park");
    socket.write_all(format!("{head}Content-Length: 1000\r\n\r\n").as_bytes()).await.unwrap();
    socket.write_all(&[7_u8; 1000]).await.unwrap();
    until("the call runs", || served.kv_rows() == 1).await;
    assert_eq!(served.service.buffered_bytes(), 0, "the running call still counts its body");
}

/// Review of Task 14, m6: an upload of twice the body limit gets its 413 every time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_of_twice_the_limit_gets_the_413_every_time() {
    let served = serve_routes().await;
    for round in 0..20 {
        let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
        let answer = client
            .post(served.url("/upload"))
            .header(AUTHORIZATION, "Bearer t-alice")
            .body(chunked(32))
            .send()
            .await
            .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
        assert_eq!(answer.status().as_u16(), 413, "round {round}");
    }
}

/// Review of Task 13, I2(b): a `stream` route body that sends no frame for the idle limit is cut, and the route sees a cut
/// body. The grace never ends, so that the rate of Task 11 (which ends the same body at 30 s with 408) does not come
/// first: the clock of the test can run far ahead of the pump between two of its polls.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_route_body_that_goes_idle_is_cut() {
    let served = serve_with(pool_settings(4), |mut settings| {
        settings.stream_grace = Duration::MAX;
        settings
    })
    .await;
    let mut socket = served.connect().await;
    let head = "POST /api/notes/stream-upload HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t-alice\r\nTransfer-Encoding: chunked\r\n\r\n";
    socket.write_all(format!("{head}5\r\nhello\r\n").as_bytes()).await.unwrap();
    let answer = served.advance_until_done(Duration::from_secs(30), Served::read_to_close(socket)).await;
    assert!(answer.starts_with("HTTP/1.1 500"), "the route reads a cut body: {answer}");
    assert!(answer.contains("server_error"), "{answer}");
}

/// The shared calls of the pool now.
fn shared_calls(served: &Served) -> usize {
    served.built.pool.counts().shared_calls
}

/// The places of `stream` route calls that the pool gave so far: the pool logs each grant under the lock that takes it.
fn stream_places(served: &Served) -> usize {
    served.built.pool.requests_for_tests().iter().filter(|seen| *seen == "place:StreamRoute").count()
}

/// Task 11 (B): a `stream` body below the lowest rate after the grace ends with 408 `request_timeout`, and its call ends,
/// so its place comes back: a later stream call gets it. The idle limit is far, so only the rate can end the body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_body_below_the_rate_after_the_grace_ends_with_408_and_frees_its_place() {
    let served = serve_with(PoolSettings { stream_calls: 1, ..pool_settings(4) }, |mut settings| {
        settings.stream_idle = Duration::from_secs(3600);
        settings.limits.wait = Duration::ZERO;
        settings
    })
    .await;
    let mut socket = served.connect().await;
    let head = "POST /api/notes/stream-upload HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t-alice\r\nTransfer-Encoding: chunked\r\n\r\n";
    socket.write_all(format!("{head}5\r\nhello\r\n").as_bytes()).await.unwrap();
    // The grant of the stream place itself, not `shared_calls == 1`: the first turn of the job runner holds a `Job` place
    // while it claims, so that count can be the runner's while the slow call has no place yet.
    until("the slow call has its place", || stream_places(&served) == 1).await;
    // The twin: while the slow body holds the one stream place, another stream call gets none.
    let busy = guard("a stream call", served.request(reqwest::Method::POST, "/ignore", Some("t-alice")).body("x").send()).await.unwrap();
    assert_eq!(json_of(busy).await.0, 503, "the slow body holds the stream place");

    let answer = served.advance_until_done(Duration::from_secs(1), Served::read_to_close(socket)).await;
    assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
    assert!(answer.contains("request_timeout"), "{answer}");
    until("the call of the slow body ends", || shared_calls(&served) == 0).await;
    let later = guard("a stream call", served.request(reqwest::Method::POST, "/ignore", Some("t-alice")).body("x").send()).await.unwrap();
    assert_eq!(later.status().as_u16(), 200, "the place came back");
}

/// A `POST /stream-tally` whose body the test feeds through the sender, and the task of its answer. The server tests have
/// a grace of 30 s (the window too), a rate of 1 KiB/s and an idle limit that never comes.
async fn tally_upload() -> Upload {
    let served = serve_with(pool_settings(4), |mut settings| {
        settings.stream_idle = Duration::from_secs(3600);
        settings.stream_min_rate = 1024;
        settings
    })
    .await;
    // The waits of the clock before the request: during it, one more is the wait of the pump for the next frame.
    let idle = served.built.clock.sleepers();
    let (chunks, receiver) = mpsc::channel::<Bytes>(4);
    let body = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (Ok::<_, io::Error>(chunk), receiver))
    });
    let request = served.request(reqwest::Method::POST, "/stream-tally", Some("t-alice")).body(reqwest::Body::wrap_stream(body));
    let answer = ferrobase_log::spawn(async move { request.send().await });
    Upload { served, chunks, answer, idle }
}

/// An upload of `tally_upload`.
struct Upload {
    served: Served,
    chunks: mpsc::Sender<Bytes>,
    answer: tokio::task::JoinHandle<reqwest::Result<reqwest::Response>>,
    /// The waits of the clock of the layer before the request.
    idle: usize,
}

impl Upload {
    /// Moves the clock of the layer by `seconds` seconds, one second at a time, until the answer comes. Before each move
    /// the pump waits for a frame: its wait lives (it read its start time when it was made), so the move counts in the
    /// rate.
    async fn advance_seconds(&self, seconds: u32) {
        for _ in 0..seconds {
            guard("the wait of the pump", async {
                while !self.answer.is_finished() && self.served.built.clock.sleepers() <= self.idle {
                    tokio::task::yield_now().await;
                }
            })
            .await;
            if self.answer.is_finished() {
                return;
            }
            self.served.built.clock.advance(Duration::from_secs(1));
        }
    }
}

/// Task 11 (B), the twin: a `stream` body that keeps the lowest rate in each window goes on past the grace and is read
/// to its end. 64 KiB each 20 s is more than 30 KiB in each window of 30 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_body_at_the_rate_goes_on_past_the_grace() {
    let upload = tally_upload().await;
    for part in 1..=5 {
        upload.chunks.send(Bytes::from(vec![7_u8; 64 * 1024])).await.unwrap();
        until("the server has read 64 KiB more", || upload.served.kv_rows() == part).await;
        upload.advance_seconds(20).await;
        assert!(!upload.answer.is_finished(), "a body at the rate is not cut at {} s", part * 20);
    }
    let Upload { chunks, answer, .. } = upload;
    drop(chunks);
    let answer = guard("the answer", answer).await.unwrap().unwrap();
    let (status, body) = json_of(answer).await;
    assert_eq!((status, body), (200, json!({ "bytes": 5 * 64 * 1024 })));
}

/// Task 11 fix round: the rate counts in a window that slides, not as the mean since the start. A body that sends 64 KiB
/// at once and then only a trickle is cut within the grace and one window (60 s), though its mean since the start stays
/// above 1 KiB/s until 64 s. The clock stops at 50 s, so a mean rule never cuts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fast_start_then_a_trickle_is_cut_within_the_grace_and_one_window() {
    let upload = tally_upload().await;
    upload.chunks.send(Bytes::from(vec![7_u8; 64 * 1024])).await.unwrap();
    until("the server has read 64 KiB", || upload.served.kv_rows() == 1).await;
    upload.advance_seconds(10).await;
    upload.chunks.send(Bytes::from_static(b"trickle")).await.unwrap();
    upload.advance_seconds(40).await;
    let Upload { chunks, answer, .. } = upload;
    let ended = tokio::time::timeout(HANG_GUARD, answer).await;
    assert!(ended.is_ok(), "the trickle body was not cut within the grace and one window");
    let answer = ended.unwrap().unwrap().unwrap();
    let (status, body) = json_of(answer).await;
    assert_eq!((status, code(&body)), (408, "request_timeout"));
    drop(chunks);
}

/// Review of Task 13, M2: the HEAD answer of a GET that streams its body has no `Content-Length`: its length is not known.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn head_of_a_streamed_answer_sends_no_content_length() {
    let served = serve_routes().await;
    let head = guard("a HEAD", served.request(reqwest::Method::HEAD, "/cut", None).send()).await.unwrap();
    assert_eq!(head.status().as_u16(), 200);
    assert_eq!(header(head.headers(), "content-length"), None);
}

/// Review of Task 13, M6 (the hold of N1): no refusal keeps the hold of its generation, so a swap leaves one generation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_refusal_keeps_the_hold_of_its_generation() {
    let served = serve_with(pool_settings(1), |mut settings| {
        settings.limits.wait = Duration::ZERO;
        settings
    })
    .await;
    let live = || served.built.pool.kept_for_tests().0;
    // Control: a match that is kept holds its generation after a swap, so this count sees a leak.
    let held = served.built.pool.find_route("notes", "GET", "/pub");
    assert!(matches!(held, ferrobase_js::RouteLookup::Found(_)));
    served.built.pool.swap(served.built.bundle()).unwrap();
    until("two generations", || live() == 2).await;
    drop(held);
    until("one generation", || live() == 1).await;

    assert_eq!(json_of(served.get("/pub", Some("t-nobody")).await).await.0, 401);
    assert_eq!(json_of(served.get("/me", None).await).await.0, 401);
    assert_eq!(json_of(served.get("/nothing", None).await).await.0, 404);
    assert_eq!(json_of(served.request(reqwest::Method::DELETE, "/notes", None).send().await.unwrap()).await.0, 405);
    let big = served.request(reqwest::Method::POST, "/upload", Some("t-alice")).body(vec![7_u8; 2 * 1024 * 1024]).send().await.unwrap();
    assert_eq!(json_of(big).await.0, 413);
    // A request that waits for the only place and gets 503.
    let (sender, mut receiver) = mpsc::channel::<Result<Bytes, io::Error>>(1);
    let upload = reqwest::Body::wrap_stream(futures_util::stream::poll_fn(move |context| receiver.poll_recv(context)));
    let mut gate = guard("the head", served.request(reqwest::Method::POST, "/gate", Some("t-alice")).body(upload).send()).await.unwrap();
    assert_eq!(guard("a chunk", gate.chunk()).await.unwrap().unwrap(), "one");
    assert_eq!(json_of(served.get("/me", Some("t-alice")).await).await.0, 503);
    drop(sender);
    drop(gate);

    served.built.pool.swap(served.built.bundle()).unwrap();
    until("one generation after the swap", || live() == 1).await;
}

/// H12 (`serve` before 1c): each bearer is refused, so a private route is 401, and a public route answers with no bearer.
#[test]
fn serve_answers_private_routes_with_401_until_1c() {
    let app = common::example_copy();
    let index = app.path().join("packages/notes/server/index.ts");
    let mut code = std::fs::read_to_string(&index).unwrap();
    code.push_str(
        // The entry imports `routes` already (its `/emoji` route): the test's binding has its own name.
        "\nimport { routes as testRoutes } from 'ferrobase:server'\n\
         testRoutes.get('/secret', async () => new Response('secret'))\n\
         testRoutes.get('/open', async () => new Response('open'), { public: true })\n",
    );
    std::fs::write(&index, code).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app(app.path(), data.path());
    let get = |path: &str, bearer: Option<&str>| {
        let request = ureq::get(&format!("{}/api/notes{path}", server.url));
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
    // The other paths below `/api/` are 404 JSON (`/api` and `/api/` of auth (1c), the rest the one `/api/{*rest}` route of
    // the packages), never the page of the web app, and the routes of `/api/notes` are reached beside them.
    for path in ["/api/nothing", "/api", "/api/", "/api/deep/er/path", "/api/application", "/api/app/open", "/api/Notes/open"] {
        match ureq::get(&format!("{}{path}", server.url)).call() {
            Err(ureq::Error::Status(404, response)) => {
                assert_eq!(response.content_type(), "application/json", "{path}");
                let body = response.into_string().unwrap();
                assert!(body.contains("not_found"), "{path}: {body}");
            }
            other => panic!("GET {path}: {other:?}"),
        }
    }
}
