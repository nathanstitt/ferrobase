//! The HTTP socket of a shard (plan 9-1, Task 7; rulings 18 and 21): each request names its org with one
//! `Ferrobase-Org` header and goes to the router of that org only.
//!
//! Each test drives a `Shard` in this process through its lib API, and serves its HTTP socket with
//! `ferrobase::shard::serve_http` on a Unix socket in a private directory. The requests go through that socket with an
//! HTTP/1.1 client of `hyper` (one connection can carry the requests of more than one org), and the sync socket with a
//! WebSocket client on a Unix stream. Each org opens a copy of the example app with the server code of
//! `tests/fixtures/read_only` and one build that all tests share (an org never builds, ruling 2b).
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on an answer, a frame or a count of the shard.
//! `HANG_GUARD` is a failure path only. Each refusal has a twin that passes. Each "A does not see B" is checked in both
//! directions.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, atomic::Ordering},
    time::Duration,
};

use bytes::Bytes;
use common::{PUBLIC_URL, copy_dir, example_copy, in_process::prebuilt_of, private_dir, token_for};
use ferrobase::shard::{HEADERS_PATH_FOR_TESTS, HOLD_PATH_FOR_TESTS, OpenRequest, OrgApp, OrgName, Shard, ShardSeams, serve_http};
use ferrobase_auth::{
    http::address::limit_key,
    throttle::{LimitClass, ThrottleKey},
};
use ferrobase_sync::test_support::{HANG_GUARD, TestClock, test_id};
use futures_util::{SinkExt as _, StreamExt as _};
use http_body_util::{BodyExt as _, Full};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};

/// The user of the sockets and the owner of each note.
const USER: &str = "alice";

/// The app and the build that each org of these tests opens.
struct Shared {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
}

/// The copy of the example with the server code of the fixture `read_only`, and its build, made once for this binary.
fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let app = example_copy();
        copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/read_only"), app.path());
        let index = app.path().join("packages/notes/server/index.ts");
        let source = std::fs::read_to_string(&index).unwrap();
        std::fs::write(&index, source + "import './read-only'\n").unwrap();
        let prebuilt = prebuilt_of(app.path());
        Shared { app, prebuilt }
    })
}

/// An org: its name, its data directory and the private directory of its supervisor, which holds the env file.
struct Org {
    name: String,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    fn new(name: &str) -> Org {
        let supervisor = private_dir();
        let env = supervisor.path().join("supervisor.env");
        std::fs::write(&env, "").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        Org { name: name.to_string(), data: private_dir(), supervisor }
    }

    fn org(&self) -> OrgName {
        OrgName::parse(&self.name).unwrap()
    }

    /// The request of its open. The supervisor gives `http.trustedProxy` too: the shard must put its own value in its
    /// place (ruling 18).
    fn request(&self) -> OpenRequest {
        let body = json!({
            "org": self.name,
            "appDir": shared().app.path(),
            "data": self.data.path(),
            "prebuilt": shared().prebuilt.path(),
            "set": {"http.publicUrl": PUBLIC_URL, "http.trustedProxy": "198.51.100.0/24"},
            "envFile": self.supervisor.path().join("supervisor.env"),
        });
        OpenRequest::from_body(serde_json::from_value(body).unwrap()).unwrap()
    }

    /// A token of [`USER`] (the CLI reaches the open org through its control socket).
    async fn token(&self) -> String {
        let data = self.data.path().to_path_buf();
        ferrobase_log::spawn_blocking(move || token_for(&data, USER)).await.unwrap()
    }
}

/// `future` within the guard.
async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what}: no end within the guard"))
}

/// A shard in this process whose timer is a test clock, and its HTTP socket, served on a Unix socket in a private
/// directory.
struct Scene {
    shard: Arc<Shard>,
    clock: TestClock,
    _dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Scene {
    async fn start() -> Scene {
        let clock = TestClock::at(1_000_000);
        let shard = Arc::new(Shard::with_timer(
            Default::default(),
            ferrobase_log::LogRoutes::new(false),
            ShardSeams::default(),
            Arc::new(clock.clone()),
        ));
        let dir = private_dir();
        let socket = dir.path().join("http.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        ferrobase_log::spawn(serve_http(listener, Arc::clone(&shard)));
        Scene { shard, clock, _dir: dir, socket }
    }

    /// Opens `org`, and makes [`USER`], the owner of each note.
    async fn open(&self, org: &Org) -> Arc<OrgApp> {
        guarded("the open", self.shard.open(org.request())).await.unwrap_or_else(|error| panic!("the open of {}: {error}", org.name));
        org.token().await;
        self.shard.app(&org.org()).unwrap()
    }

    /// A new connection to the HTTP socket.
    async fn connect(&self) -> Conn {
        let stream = tokio::net::UnixStream::connect(&self.socket).await.unwrap();
        let (sender, connection) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await.unwrap();
        ferrobase_log::spawn(async move {
            let _ = connection.await;
        });
        Conn { sender }
    }

    /// The counters of `org` in the report of the shard.
    fn report(&self, org: &str) -> Value {
        let orgs = serde_json::to_value(self.shard.orgs()).unwrap();
        orgs.as_array().unwrap().iter().find(|report| report["org"] == org).cloned().unwrap_or_else(|| panic!("no report of {org}: {orgs}"))
    }

    /// Stops the shard in order: each org of a test closes before the test ends.
    async fn stop(&self) {
        guarded("the stop", self.shard.stop()).await.unwrap();
    }
}

/// The status, the `Retry-After` header and the JSON body of an answer.
#[derive(Debug)]
struct Answer {
    status: u16,
    retry_after: Option<String>,
    body: Value,
    text: String,
}

impl Answer {
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or("none")
    }
}

/// One HTTP/1.1 connection to the HTTP socket: each request waits for the answer before it, on the same connection.
struct Conn {
    sender: hyper::client::conn::http1::SendRequest<Full<Bytes>>,
}

impl Conn {
    /// Sends a request with `headers` and a JSON `body`, and reads its answer.
    async fn send(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&Value>) -> Answer {
        let mut builder = hyper::Request::builder().method(method).uri(path).header("host", "localhost");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = match body {
            Some(body) => builder.header("content-type", "application/json").body(Full::new(Bytes::from(body.to_string()))).unwrap(),
            None => builder.body(Full::new(Bytes::new())).unwrap(),
        };
        guarded("the connection", self.sender.ready()).await.unwrap();
        let response = guarded("the answer", self.sender.send_request(request)).await.unwrap();
        let status = response.status().as_u16();
        let retry_after = response.headers().get("retry-after").map(|value| value.to_str().unwrap().to_string());
        let bytes = guarded("the body", response.into_body().collect()).await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "text": text }));
        Answer { status, retry_after, body, text }
    }

    /// A write of the note `name` in the org `org`, through the route of the fixture.
    async fn write_note(&mut self, org: &str, name: &str) -> Answer {
        let body = json!({ "id": test_id(name), "owner": test_id(USER) });
        self.send("POST", "/api/notes/ro/note", &[("Ferrobase-Org", org)], Some(&body)).await
    }

    /// The note `name` as the org `org` reads it: `null` when the org has no such note.
    async fn read_note(&mut self, org: &str, name: &str) -> Value {
        let answer = self.send("GET", &format!("/api/notes/ro/note/{}", test_id(name)), &[("Ferrobase-Org", org)], None).await;
        assert_eq!(answer.status, 200, "the read of {name} in {org}: {answer:?}");
        answer.body["note"].clone()
    }
}

/// H1 (ruling 18), in both directions: a note that acme writes is read only through `Ferrobase-Org: acme`, and a note
/// of beta only through `Ferrobase-Org: beta`. All requests go on one connection, in turn for each org: each request
/// goes to the org of its own header, not to the org of the first request of the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_header_reaches_its_org() {
    let scene = Scene::start().await;
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    scene.open(&acme).await;
    scene.open(&beta).await;
    let mut conn = scene.connect().await;
    assert_eq!(conn.write_note("acme", "acme-note").await.status, 200);
    assert_eq!(conn.write_note("beta", "beta-note").await.status, 200);
    for _ in 0..2 {
        assert_eq!(conn.read_note("acme", "acme-note").await["id"], test_id("acme-note"), "acme reads its note");
        assert_eq!(conn.read_note("beta", "acme-note").await, Value::Null, "beta does not see the note of acme");
        assert_eq!(conn.read_note("beta", "beta-note").await["id"], test_id("beta-note"), "beta reads its note");
        assert_eq!(conn.read_note("acme", "beta-note").await, Value::Null, "acme does not see the note of beta");
    }
    scene.stop().await;
}

/// A case of H2: what it is, its headers, and the count of the org headers that its log line gives.
type RefusalCase = (&'static str, &'static [(&'static str, &'static str)], usize);

/// H2 (ruling 18): no header, two headers (in two cases of the name), an org that is not open and a value that is no
/// org name all get 421 with the code `misdirected`, and the answer names no org. The twin: one header, with the name
/// in upper case (a header name has no case), passes. Each refusal comes on a connection that served the twin before:
/// the refusal does not come from the state of the connection. A comma list (`acme, beta`) and a value in upper case
/// (`ACME`) are refused too: the value is the name of one org, as it is. Each refusal writes one warning of the shard
/// (`misdirected`) with the count of the headers and the path, and never the value of a header; the twins write none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_header_two_headers_or_an_unknown_org_is_421() {
    ferrobase_testlog::keep_call_sites_open();
    // Before the start: the HTTP socket and its connections carry the dispatch of the capture.
    let capture = ferrobase_testlog::Capturing::start();
    let scene = Scene::start().await;
    let acme = Org::new("acme");
    scene.open(&acme).await;
    let mut conn = scene.connect().await;
    let path = format!("/api/notes/ro/note/{}", test_id("none"));
    let cases: [RefusalCase; 7] = [
        ("no header", &[], 0),
        ("two headers", &[("Ferrobase-Org", "acme"), ("ferrobase-org", "acme")], 2),
        ("an org that is not open", &[("Ferrobase-Org", "other")], 1),
        ("no org name", &[("Ferrobase-Org", "Acme!")], 1),
        ("an empty value", &[("Ferrobase-Org", "")], 1),
        ("a comma list", &[("Ferrobase-Org", "acme, beta")], 1),
        ("a value in upper case", &[("Ferrobase-Org", "ACME")], 1),
    ];
    for (what, headers, _) in cases {
        let twin = conn.send("GET", &path, &[("FERROBASE-ORG", "acme")], None).await;
        assert_eq!(twin.status, 200, "the twin before {what}: {twin:?}");
        let refused = conn.send("GET", &path, headers, None).await;
        assert_eq!((refused.status, refused.code()), (421, "misdirected"), "{what}: {refused:?}");
        for name in ["acme", "other", "Acme", "ACME", "beta"] {
            assert!(!refused.text.contains(name), "{what}: the answer names no org: {}", refused.text);
        }
    }
    let lines = capture.named("a request of the HTTP socket names no open org");
    assert_eq!(lines.len(), cases.len(), "one line for each refusal, none for a twin: {lines:?}");
    for ((what, _, count), line) in cases.iter().zip(&lines) {
        assert_eq!(line.level, tracing::Level::WARN, "{what}: {line:?}");
        assert_eq!((line.field("event"), line.field("path")), (Some("misdirected"), Some(path.as_str())), "{what}: {line:?}");
        assert_eq!(line.field("headers"), Some(count.to_string().as_str()), "{what}: {line:?}");
        let text = format!("{line:?}");
        for value in ["acme", "other", "Acme", "ACME", "beta"] {
            assert!(!text.contains(value), "{what}: the line has no value of a header: {text}");
        }
    }
    scene.stop().await;
}

/// H3 (ruling 18): the router of the org never sees the header, and each request has the peer `127.0.0.1:0`. The test
/// route echoes the headers and the peer of its request; the twin is the other header of the request, which the route
/// sees.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_header_is_removed_before_the_app() {
    let scene = Scene::start().await;
    let acme = Org::new("acme");
    scene.open(&acme).await;
    let mut conn = scene.connect().await;
    let echoed = conn.send("GET", HEADERS_PATH_FOR_TESTS, &[("Ferrobase-Org", "acme"), ("x-other", "kept")], None).await;
    assert_eq!(echoed.status, 200, "{echoed:?}");
    let headers = echoed.body["headers"].as_object().unwrap_or_else(|| panic!("no headers: {echoed:?}"));
    assert_eq!(headers.get("x-other"), Some(&json!(["kept"])), "the twin: the route sees the other header: {echoed:?}");
    assert!(!headers.contains_key("ferrobase-org"), "the router of the org sees no org header: {echoed:?}");
    assert_eq!(echoed.body["peer"], "127.0.0.1:0", "{echoed:?}");
    scene.stop().await;
}

/// H4 (ruling 18, ruling 13): while the close of acme drains, a new request of acme through the socket gets 503 with
/// `Retry-After: 1` and the code `closing`; beta answers. After the close, acme is not open: 421. The twin: the same
/// request passes before the close.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closing_org_is_503() {
    let scene = Scene::start().await;
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let app = scene.open(&acme).await;
    scene.open(&beta).await;
    let mut conn = scene.connect().await;
    let path = format!("/api/notes/ro/note/{}", test_id("none"));
    assert_eq!(conn.send("GET", &path, &[("Ferrobase-Org", "acme")], None).await.status, 200, "the twin: before the close");
    let mut holder = scene.connect().await;
    let held = ferrobase_log::spawn(async move { holder.send("GET", HOLD_PATH_FOR_TESTS, &[("Ferrobase-Org", "acme")], None).await });
    guarded("the hold of the request", app.held_requests_for_tests(1)).await;
    let closing = {
        let (shard, org) = (Arc::clone(&scene.shard), acme.org());
        ferrobase_log::spawn(async move { shard.close(&org, Duration::from_secs(10)).await })
    };
    // The close waits on the clock for the held request: the mark of the close is on.
    guarded("the wait of the drain", scene.clock.sleeping(1)).await;
    assert!(app.is_closing());
    // The refusal is no request of the org: it moves no counter (as the admission of the tinycld shard).
    app.counters().last_activity_ms.store(0, Ordering::SeqCst);
    let before = scene.report("acme");
    let refused = conn.send("GET", &path, &[("Ferrobase-Org", "acme")], None).await;
    assert_eq!((refused.status, refused.retry_after.as_deref(), refused.code()), (503, Some("1"), "closing"), "{refused:?}");
    let after = scene.report("acme");
    for counter in ["requests", "requestNanos", "lastActivityMs"] {
        assert_eq!(after[counter], before[counter], "{counter}: the refusal moves no counter: {before} -> {after}");
    }
    assert_eq!(before["requests"], 1, "the twin before the close counts: {before}");
    assert_eq!(conn.send("GET", &path, &[("Ferrobase-Org", "beta")], None).await.status, 200, "the other org answers");
    app.release_request_for_tests();
    assert_eq!(guarded("the held request", held).await.unwrap().status, 200);
    guarded("the close", closing).await.unwrap().unwrap();
    let gone = conn.send("GET", &path, &[("Ferrobase-Org", "acme")], None).await;
    assert_eq!((gone.status, gone.code()), (421, "misdirected"), "a closed org: {gone:?}");
    scene.stop().await;
}

/// A WebSocket on the HTTP socket of `scene` with the headers `headers`; the error is the status of a refused upgrade.
async fn websocket(scene: &Scene, headers: &[(&str, &str)]) -> Result<tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>, u16> {
    let stream = tokio::net::UnixStream::connect(&scene.socket).await.unwrap();
    let mut request = "ws://localhost/ws".into_client_request().unwrap();
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap(), value.parse().unwrap());
    }
    match guarded("the upgrade", tokio_tungstenite::client_async(request, stream)).await {
        Ok((socket, _)) => Ok(socket),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => Err(response.status().as_u16()),
        Err(error) => panic!("the upgrade failed: {error}"),
    }
}

/// The next text frame of `socket`, as JSON.
async fn next_frame(socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>) -> Value {
    loop {
        match guarded("a frame", socket.next()).await {
            Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            other => panic!("no text frame: {other:?}"),
        }
    }
}

/// Opens the sync socket of `org` through the HTTP socket, sends `hello` with a token of [`USER`], and gives the socket
/// and its `ready`.
async fn sync_socket(scene: &Scene, org: &Org) -> tokio_tungstenite::WebSocketStream<tokio::net::UnixStream> {
    let token = org.token().await;
    let mut socket = websocket(scene, &[("Ferrobase-Org", &org.name)]).await.unwrap_or_else(|status| panic!("the upgrade: {status}"));
    let hello = json!({"t": "hello", "protocol": ferrobase_sync::protocol::PROTOCOL_VERSION, "token": token});
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let ready = next_frame(&mut socket).await;
    assert_eq!(ready["t"], "ready", "{}: {ready}", org.name);
    socket
}

/// Subscribes `socket` to `notes/notes` (`s1`) and waits for its snapshot.
async fn subscribe(socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>) {
    socket.send(Message::text(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null}).to_string())).await.unwrap();
    loop {
        let frame = next_frame(socket).await;
        if frame["t"] == "snapshot" {
            return;
        }
    }
}

/// Reads frames of `socket` until one names one of the notes `names`, and gives that name (the first of `names` that the
/// frame names). A socket that gets a note of another org gives that name, so the test fails on its assertion, not at
/// the guard.
async fn first_note<'a>(socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>, names: &[&'a str]) -> &'a str {
    loop {
        let frame = next_frame(socket).await.to_string();
        if let Some(name) = names.iter().find(|name| frame.contains(&test_id(name))) {
            return name;
        }
    }
}

/// H5 (ruling 18): the sync sockets of acme and beta open through the HTTP socket, get `ready` and answer a `ping`. A
/// commit of each org reaches its own socket and not the socket of the other org, in both directions: the socket of
/// beta gets its own later note with no frame of the note of acme before it, and the reverse. The refusal: an upgrade
/// with no org header gets 421.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_websocket_upgrade_works_through_the_socket() {
    let scene = Scene::start().await;
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    scene.open(&acme).await;
    scene.open(&beta).await;
    assert_eq!(websocket(&scene, &[]).await.err(), Some(421), "an upgrade with no org header");
    let mut acme_socket = sync_socket(&scene, &acme).await;
    let mut beta_socket = sync_socket(&scene, &beta).await;
    for socket in [&mut acme_socket, &mut beta_socket] {
        socket.send(Message::text(json!({"t": "ping"}).to_string())).await.unwrap();
        assert_eq!(next_frame(socket).await, json!({"t": "pong"}));
        subscribe(socket).await;
    }
    let mut conn = scene.connect().await;
    let notes = ["acme-live", "beta-live", "acme-later"];
    assert_eq!(conn.write_note("acme", "acme-live").await.status, 200);
    assert_eq!(first_note(&mut acme_socket, &notes).await, "acme-live", "acme gets its commit");
    assert_eq!(conn.write_note("beta", "beta-live").await.status, 200);
    assert_eq!(first_note(&mut beta_socket, &notes).await, "beta-live", "beta gets its commit and no commit of acme");
    assert_eq!(conn.write_note("acme", "acme-later").await.status, 200);
    assert_eq!(first_note(&mut acme_socket, &notes).await, "acme-later", "acme gets its commit and no commit of beta");
    drop((acme_socket, beta_socket));
    scene.stop().await;
}

/// The throttle key of `address`.
fn key_of(address: [u8; 4]) -> ThrottleKey {
    ThrottleKey::Address(limit_key(IpAddr::V4(Ipv4Addr::from(address))))
}

/// H6 (ruling 18): the auth layer of an org counts a request of the socket against the address of its
/// `X-Forwarded-For` (the peer `127.0.0.1` is the one trusted proxy of the org, in the place of the range of the
/// supervisor): when the budget of class G of `203.0.113.7` is spent in acme, a request of acme from that address gets
/// 429. The twins: a request of acme from `203.0.113.8`, and a request of beta from `203.0.113.7`, pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x_forwarded_for_is_the_client_address() {
    let scene = Scene::start().await;
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let app = scene.open(&acme).await;
    scene.open(&beta).await;
    let throttle = app.throttle_for_tests().unwrap();
    while throttle.check(LimitClass::G, &key_of([203, 0, 113, 7])).is_ok() {}
    let mut conn = scene.connect().await;
    let from = |org: &'static str, address: &'static str| [("Ferrobase-Org", org), ("X-Forwarded-For", address)];
    let spent = conn.send("GET", "/api/auth/config", &from("acme", "203.0.113.7"), None).await;
    assert_eq!((spent.status, spent.code()), (429, "rate_limited"), "{spent:?}");
    // A value that the client puts first cannot win: the right-most entry, from the supervisor, is the client, in one
    // header line and in two.
    let one_line =
        conn.send("GET", "/api/auth/config", &[("Ferrobase-Org", "acme"), ("X-Forwarded-For", "6.6.6.6, 203.0.113.7")], None).await;
    assert_eq!((one_line.status, one_line.code()), (429, "rate_limited"), "one line: {one_line:?}");
    let two_lines = [("Ferrobase-Org", "acme"), ("X-Forwarded-For", "6.6.6.6"), ("X-Forwarded-For", "203.0.113.7")];
    let two_lines = conn.send("GET", "/api/auth/config", &two_lines, None).await;
    assert_eq!((two_lines.status, two_lines.code()), (429, "rate_limited"), "two lines: {two_lines:?}");
    let other = conn.send("GET", "/api/auth/config", &from("acme", "203.0.113.8"), None).await;
    assert_eq!(other.status, 200, "another address: {other:?}");
    let beta_answer = conn.send("GET", "/api/auth/config", &from("beta", "203.0.113.7"), None).await;
    assert_eq!(beta_answer.status, 200, "another org: {beta_answer:?}");
    scene.stop().await;
}

/// H7 (ruling 21): `requests` counts the HTTP requests of the org that end, `requestNanos` their time, and the upgrade
/// of a sync socket is no request: it counts in `sockets`. `lastActivityMs` moves at a request and at a frame of an
/// open socket. The counters of the other org do not move.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_counters_count_requests_not_sockets() {
    let scene = Scene::start().await;
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let app = scene.open(&acme).await;
    let beta_app = scene.open(&beta).await;
    let start = scene.report("acme");
    assert_eq!((start["requests"].as_u64(), start["requestNanos"].as_u64(), start["sockets"].as_u64()), (Some(0), Some(0), Some(0)));
    app.counters().last_activity_ms.store(0, Ordering::SeqCst);
    beta_app.counters().last_activity_ms.store(0, Ordering::SeqCst);
    let mut conn = scene.connect().await;
    for name in ["one", "two", "three"] {
        assert_eq!(conn.read_note("acme", name).await, Value::Null);
    }
    let counted = scene.report("acme");
    assert_eq!(counted["requests"], 3, "{counted}");
    assert!(counted["requestNanos"].as_u64().is_some_and(|nanos| nanos > 0), "{counted}");
    assert!(counted["lastActivityMs"].as_u64().is_some_and(|ms| ms > 0), "a request moves the activity: {counted}");
    let mut socket = sync_socket(&scene, &acme).await;
    let open = scene.report("acme");
    assert_eq!((open["requests"].as_u64(), open["sockets"].as_u64()), (Some(3), Some(1)), "the upgrade is no request: {open}");
    app.counters().last_activity_ms.store(0, Ordering::SeqCst);
    socket.send(Message::text(json!({"t": "ping"}).to_string())).await.unwrap();
    assert_eq!(next_frame(&mut socket).await, json!({"t": "pong"}));
    let after_frame = scene.report("acme");
    assert!(after_frame["lastActivityMs"].as_u64().is_some_and(|ms| ms > 0), "a frame moves the activity: {after_frame}");
    let beta_report = scene.report("beta");
    assert_eq!(
        (beta_report["requests"].as_u64(), beta_report["sockets"].as_u64(), beta_report["lastActivityMs"].as_u64()),
        (Some(0), Some(0), Some(0)),
        "the other org: {beta_report}"
    );
    drop(socket);
    scene.stop().await;
}
