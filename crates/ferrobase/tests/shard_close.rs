//! The close of an org of a shard, and the read-only mode and the snapshot of an org over the config socket (plan 9-1,
//! Task 6; rulings 10, 13, 14, 15 and 23).
//!
//! The tests that need a test clock (the drain, the limit of the hooks, the wait of the stop for a boot) drive a `Shard`
//! in this process through its lib API, with a `TestClock` as its timer (ruling P1 of the lane); the requests of the
//! config socket go to `ferrobase::shard::config_router` with `oneshot`, and the HTTP requests of an org go to
//! `OrgApp::serve` (the HTTP socket is Task 7). The exit code of a failed stop is of the process: C6 runs the shard as a
//! child process. Each org opens a copy of the example app with no JS listener, with the server code of `tests/fixtures/read_only` and one
//! build that all tests share (an org never builds, ruling 2b).
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on an answer, a frame, a count of the shard or the clock,
//! or a line of the child. `HANG_GUARD` is a failure path only. Each refusal has a twin that passes.
use crate::common;

use std::{
    future::Future,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::SocketAddr,
    os::unix::{fs::PermissionsExt as _, net::UnixStream},
    path::{Path, PathBuf},
    pin::Pin,
    process::{Child, Stdio},
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
    task::Poll,
    time::Duration,
};

use axum::{body::Body, extract::ConnectInfo, http::Request};
use common::{
    PUBLIC_URL, copy_dir, ferrobase,
    in_process::{convert_worker, prebuilt_of},
    shard::example_copy_with_no_js_listener,
    token_for, wait_guarded,
};
use ferrobase::shard::{HOLD_PATH_FOR_TESTS, OpenRequest, OrgApp, OrgName, Shard, ShardCode, ShardSeams, config_router};
use ferrobase_sync::test_support::{Client, HANG_GUARD, TestClock, test_id};
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// The peer of each request: a loopback address, as the HTTP socket of a shard gives it.
const PEER: ([u8; 4], u16) = ([127, 0, 0, 1], 40_000);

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
        let app = example_copy_with_no_js_listener();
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
        let supervisor = ferrobase_testlog::private_tempdir();
        let env = supervisor.path().join("supervisor.env");
        std::fs::write(&env, "").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        Org { name: name.to_string(), data: ferrobase_testlog::private_tempdir(), supervisor }
    }

    fn org(&self) -> OrgName {
        OrgName::parse(&self.name).unwrap()
    }

    /// The body of its open.
    fn body(&self) -> Value {
        json!({
            "org": self.name,
            "appDir": shared().app.path(),
            "data": self.data.path(),
            "prebuilt": shared().prebuilt.path(),
            "set": {"http.publicUrl": PUBLIC_URL},
            "envFile": self.supervisor.path().join("supervisor.env"),
        })
    }

    fn request(&self) -> OpenRequest {
        OpenRequest::from_body(serde_json::from_value(self.body()).unwrap()).unwrap()
    }

    /// A token of [`USER`] (the CLI reaches the open org through its control socket).
    async fn token(&self) -> String {
        let data = self.data.path().to_path_buf();
        ferrobase_log::spawn_blocking(move || token_for(&data, USER)).await.unwrap()
    }
}

/// A shard in this process whose timer is `clock`.
fn shard_with(seams: ShardSeams) -> (Arc<Shard>, TestClock) {
    let clock = TestClock::at(1_000_000);
    let shard =
        Shard::with_timer(Default::default(), ferrobase_log::LogRoutes::new(false), convert_worker(), seams, Arc::new(clock.clone()));
    (Arc::new(shard), clock)
}

fn shard() -> (Arc<Shard>, TestClock) {
    shard_with(ShardSeams::default())
}

/// `future` within the guard.
async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what}: no end within the guard"))
}

/// Opens `org` in `shard`, and makes [`USER`], the owner of each note.
async fn open(shard: &Shard, org: &Org) -> Arc<OrgApp> {
    guarded("the open", shard.open(org.request())).await.unwrap_or_else(|error| panic!("the open of {}: {error}", org.name));
    org.token().await;
    shard.app(&org.org()).unwrap()
}

/// Stops `shard` in order: each org of a test closes before the test ends.
async fn stop(shard: &Shard) {
    guarded("the stop", shard.stop()).await.unwrap();
}

/// The status, the `Retry-After` header and the JSON body of an answer.
#[derive(Debug)]
struct Answer {
    status: u16,
    retry_after: Option<String>,
    body: Value,
}

impl Answer {
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or("none")
    }
}

async fn answer_of(response: axum::response::Response) -> Answer {
    let status = response.status().as_u16();
    let retry_after = response.headers().get("retry-after").map(|value| value.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "text": String::from_utf8_lossy(&bytes) }));
    Answer { status, retry_after, body }
}

/// A JSON request to `path` with the headers `headers`.
fn json_request(method: &str, path: &str, headers: &[(&str, &str)], body: Option<&Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path).header("host", "localhost");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = match body {
        Some(body) => builder.header("content-type", "application/json").body(Body::from(body.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(PEER)));
    request
}

/// An HTTP request of the org `app` through `OrgApp::serve`.
async fn serve(app: &OrgApp, request: Request<Body>) -> Answer {
    answer_of(guarded("the request", app.serve(request)).await).await
}

/// A write of the note `name` through the route of the fixture.
async fn write_note(app: &OrgApp, name: &str) -> Answer {
    let body = json!({ "id": test_id(name), "owner": test_id(USER) });
    serve(app, json_request("POST", "/api/notes/ro/note", &[], Some(&body))).await
}

/// A read through the route of the fixture: it passes in each mode.
fn read_request() -> Request<Body> {
    json_request("GET", &format!("/api/notes/ro/note/{}", test_id("none")), &[], None)
}

/// A request of the config socket.
async fn config(shard: &Arc<Shard>, path: &str, org: Option<&str>, body: &Value) -> Answer {
    let headers: Vec<(&str, &str)> = org.map(|org| ("Ferrobase-Org", org)).into_iter().collect();
    let request = json_request("POST", path, &headers, Some(body));
    answer_of(guarded("the config request", config_router(Arc::clone(shard)).oneshot(request)).await.unwrap()).await
}

/// Resolves when the read-only mode of `app` is on.
async fn read_only_on(app: &OrgApp) {
    let mut on = app.read_only().unwrap().watch();
    guarded("the read-only mode", on.wait_for(|on| *on)).await.unwrap();
}

/// Polls `future` one time.
async fn poll_once<F: Future>(future: &mut Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

/// Starts a request of `app` that the test holds in flight, and waits until it is held (the `held`-th one).
async fn hold_request(app: &Arc<OrgApp>, held: usize) -> tokio::task::JoinHandle<Answer> {
    let serving = Arc::clone(app);
    let request = ferrobase_log::spawn(async move { serve(&serving, json_request("GET", HOLD_PATH_FOR_TESTS, &[], None)).await });
    guarded("the hold of the request", app.held_requests_for_tests(held)).await;
    request
}

/// Starts the close of `org` with `drain`, and waits until the drain waits on the clock: the mode is on and the drain
/// is the one wait on the clock. Panics when the close ends first (it did not wait for the request in flight).
async fn close_until_drain(
    shard: &Arc<Shard>,
    app: &OrgApp,
    clock: &TestClock,
    org: &Org,
    drain: Duration,
) -> tokio::task::JoinHandle<Result<(), ferrobase::shard::ShardError>> {
    let closing = {
        let (shard, org) = (Arc::clone(shard), org.org());
        ferrobase_log::spawn(async move { shard.close(&org, drain).await })
    };
    read_only_on(app).await;
    let mut closing = closing;
    tokio::select! {
        biased;
        ended = &mut closing => panic!("the close ended before its drain waited: {ended:?}"),
        () = guarded("the wait of the drain", clock.sleeping(1)) => {}
    }
    closing
}

/// C1 (ruling 13): the close waits for a request in flight. First the request ends inside the drain: the close goes on
/// at once, with no move of the clock. Then a request outlives the drain: the close goes on when the clock reaches the
/// drain, and the request is still held. Mutation: no drain → the close ends before its drain waits (the panic of
/// `close_until_drain`); a drain that ignores its end → the second close ends only at the guard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_drains_in_flight_requests() {
    let (shard, clock) = shard();
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let app = open(&shard, &acme).await;
    let held = hold_request(&app, 1).await;
    let closing = close_until_drain(&shard, &app, &clock, &acme, Duration::from_secs(10)).await;
    assert_eq!(app.in_flight(), 1, "the held request is in flight");
    assert!(!closing.is_finished(), "the close waits for the request");
    app.release_request_for_tests();
    assert_eq!(guarded("the held request", held).await.unwrap().status, 200);
    guarded("the close", closing).await.unwrap().unwrap();
    assert!(shard.app(&acme.org()).is_none(), "the slot of the closed org goes");
    let app = open(&shard, &beta).await;
    let held = hold_request(&app, 1).await;
    let closing = close_until_drain(&shard, &app, &clock, &beta, Duration::from_secs(5)).await;
    clock.advance(Duration::from_secs(5));
    guarded("the close at the end of the drain", closing).await.unwrap().unwrap();
    assert!(!held.is_finished(), "the request is still held when the drain ends");
    app.release_request_for_tests();
    assert_eq!(guarded("the held request", held).await.unwrap().status, 200);
    stop(&shard).await;
}

/// A sync socket of [`USER`] on the router of `app`, served on a loopback listener of port 0.
async fn socket_of(app: &OrgApp, org: &Org) -> Client {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = app.router();
    ferrobase_log::spawn(async move {
        let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    let token = org.token().await;
    let (client, ready) = Client::connect_with_token_resuming(port, &token, None).await;
    assert_eq!(ready["t"], "ready", "{}: {ready}", org.name);
    client
}

/// The close code of `client`, after the frames that came before the close (the commits of earlier writes).
async fn close_code_after_frames(client: &mut Client) -> Option<u16> {
    loop {
        if let Err(code) = client.next_or_close().await {
            return code;
        }
    }
}

/// C2 (ruling 13), in both directions: the sync socket of the closed org gets 1012 ("service restart"); the socket of
/// the other org answers a `ping` after it, and its HTTP requests still pass. First acme closes while beta stays, then
/// acme opens again and beta closes while acme stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_sends_1012_and_other_orgs_stay() {
    assert_eq!(ferrobase_sync::server::CLOSE_SERVICE_RESTART, 1012);
    let (shard, _clock) = shard();
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let acme_app = open(&shard, &acme).await;
    let beta_app = open(&shard, &beta).await;
    let mut acme_socket = socket_of(&acme_app, &acme).await;
    let mut beta_socket = socket_of(&beta_app, &beta).await;
    guarded("the close", shard.close(&acme.org(), Duration::from_secs(10))).await.unwrap();
    assert_eq!(close_code_after_frames(&mut acme_socket).await, Some(1012), "acme");
    assert_eq!(beta_socket.next_ping().await, json!({"t": "pong"}), "the socket of beta stays");
    assert_eq!(serve(&beta_app, read_request()).await.status, 200, "the requests of beta pass");
    assert_eq!(write_note(&beta_app, "beta-after").await.status, 200, "beta takes writes");
    let acme_app = open(&shard, &acme).await;
    let mut acme_socket = socket_of(&acme_app, &acme).await;
    guarded("the close", shard.close(&beta.org(), Duration::from_secs(10))).await.unwrap();
    assert_eq!(close_code_after_frames(&mut beta_socket).await, Some(1012), "beta");
    assert_eq!(acme_socket.next_ping().await, json!({"t": "pong"}), "the socket of acme stays");
    assert_eq!(serve(&acme_app, read_request()).await.status, 200, "the requests of acme pass");
    assert_eq!(write_note(&acme_app, "acme-after").await.status, 200, "acme takes writes");
    stop(&shard).await;
}

/// C3 (ruling 13): while the close drains, each new request of the org gets 503 with `Retry-After: 1` and the code
/// `closing`, and its state is `closing`; the other org answers. The twin: the same request passes before the close.
/// Mutation: no closing mark in `OrgApp::serve` → the request reaches the router.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_during_close_get_503_retry_after_1() {
    let (shard, clock) = shard();
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let app = open(&shard, &acme).await;
    let beta_app = open(&shard, &beta).await;
    assert_eq!(serve(&app, read_request()).await.status, 200, "the twin: before the close");
    let held = hold_request(&app, 1).await;
    let closing = close_until_drain(&shard, &app, &clock, &acme, Duration::from_secs(10)).await;
    let refused = serve(&app, read_request()).await;
    assert_eq!((refused.status, refused.retry_after.as_deref(), refused.code()), (503, Some("1"), "closing"), "{refused:?}");
    let states: Vec<(String, Value)> = shard.orgs().into_iter().map(|org| (org.org, serde_json::to_value(org.state).unwrap())).collect();
    assert_eq!(states, [("acme".to_string(), json!("closing")), ("beta".to_string(), json!("open"))]);
    assert_eq!(serve(&beta_app, read_request()).await.status, 200, "the other org answers");
    // The review I4: the read-only mode and the snapshot of a closing org are `not_open`.
    let target = ferrobase_testlog::private_tempdir();
    for (path, body) in [("/org/read-only", json!({"on": false})), ("/org/snapshot", json!({"dir": target.path()}))] {
        let answer = config(&shard, path, Some("acme"), &body).await;
        assert_eq!((answer.status, answer.code()), (404, "not_open"), "{path}: {answer:?}");
    }
    assert!(app.read_only().unwrap().is_on(), "the closing org stays read-only");
    app.release_request_for_tests();
    guarded("the held request", held).await.unwrap();
    guarded("the close", closing).await.unwrap().unwrap();
    stop(&shard).await;
}

/// C4 (ruling 14): `POST /org/read-only {on: true}` with the header of the org turns the mode on: a write is refused
/// with 503 `read_only` and `Retry-After: 2`, a read passes; `{on: false}` takes writes again. The answer has the
/// sequence number. A request with no header, two headers, a bad name or an org that is not open is refused; the twin
/// is the request with one header (in upper case: a header name has no case).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_after_read_only_is_refused() {
    let (shard, _clock) = shard();
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    assert_eq!(write_note(&app, "before").await.status, 200, "the twin: a write before the mode");
    let on = json!({"on": true});
    let none = config(&shard, "/org/read-only", None, &on).await;
    assert_eq!((none.status, none.code()), (400, "invalid_request"), "{none:?}");
    let mut two = json_request("POST", "/org/read-only", &[("Ferrobase-Org", "acme"), ("ferrobase-org", "acme")], Some(&on));
    two.extensions_mut().insert(ConnectInfo(SocketAddr::from(PEER)));
    let two = answer_of(config_router(Arc::clone(&shard)).oneshot(two).await.unwrap()).await;
    assert_eq!((two.status, two.code()), (400, "invalid_request"), "{two:?}");
    let bad = config(&shard, "/org/read-only", Some("Acme!"), &on).await;
    assert_eq!((bad.status, bad.code()), (400, "invalid_org"), "{bad:?}");
    let unknown = config(&shard, "/org/read-only", Some("other"), &on).await;
    assert_eq!((unknown.status, unknown.code()), (404, "not_open"), "{unknown:?}");
    assert!(!app.read_only().unwrap().is_on(), "no refused request turned the mode on");
    let entered = config(&shard, "/org/read-only", Some("ACME"), &on).await;
    assert_eq!(entered.status, 400, "a header value is the name of the org, in lower case: {entered:?}");
    let entered = config(&shard, "/org/read-only", Some("acme"), &on).await;
    assert_eq!(entered.status, 200, "{entered:?}");
    assert_eq!(entered.body["readOnly"], true);
    assert!(entered.body["seq"].as_u64().is_some_and(|seq| seq > 0), "{entered:?}");
    let refused = write_note(&app, "during").await;
    assert_eq!((refused.status, refused.retry_after.as_deref(), refused.code()), (503, Some("2"), "read_only"), "{refused:?}");
    assert_eq!(serve(&app, read_request()).await.status, 200, "a read passes in the mode");
    let left = config(&shard, "/org/read-only", Some("acme"), &json!({"on": false})).await;
    assert_eq!((left.status, &left.body), (200, &json!({"readOnly": false})), "{left:?}");
    assert_eq!(write_note(&app, "after").await.status, 200, "a write after the leave");
    stop(&shard).await;
}

/// The names of the files of `dir`, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// C5 (ruling 15): a snapshot needs the read-only mode (`not_read_only`, and nothing is written). The twin: after the
/// enter, the copy holds one file for each database (no secret file, also with a `secret.key.new` of a key rotation in
/// the data directory), opens, has the notes of the moment and the sequence number of the answer. A directory that is
/// not of mode 0700, not empty or not absolute is refused. Mutation: no check of the mode → the first snapshot is 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_needs_read_only() {
    let (shard, _clock) = shard();
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    for name in ["one", "two"] {
        assert_eq!(write_note(&app, name).await.status, 200);
    }
    std::fs::write(acme.data.path().join("secret.key.new"), "a key of a rotation").unwrap();
    // A stray file of the directory of the databases is not a database of the org (the review M6).
    std::fs::write(acme.data.path().join("db/stray.sqlite"), "").unwrap();
    let target = ferrobase_testlog::private_tempdir();
    let body = json!({"dir": target.path()});
    let refused = config(&shard, "/org/snapshot", Some("acme"), &body).await;
    assert_eq!((refused.status, refused.code()), (409, "not_read_only"), "{refused:?}");
    assert!(names_in(target.path()).is_empty(), "a refused snapshot writes nothing");
    let entered = config(&shard, "/org/read-only", Some("acme"), &json!({"on": true})).await;
    assert_eq!(entered.status, 200, "{entered:?}");
    let open_dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(open_dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let full = ferrobase_testlog::private_tempdir();
    std::fs::write(full.path().join("file"), "").unwrap();
    for (what, dir) in [("mode 0755", json!(open_dir.path())), ("not empty", json!(full.path())), ("relative", json!("snap"))] {
        let answer = config(&shard, "/org/snapshot", Some("acme"), &json!({"dir": dir})).await;
        assert_eq!((answer.status, answer.code()), (400, "invalid_request"), "{what}: {answer:?}");
    }
    let copied = config(&shard, "/org/snapshot", Some("acme"), &body).await;
    assert_eq!(copied.status, 200, "{copied:?}");
    assert_eq!(copied.body["seq"], entered.body["seq"], "the copy is of the moment of the enter: {copied:?}");
    assert_eq!(copied.body["files"], json!(["data.sqlite", "logs.sqlite"]), "{copied:?}");
    assert_eq!(names_in(target.path()), ["data.sqlite", "logs.sqlite"], "one file of each database, and no secret file");
    let read_only = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = ferrobase_data::connection::open_with_flags(target.path().join("data.sqlite"), read_only).unwrap();
    let ids: Vec<String> = conn
        .prepare("SELECT id FROM notes_notes ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut expected = vec![test_id("one"), test_id("two")];
    expected.sort();
    assert_eq!(ids, expected, "the copy has the notes of the moment");
    let seq: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |row| row.get(0)).unwrap();
    assert_eq!(Some(u64::try_from(seq).unwrap()), copied.body["seq"].as_u64());
    let logs = ferrobase_data::connection::open_with_flags(target.path().join("logs.sqlite"), read_only).unwrap();
    let integrity: String = logs.query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
    assert_eq!(integrity, "ok", "the copy of the log database opens");
    stop(&shard).await;
}

/// Opens `org` in a new shard and turns its read-only mode on.
async fn read_only_org(seams: ShardSeams) -> (Arc<Shard>, Org, Arc<OrgApp>) {
    let (shard, _clock) = shard_with(seams);
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    let entered = config(&shard, "/org/read-only", Some("acme"), &json!({"on": true})).await;
    assert_eq!(entered.status, 200, "{entered:?}");
    (shard, acme, app)
}

/// A snapshot into `dir` of the org `acme`.
async fn snapshot_into(shard: &Arc<Shard>, dir: &Path) -> Answer {
    config(shard, "/org/snapshot", Some("acme"), &json!({"dir": dir})).await
}

/// The review I4: a snapshot directory that is a link to a good directory is refused. The twin: the target of the link
/// itself. Mutation: no `O_NOFOLLOW` → the link is copied into.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_dir_that_is_a_link_is_refused() {
    let (shard, _acme, _app) = read_only_org(ShardSeams::default()).await;
    let (target, links) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let link = links.path().join("link");
    std::os::unix::fs::symlink(target.path(), &link).unwrap();
    let refused = snapshot_into(&shard, &link).await;
    assert_eq!((refused.status, refused.code()), (400, "invalid_request"), "{refused:?}");
    assert!(names_in(target.path()).is_empty(), "nothing is written through the link");
    assert_eq!(snapshot_into(&shard, target.path()).await.status, 200, "the twin: the target itself");
    stop(&shard).await;
}

/// The review I4: a snapshot "directory" that is a file (of mode 0700) is refused as not a directory. The twin is the
/// good directory of `a_snapshot_dir_that_is_a_link_is_refused`. Mutation: no `O_DIRECTORY` → the refusal comes later,
/// with another text.
///
/// Not tested here: a directory of another user (a test runs as one user and cannot make a file of another uid without
/// root), and a directory on another file system (a test has no second file system that it may use). Each check is one
/// comparison of the `fstat` of the directory (`check_snapshot_dir`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_dir_that_is_a_file_is_refused() {
    let (shard, _acme, _app) = read_only_org(ShardSeams::default()).await;
    let parent = ferrobase_testlog::private_tempdir();
    let file = parent.path().join("file");
    std::fs::write(&file, "").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
    let refused = snapshot_into(&shard, &file).await;
    assert_eq!((refused.status, refused.code()), (400, "invalid_request"), "{refused:?}");
    let message = refused.body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("cannot be read as a directory that is not a link"), "{message}");
    stop(&shard).await;
}

/// The review I3 (ruling): a snapshot directory in the data directory of the org itself, or of another open org, is
/// refused. The twin: a private directory outside each data directory (C5). Mutation: no check of the data
/// directories → the copy lands in the data directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_dir_in_a_data_dir_is_refused() {
    let (shard, acme, _app) = read_only_org(ShardSeams::default()).await;
    let beta = Org::new("beta");
    open(&shard, &beta).await;
    for (what, org) in [("its own data directory", &acme), ("the data directory of another org", &beta)] {
        let inside = ferrobase_testlog::private_tempdir_in(org.data.path());
        std::fs::set_permissions(inside.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let refused = snapshot_into(&shard, inside.path()).await;
        assert_eq!((refused.status, refused.code()), (400, "invalid_request"), "{what}: {refused:?}");
        assert!(names_in(inside.path()).is_empty(), "{what}: nothing is written");
    }
    stop(&shard).await;
}

/// The Task 6 ruling M4: the close of an org cancels a snapshot copy that runs, and the snapshot answers `closing`; the
/// close does not wait for the copy. The twin: C5, where no close comes. Mutation: the mark of the close does not set
/// the cancel flag of the copy → the snapshot answers 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_cancels_a_running_snapshot() {
    let (shard, acme, _app) = read_only_org(ShardSeams { hold_snapshots: true, ..ShardSeams::default() }).await;
    let target = ferrobase_testlog::private_tempdir();
    let copying = {
        let (shard, dir) = (Arc::clone(&shard), target.path().to_path_buf());
        ferrobase_log::spawn(async move { snapshot_into(&shard, &dir).await })
    };
    guarded("the hold of the snapshot", shard.snapshots_held_for_tests(1)).await;
    guarded("the close", shard.close(&acme.org(), Duration::from_secs(10))).await.unwrap();
    let cancelled = guarded("the snapshot", copying).await.unwrap();
    assert_eq!((cancelled.status, cancelled.code()), (503, "closing"), "{cancelled:?}");
    stop(&shard).await;
}

/// The Task 6 ruling M1: a close of an org whose boot runs awaits the boot, then closes the org. Mutation: the close
/// reads only the open slots → `not_open` at once, and the org stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_of_a_booting_org_closes_it_after_the_boot() {
    let (shard, _clock) = shard_with(ShardSeams { hold_boots: true, ..ShardSeams::default() });
    let acme = Org::new("acme");
    let opening = {
        let (shard, request) = (Arc::clone(&shard), acme.request());
        ferrobase_log::spawn(async move { shard.open(request).await })
    };
    guarded("the hold of the boot", shard.boots_held_for_tests(1)).await;
    let org = acme.org();
    let closing = shard.close(&org, Duration::from_secs(10));
    tokio::pin!(closing);
    assert!(poll_once(&mut closing).await.is_pending(), "the close waits for the boot");
    shard.release_boot_for_tests();
    guarded("the open", opening).await.unwrap().unwrap();
    guarded("the close", closing).await.unwrap();
    assert!(shard.orgs().is_empty(), "the org closed after its boot");
    stop(&shard).await;
}

/// The Task 6 ruling K0: a close whose hooks pass their limit turns the mode on all the same, and drains with writes
/// refused. The twin: `/org/read-only` with the same hook fails and leaves the mode off
/// (`a_hook_past_its_limit_fails_the_enter_and_the_mode_stays_off`). Mutation: the close fails its enter as
/// `/org/read-only` does → a write during the drain passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_past_the_hook_limit_drains_with_the_mode_on() {
    let (shard, clock) = shard();
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    let (called, mut calls) = tokio::sync::mpsc::unbounded_channel();
    app.read_only().unwrap().on_enter(Box::new(move || {
        let _ = called.send(());
        Box::pin(std::future::pending())
    }));
    let held = hold_request(&app, 1).await;
    let closing = {
        let (shard, org) = (Arc::clone(&shard), acme.org());
        ferrobase_log::spawn(async move { shard.close(&org, Duration::from_secs(10)).await })
    };
    guarded("the hook", calls.recv()).await.unwrap();
    guarded("the wait of the limit", clock.sleeping(1)).await;
    clock.advance(ferrobase::shard::READ_ONLY_HOOKS_LIMIT);
    // The next wait on the clock is the drain, which comes after the enter.
    guarded("the wait of the drain", clock.sleeping(1)).await;
    assert!(app.read_only().unwrap().is_on(), "the mode is on during the drain");
    // The router of the org, past the closing mark of `OrgApp::serve`: the write meets the writer itself.
    let body = json!({ "id": test_id("during-drain"), "owner": test_id(USER) });
    let response = app.router().oneshot(json_request("POST", "/api/notes/ro/note", &[], Some(&body))).await.unwrap();
    let refused = answer_of(response).await;
    assert_eq!((refused.status, refused.code()), (503, "read_only"), "{refused:?}");
    app.release_request_for_tests();
    guarded("the held request", held).await.unwrap();
    guarded("the close", closing).await.unwrap().unwrap();
    stop(&shard).await;
}

/// C7 (ruling 13): `POST /shard/close` closes an org with `{closed: true}`, and the org opens again on its data
/// directory and takes writes. A drain above 60 s is refused, and the close of an org that is not open is `not_open`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_closed_org_opens_again() {
    let (shard, _clock) = shard();
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    assert_eq!(write_note(&app, "first").await.status, 200);
    drop(app);
    let long = config(&shard, "/shard/close", None, &json!({"org": "acme", "drainMs": 60_001})).await;
    assert_eq!((long.status, long.code()), (400, "invalid_request"), "{long:?}");
    let closed = config(&shard, "/shard/close", None, &json!({"org": "acme"})).await;
    assert_eq!((closed.status, &closed.body), (200, &json!({"closed": true})), "{closed:?}");
    assert!(shard.orgs().is_empty());
    let again = config(&shard, "/shard/close", None, &json!({"org": "acme", "drainMs": 0})).await;
    assert_eq!((again.status, again.code()), (404, "not_open"), "{again:?}");
    let reopened = config(&shard, "/shard/open", None, &acme.body()).await;
    assert_eq!((reopened.status, &reopened.body), (200, &json!({"opened": true})), "{reopened:?}");
    let app = shard.app(&acme.org()).unwrap();
    assert_eq!(write_note(&app, "second").await.status, 200, "the org opened again takes writes");
    stop(&shard).await;
}

/// A carried item of Task 2: a hook of the read-only mode past its limit fails the enter (`read_only_failed`), and the
/// mode stays off cleanly: the app is not held and a write passes. Mutation: no undo of the hold → the app stays held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hook_past_its_limit_fails_the_enter_and_the_mode_stays_off() {
    let (shard, clock) = shard();
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    // The hook tells each run: the limit sleeps from before the hold, so the test waits for the hook, not for the sleep.
    let (called, mut calls) = tokio::sync::mpsc::unbounded_channel();
    app.read_only().unwrap().on_enter(Box::new(move || {
        let _ = called.send(());
        Box::pin(std::future::pending())
    }));
    let entering = {
        let shard = Arc::clone(&shard);
        ferrobase_log::spawn(async move { config(&shard, "/org/read-only", Some("acme"), &json!({"on": true})).await })
    };
    guarded("the hook", calls.recv()).await.unwrap();
    guarded("the wait of the limit", clock.sleeping(1)).await;
    assert!(app.read_only().unwrap().is_held(), "the hooks run with the hold");
    clock.advance(ferrobase::shard::READ_ONLY_HOOKS_LIMIT);
    let failed = guarded("the enter", entering).await.unwrap();
    assert_eq!((failed.status, failed.code()), (500, "read_only_failed"), "{failed:?}");
    let read_only = app.read_only().unwrap();
    assert!(!read_only.is_held() && !read_only.is_on(), "the mode stays off");
    assert_eq!(write_note(&app, "after-limit").await.status, 200, "a write passes");
    // The enter of the close meets the same hook: the stop goes on at the limit too.
    let stopping = {
        let shard = Arc::clone(&shard);
        ferrobase_log::spawn(async move { shard.stop().await })
    };
    guarded("the hook of the close", calls.recv()).await.unwrap();
    guarded("the wait of the limit of the close", clock.sleeping(1)).await;
    clock.advance(ferrobase::shard::READ_ONLY_HOOKS_LIMIT);
    guarded("the stop", stopping).await.unwrap().unwrap();
}

/// A carried item of Task 2: the enters and the leaves of one org run one at a time. A leave that comes while the
/// hooks of an enter run waits for the end of the enter, so the mode is off at the end (the last request wins).
/// Mutation: no lock of the mode → the leave ends first and the enter turns the mode on after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enters_and_leaves_of_one_org_run_one_at_a_time() {
    let (shard, _clock) = shard();
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    let (called, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let hook_gate = Arc::clone(&gate);
    app.read_only().unwrap().on_enter(Box::new(move || {
        let (called, gate) = (called.clone(), Arc::clone(&hook_gate));
        Box::pin(async move {
            let _ = called.send(());
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        })
    }));
    let entering = {
        let shard = Arc::clone(&shard);
        ferrobase_log::spawn(async move { shard.set_read_only(&OrgName::parse("acme").unwrap(), true).await })
    };
    guarded("the hook", calls.recv()).await.unwrap();
    let org = acme.org();
    let leaving = shard.set_read_only(&org, false);
    tokio::pin!(leaving);
    assert!(poll_once(&mut leaving).await.is_pending(), "the leave waits for the enter that runs");
    gate.add_permits(1);
    assert!(guarded("the enter", entering).await.unwrap().unwrap().is_some());
    assert_eq!(guarded("the leave", leaving).await.unwrap(), None);
    let read_only = app.read_only().unwrap();
    assert!(!read_only.is_on() && !read_only.is_held(), "the leave came last");
    let after = write_note(&app, "after").await;
    assert_eq!(after.status, 200, "{after:?}");
    // The enter of the close runs the hook again.
    gate.add_permits(1);
    stop(&shard).await;
}

/// The review I4: a request of the read-only mode or of a snapshot is `not_open` after the mark of a close, in both
/// layers. (a) A leave and a snapshot that passed the slot check before the mark, and wait for the lock of the mode
/// behind an enter whose hook runs, are `not_open` when they get the lock. Mutation: no closing check under the lock of
/// the mode (`OrgApp::set_read_only`, `OrgApp::with_read_only`) → the leave is `Ok` and the snapshot is `closing`. (b) A
/// new enter after the mark is `not_open` at once, and does not wait for the lock. Mutation: the slot check lets a
/// closing org pass (`Shard::open_app`) → the enter waits for the lock. The twin: a leave behind an enter with no close
/// is `Ok` (`enters_and_leaves_of_one_org_run_one_at_a_time`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mode_requests_after_the_mark_of_a_close_are_not_open() {
    let (shard, _clock) = shard();
    let acme = Org::new("acme");
    let app = open(&shard, &acme).await;
    let (called, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let hook_gate = Arc::clone(&gate);
    app.read_only().unwrap().on_enter(Box::new(move || {
        let (called, gate) = (called.clone(), Arc::clone(&hook_gate));
        Box::pin(async move {
            let _ = called.send(());
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        })
    }));
    let org = acme.org();
    let entering = {
        let (shard, org) = (Arc::clone(&shard), org.clone());
        ferrobase_log::spawn(async move { shard.set_read_only(&org, true).await })
    };
    guarded("the hook", calls.recv()).await.unwrap();
    let target = ferrobase_testlog::private_tempdir();
    let leaving = shard.set_read_only(&org, false);
    let copying = shard.snapshot(&org, target.path());
    tokio::pin!(leaving, copying);
    assert!(poll_once(&mut leaving).await.is_pending(), "the leave waits for the lock of the mode");
    assert!(poll_once(&mut copying).await.is_pending(), "the snapshot waits for the lock of the mode");
    let closing = shard.close(&org, Duration::from_secs(10));
    tokio::pin!(closing);
    assert!(poll_once(&mut closing).await.is_pending(), "the close waits for the lock of the mode");
    assert!(app.is_closing(), "the first poll of the close marks the org");
    let late = shard.set_read_only(&org, true);
    tokio::pin!(late);
    let late = poll_once(&mut late).await.map(|entered| entered.map_err(|error| error.code));
    assert_eq!(late, Poll::Ready(Err(ShardCode::NotOpen)), "a new enter after the mark");
    // One permit for the enter that runs, one for the enter of the close.
    gate.add_permits(2);
    assert!(guarded("the enter", entering).await.unwrap().unwrap().is_some());
    assert_eq!(guarded("the leave", leaving).await.map_err(|error| error.code), Err(ShardCode::NotOpen));
    assert_eq!(guarded("the snapshot", copying).await.err().map(|error| error.code), Some(ShardCode::NotOpen));
    assert!(names_in(target.path()).is_empty(), "the refused snapshot writes nothing");
    guarded("the close", closing).await.unwrap();
    stop(&shard).await;
}

/// A carried item of Tasks 1 and 5: the shard watches the writer of each org. When the writer of an org dies, the shard
/// fails as after a failed stop (ruling 10): `failed` resolves, and its stop closes the other org. The twin: the close
/// of an org in order does not fail the shard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_writer_fails_the_shard() {
    let (shard, _clock) = shard();
    let (acme, beta, gamma) = (Org::new("acme"), Org::new("beta"), Org::new("gamma"));
    open(&shard, &gamma).await;
    guarded("the close", shard.close(&gamma.org(), Duration::from_secs(1))).await.unwrap();
    assert!(!shard.has_failed(), "the end of the writer at a close is not a failure");
    let app = open(&shard, &acme).await;
    open(&shard, &beta).await;
    app.kill_writer_for_tests();
    guarded("the failure of the shard", shard.failed()).await;
    assert!(shard.has_failed());
    let _ = guarded("the stop", shard.stop()).await;
    assert!(shard.orgs().is_empty(), "the stop closed each org");
    let opened = shard.open(beta.request()).await;
    assert_eq!(opened.map_err(|error| error.code), Err(ShardCode::Stopping));
}

/// A carried item of Task 5: the stop waits for a boot that runs for up to the drain of the stop on the clock, then
/// closes the orgs. The boot that ends later closes its own instance, and its open answers `stopping`. The review M2: a
/// boot that did not end in the wait makes the stop fail (exit 70), since the process may end before that close.
/// Mutation: the late boot is not counted → the stop is `Ok`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stop_bounds_its_wait_for_a_boot() {
    let (shard, clock) = shard_with(ShardSeams { hold_boots: true, ..ShardSeams::default() });
    let acme = Org::new("acme");
    let opening = {
        let (shard, request) = (Arc::clone(&shard), acme.request());
        ferrobase_log::spawn(async move { shard.open(request).await })
    };
    guarded("the hold of the boot", shard.boots_held_for_tests(1)).await;
    let stopping = {
        let shard = Arc::clone(&shard);
        ferrobase_log::spawn(async move { shard.stop().await })
    };
    guarded("the wait of the stop", clock.sleeping(1)).await;
    clock.advance(Duration::from_millis(ferrobase::shard::protocol::DEFAULT_DRAIN_MS));
    let stopped = guarded("the stop", stopping).await.unwrap();
    assert_eq!(stopped.map_err(|error| error.code), Err(ShardCode::StopFailed));
    shard.release_boot_for_tests();
    let opened = guarded("the open", opening).await.unwrap();
    assert_eq!(opened.map_err(|error| error.code), Err(ShardCode::Stopping));
    assert!(shard.orgs().is_empty());
    assert!(!shard.has_failed(), "the boot closed its own instance in order");
}

/// The lines that a child wrote to stderr, as they come.
#[derive(Clone, Default)]
struct Lines(Arc<(Mutex<Vec<String>>, Condvar)>);

impl Lines {
    fn read(pipe: impl std::io::Read + Send + 'static) -> Lines {
        let lines = Lines::default();
        let writer = lines.clone();
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(pipe).lines() {
                let Ok(line) = line else { break };
                let (list, changed) = &*writer.0;
                list.lock().unwrap_or_else(PoisonError::into_inner).push(line);
                changed.notify_all();
            }
        });
        lines
    }

    fn count(&self, needles: &[&str]) -> usize {
        let (list, _) = &*self.0;
        list.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|line| needles.iter().all(|needle| line.contains(needle))).count()
    }

    fn text(&self) -> String {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner).join("\n")
    }

    /// Waits for a line that holds each of `needles`; the wait ends at `HANG_GUARD` with a failure.
    fn wait_for(&self, needles: &[&str]) {
        let (list, changed) = &*self.0;
        let list = list.lock().unwrap_or_else(PoisonError::into_inner);
        let (list, timeout) = changed
            .wait_timeout_while(list, HANG_GUARD, |list| !list.iter().any(|line| needles.iter().all(|needle| line.contains(needle))))
            .unwrap_or_else(PoisonError::into_inner);
        assert!(!timeout.timed_out(), "no line with {needles:?} in the stderr of the shard:\n{}", list.join("\n"));
    }
}

/// A shard in a child process.
struct ShardChild {
    child: Child,
    stderr: Lines,
    _sockets: tempfile::TempDir,
    config: PathBuf,
}

impl ShardChild {
    /// Starts `ferrobase shard` with the environment `env` and waits for its ready line.
    fn start(env: &[(&str, &str)]) -> ShardChild {
        ShardChild::start_with(env, &[])
    }

    /// Starts `ferrobase shard` with the environment `env` and the arguments `more`, and waits for its ready line.
    fn start_with(env: &[(&str, &str)], more: &[&str]) -> ShardChild {
        let sockets = ferrobase_testlog::private_tempdir();
        let paths = ["config.sock", "http.sock", "listen.sock"].map(|name| sockets.path().join(name));
        let mut args = vec!["shard".to_string()];
        for (flag, path) in ["--config-socket", "--http-socket", "--listen-socket"].iter().zip(&paths) {
            args.push((*flag).to_string());
            args.push(path.to_str().unwrap().to_string());
        }
        args.extend(more.iter().map(|arg| (*arg).to_string()));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut command = ferrobase(&args);
        command.envs(env.iter().copied());
        let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = Lines::read(child.stderr.take().unwrap());
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.contains("\"event\":\"ready\""), "no ready line: {line:?}\n{}", stderr.text());
        let [config, _, _] = paths;
        ShardChild { child, stderr, _sockets: sockets, config }
    }

    /// A request on the config socket: the status and the JSON body.
    fn request(&self, path: &str, body: &Value) -> (u16, Value) {
        let mut stream = UnixStream::connect(&self.config).unwrap();
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let body = body.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nhost: shard\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or_else(|| panic!("no answer: {answer:?}\n{}", self.stderr.text()));
        (head.split(' ').nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap())
    }

    fn wait(&mut self) -> std::process::ExitStatus {
        wait_guarded(&mut self.child).unwrap_or_else(|message| panic!("{message}\n{}", self.stderr.text()))
    }

    fn terminate(&mut self) -> std::process::ExitStatus {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
        self.wait()
    }
}

impl Drop for ShardChild {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if let Ok(pid) = i32::try_from(self.child.id()) {
            let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM);
        }
        let _ = wait_guarded(&mut self.child);
    }
}

/// C6 (ruling 10): a close whose stop fails (the stop fault of `test_hooks.rs`) answers `stop_failed`, and the shard
/// closes its other org and exits 70 by itself. The twin: with no fault, the close answers `{closed: true}`, the other
/// org stays, and SIGTERM ends the shard with 0. Mutation: the close ignores the `StopError` → the answer is
/// `{closed: true}`; the exit code ignores the failure → 0.
#[test]
fn a_failed_stop_ends_the_shard_with_70() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let mut twin = ShardChild::start(&[]);
    for org in [&acme, &beta] {
        assert_eq!(twin.request("/shard/open", &org.body()), (200, json!({"opened": true})), "{}", twin.stderr.text());
    }
    assert_eq!(twin.request("/shard/close", &json!({"org": "acme"})), (200, json!({"closed": true})), "{}", twin.stderr.text());
    assert_eq!(twin.terminate().code(), Some(0), "{}", twin.stderr.text());
    let mut shard = ShardChild::start(&[("FERROBASE_TEST_STOP_FAULT", "acme")]);
    for org in [&acme, &beta] {
        assert_eq!(shard.request("/shard/open", &org.body()), (200, json!({"opened": true})), "{}", shard.stderr.text());
    }
    let (status, answer) = shard.request("/shard/close", &json!({"org": "acme"}));
    assert_eq!((status, answer["error"]["code"].as_str()), (500, Some("stop_failed")), "{answer}");
    let exit = shard.wait();
    assert_eq!(exit.code(), Some(70), "{}", shard.stderr.text());
    assert_eq!(shard.stderr.count(&["event=\"org_stop_failed\"", "org=acme"]), 1, "{}", shard.stderr.text());
    assert_eq!(shard.stderr.count(&["event=\"org_closed\"", "org=beta"]), 1, "the other org closed:\n{}", shard.stderr.text());
}

/// Ruling 10: the answer `stop_failed` goes out before the shard exits, also when it is ready only after the stop of
/// the other orgs ended (the seam `--test-late-close-answer`). Mutation: the shard does not await the connections of its
/// config socket → no answer.
#[test]
fn the_answer_of_a_failed_close_goes_out_before_the_shard_exits() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let mut shard = ShardChild::start_with(&[("FERROBASE_TEST_STOP_FAULT", "acme")], &["--test-late-close-answer"]);
    for org in [&acme, &beta] {
        assert_eq!(shard.request("/shard/open", &org.body()), (200, json!({"opened": true})), "{}", shard.stderr.text());
    }
    let (status, answer) = shard.request("/shard/close", &json!({"org": "acme"}));
    assert_eq!((status, answer["error"]["code"].as_str()), (500, Some("stop_failed")), "{answer}");
    let exit = shard.wait();
    assert_eq!(exit.code(), Some(70), "{}", shard.stderr.text());
}

/// A long poll of the events ends when the stop of the shard ends, so that its connection does not hold the exit of the
/// shard. The clock never moves: only the stop can end the poll. Mutation: the poll waits for its events and its time
/// only → the poll is still pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stop_ends_a_poll_of_the_events() {
    let (shard, _clock) = shard();
    let acme = Org::new("acme");
    open(&shard, &acme).await;
    let name = acme.org();
    // The events that the boot sent go first.
    while {
        let mut first = std::pin::pin!(shard.next_events(&name));
        poll_once(&mut first).await.is_ready()
    } {}
    let mut poll = std::pin::pin!(shard.next_events(&name));
    assert!(poll_once(&mut poll).await.is_pending(), "no event waits");
    stop(&shard).await;
    assert!(poll_once(&mut poll).await.is_ready(), "the stop ended the poll");
}

/// The review I2: a close that panics, whose caller went away, still quarantines its org and fails the shard: the
/// shard closes its other org and exits 70 with no request that waits. The twin: C6's shard with no fault exits 0.
/// A mutation that handles the panic only in the future of the caller leaves the shard open (it fails at the guard: a
/// liveness property, ruling F6).
#[test]
fn a_panic_in_a_close_with_no_caller_ends_the_shard_with_70() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let mut shard = ShardChild::start_with(&[], &["--test-panic-close", "acme"]);
    for org in [&acme, &beta] {
        assert_eq!(shard.request("/shard/open", &org.body()), (200, json!({"opened": true})), "{}", shard.stderr.text());
    }
    let mut stream = UnixStream::connect(&shard.config).unwrap();
    let body = json!({"org": "acme"}).to_string();
    let head = format!(
        "POST /shard/close HTTP/1.1\r\nhost: shard\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    shard.stderr.wait_for(&["event=\"org_closing\"", "org=acme"]);
    drop(stream);
    let exit = shard.wait();
    assert_eq!(exit.code(), Some(70), "{}", shard.stderr.text());
    assert_eq!(shard.stderr.count(&["event=\"org_stop_failed\"", "org=acme"]), 1, "{}", shard.stderr.text());
    assert_eq!(shard.stderr.count(&["event=\"org_closed\"", "org=beta"]), 1, "the other org closed:\n{}", shard.stderr.text());
}
