//! The read-only mode of one app (plan 9-1, Task 2, ruling 14). While it is on, each write path is refused with
//! `read_only`: HTTP answers 503 with `Retry-After: 2`, and a sync `write` gets the error `read_only`. Reads still pass, no
//! job starts, and the sequence number does not move. `leave` restores each write.
//!
//! Each test opens a supervised `Instance` of a copy of the example with no JS listener, with the server code of
//! `tests/fixtures/read_only` and the Rust package `fbtest`. HTTP requests go to its router with `oneshot`; the sync
//! socket goes to the same router, served on a loopback listener of port 0. The write paths are: a route of server
//! code (`ctx.admin.db.create`), a `db.transaction` of server code, a sync `write`, a write of the Rust package
//! (`fbtest`, `system()`), and an upload.
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on an answer, a frame, the hold of the writer or a count of
//! the job runner; `HANG_GUARD` is a failure path only. Each refusal has a twin that sees the same write pass.
use crate::common;

use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::pin::Pin;
use std::task::Poll;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use common::{
    copy_dir,
    in_process::{backup_in, convert_service, org_layers, prebuilt_of},
    shard::example_copy_with_no_js_listener,
    token_for,
};
use ferrobase::{AuthServe, Embedding, Instance, InstanceSpec, Settings};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// The peer of each request through `oneshot`: a loopback address, as a shard gives it.
const PEER: ([u8; 4], u16) = ([127, 0, 0, 1], 40_000);

/// The user of the socket, the owner of each note, and the caller of the upload.
const USER: &str = "alice";

/// The answer of a refused HTTP write, as [`outcome`] gives it.
const REFUSED: &str = "503 read_only retry-after 2";

/// One open app of a test.
struct App {
    instance: Instance,
    /// The port of the loopback listener that serves the router (for the sync socket).
    port: u16,
    data: tempfile::TempDir,
    /// The app, the private directory of the supervisor and the prebuilt directory.
    _dirs: [tempfile::TempDir; 3],
    serving: tokio::task::JoinHandle<()>,
    /// An access token of [`USER`].
    token: String,
}

impl App {
    /// Closes the instance in order, and asserts that the stop had no error.
    async fn close(self) {
        self.serving.abort();
        let closed = tokio::time::timeout(HANG_GUARD, self.instance.close(1001)).await.expect("the close ends");
        assert!(closed.is_ok(), "the close stops in order: {closed:?}");
    }

    /// A socket of [`USER`] with the subscription `s1` to `notes/notes`.
    async fn socket(&self) -> Client {
        let (mut client, ready) = Client::connect_with_token_resuming(self.port, &self.token, None).await;
        assert_eq!(ready["t"], "ready", "{ready}");
        client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
        let snapshot = client.answer_of("s1").await;
        assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
        client
    }

    /// The sequence number of the last commit, read from the database file (a static statement).
    fn seq(&self) -> i64 {
        let conn = self.read();
        conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |row| row.get(0)).unwrap()
    }

    /// The state, the attempts and the error of the job `id`; `None` when the row is gone (a job that ended `Done`).
    fn job(&self, id: &str) -> Option<(String, i64, Option<String>)> {
        let conn = self.read();
        let mut statement = conn.prepare("SELECT state, attempts, error FROM _jobs WHERE id = ?1").unwrap();
        let mut rows = statement.query([id]).unwrap();
        rows.next().unwrap().map(|row| (row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap()))
    }

    fn read(&self) -> rusqlite::Connection {
        let file = ferrobase_data::database_file(&self.data.path().join("db"));
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        ferrobase_data::connection::open_with_flags(file, flags).unwrap()
    }
}

/// A copy of the example with the server code of the fixture `read_only` and the Rust package `fbtest`.
fn read_only_example() -> tempfile::TempDir {
    let app = example_copy_with_no_js_listener();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/read_only"), app.path());
    let index = app.path().join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    std::fs::write(&index, source + "import './read-only'\n").unwrap();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

/// Opens a supervised instance of [`read_only_example`], serves its router on a loopback listener, and makes [`USER`].
async fn open() -> App {
    let (app, data) = (read_only_example(), ferrobase_testlog::private_tempdir());
    // The secret of `fbtest` makes the package active. It is in the `.env` of the data directory: a test does not set an
    // environment variable of its own process.
    let env = data.path().join(".env");
    std::fs::write(&env, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
    // The public URL comes from the `set` of the supervisor (plan 9-1, ruling 7), whose env file is in its own private
    // directory; a shard never builds (ruling 2b), so the app is built first.
    let (supervisor, prebuilt) = (ferrobase_testlog::private_tempdir(), prebuilt_of(app.path()));
    let settings = Settings { backup: backup_in(data.path()), ..Settings::default() };
    let spec = InstanceSpec {
        app_dir: app.path(),
        data: data.path(),
        prebuilt: Some(prebuilt.path()),
        source_maps: false,
        settings,
        auth: AuthServe::product(),
        engine_counts: EngineCounts::new(),
        embedding: Embedding::Supervised {
            org: "acme".to_string(),
            layers: org_layers(supervisor.path(), ""),
            log_routes: ferrobase_log::LogRoutes::new(false),
            supervisor: std::sync::Arc::new(ferrobase_packages::supervisor::NoSupervisor),
            convert: convert_service(),
        },
    };
    let instance = tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends").unwrap().instance;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = instance.router();
    let serving = ferrobase_log::spawn(async move {
        let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    let at = data.path().to_path_buf();
    let token = ferrobase_log::spawn_blocking(move || token_for(&at, USER)).await.unwrap();
    App { instance, port, data, _dirs: [app, supervisor, prebuilt], serving, token }
}

/// The status, the `Retry-After` header and the JSON body of an answer.
struct Answer {
    status: u16,
    retry_after: Option<String>,
    body: Value,
}

/// Sends `request` to the router of the app.
async fn send(app: &App, mut request: Request<Body>) -> Answer {
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(PEER)));
    let response = tokio::time::timeout(HANG_GUARD, app.instance.router().oneshot(request)).await.expect("the request ends").unwrap();
    answer_of(response).await
}

async fn answer_of(response: axum::response::Response) -> Answer {
    let status = response.status().as_u16();
    let retry_after = response.headers().get("retry-after").map(|value| value.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "text": String::from_utf8_lossy(&bytes) }));
    Answer { status, retry_after, body }
}

/// A JSON request to `path`.
fn json_request(method: &str, path: &str, body: Option<&Value>) -> Request<Body> {
    let builder = Request::builder().method(method).uri(path).header("host", "localhost");
    match body {
        Some(body) => builder.header("content-type", "application/json").body(Body::from(body.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

/// `ok` for a 200, else the status, the code and the `Retry-After` of the refusal.
fn outcome(answer: &Answer) -> String {
    if answer.status == 200 {
        return "ok".to_string();
    }
    let code = answer.body["error"]["code"].as_str().unwrap_or("none");
    format!("{} {code} retry-after {}", answer.status, answer.retry_after.as_deref().unwrap_or("none"))
}

/// The body of a note of [`USER`] with the test id of `name`.
fn note_body(name: &str) -> Value {
    json!({ "id": test_id(name), "owner": test_id(USER) })
}

/// One write of each write path, each with its own id below `tag`, and the outcome of each, by path.
async fn write_each(app: &App, client: &mut Client, tag: &str) -> Vec<(&'static str, String)> {
    let route = send(app, json_request("POST", "/api/notes/ro/note", Some(&note_body(&format!("{tag}-route"))))).await;
    let transaction = send(app, json_request("POST", "/api/notes/ro/transaction", Some(&note_body(&format!("{tag}-tx"))))).await;
    let item = json!({ "id": test_id(&format!("{tag}-rust")), "title": tag });
    let rust_write = json!({ "user": null, "op": { "type": "insert", "collection": "fbtest/items", "row": item } });
    let rust = send(app, json_request("POST", "/api/fbtest/data/write", Some(&rust_write))).await;
    let upload = Request::builder()
        .method("POST")
        .uri("/api/files")
        .header("host", "localhost")
        .header("authorization", format!("Bearer {}", app.token))
        .header("x-file-name", format!("{tag}.txt"))
        .header("content-length", "5")
        .body(Body::from("hello"))
        .unwrap();
    let upload = send(app, upload).await;
    let ops = json!([{ "op": "insert", "collection": "notes/notes",
        "row": { "id": test_id(&format!("{tag}-sync")), "title": "from a socket", "private": false, "owner": test_id(USER) } }]);
    let written = client.write(&format!("{tag}-sync"), ops).await;
    let sync = if written["ok"] == true { "ok".to_string() } else { written["error"]["code"].as_str().unwrap_or("none").to_string() };
    vec![
        ("route", outcome(&route)),
        ("transaction", outcome(&transaction)),
        ("rust", outcome(&rust)),
        ("upload", outcome(&upload)),
        ("sync", sync),
    ]
}

/// The outcomes of [`write_each`] when each write passed.
fn all_ok() -> Vec<(&'static str, String)> {
    ["route", "transaction", "rust", "upload", "sync"].into_iter().map(|path| (path, "ok".to_string())).collect()
}

/// The outcomes of [`write_each`] when each write was refused with `read_only`.
fn all_refused() -> Vec<(&'static str, String)> {
    let mut refused: Vec<(&'static str, String)> =
        ["route", "transaction", "rust", "upload"].into_iter().map(|path| (path, REFUSED.to_string())).collect();
    refused.push(("sync", "read_only".to_string()));
    refused
}

/// Polls `future` one time.
async fn poll_once<F: Future>(future: &mut Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

/// Reads the frames of `client` until one that names the row `id`.
async fn frame_with(client: &mut Client, id: &str) -> Value {
    loop {
        let frame = tokio::time::timeout(HANG_GUARD, client.next()).await.expect("a frame of the row comes");
        if frame.to_string().contains(id) {
            return frame;
        }
    }
}

/// R1: in read-only mode each write path is refused with `read_only` (503 and `Retry-After: 2`; the sync error
/// `read_only`), and reads still pass. The twin: the same writes pass before the mode.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_are_refused_with_503() {
    let app = open().await;
    let mut client = app.socket().await;
    assert_eq!(write_each(&app, &mut client, "before").await, all_ok(), "each write passes before the mode");
    assert!(!app.instance.read_only().is_on());

    tokio::time::timeout(HANG_GUARD, app.instance.enter_read_only()).await.expect("the enter ends").unwrap();
    assert!(app.instance.read_only().is_on());
    assert_eq!(write_each(&app, &mut client, "during").await, all_refused(), "each write is refused in the mode");

    // Reads pass: a route, the Rust package, and a new subscription of the socket.
    let note = send(&app, json_request("GET", &format!("/api/notes/ro/note/{}", test_id("before-route")), None)).await;
    assert_eq!((note.status, note.body["note"]["title"].as_str()), (200, Some("from a route")), "{}", note.body);
    let missing = send(&app, json_request("GET", &format!("/api/notes/ro/note/{}", test_id("during-route")), None)).await;
    assert_eq!((missing.status, &missing.body["note"]), (200, &Value::Null), "the refused write made no row: {}", missing.body);
    let path = format!("/api/fbtest/data/get?collection=fbtest/items&id={}", test_id("before-rust"));
    let item = send(&app, json_request("GET", &path, None)).await;
    assert_eq!((item.status, item.body["row"]["title"].as_str()), (200, Some("before")), "{}", item.body);
    client.send(json!({"t": "sub", "id": "s2", "collection": "notes/notes", "where": null})).await;
    let snapshot = client.answer_of("s2").await;
    let ids: Vec<&str> = snapshot["rows"].as_array().unwrap().iter().filter_map(|row| row["id"].as_str()).collect();
    assert!(!ids.is_empty(), "{snapshot}");
    assert!(ids.contains(&test_id("before-sync").as_str()), "{snapshot}");
    assert!(!ids.contains(&test_id("during-sync").as_str()), "the refused sync write made no row: {snapshot}");
    app.close().await;
}

/// R2: the enter waits for the batch that the writer holds; the batch commits, and the enter answers after it with the
/// sequence number of that commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enter_waits_for_the_batch_in_progress() {
    let app = open().await;
    let before = app.seq();
    let (held, release) = app.instance.hold_next_write_for_tests("write");
    let request = json_request("POST", "/api/notes/ro/note", Some(&note_body("held")));
    let mut request = request;
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(PEER)));
    let writing = ferrobase_log::spawn(app.instance.router().oneshot(request));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the writer holds the batch").unwrap();

    let mut entering = Box::pin(app.instance.enter_read_only());
    assert!(poll_once(&mut entering.as_mut()).await.is_pending(), "the enter waits while the writer holds the batch");
    assert!(poll_once(&mut entering.as_mut()).await.is_pending(), "the enter still waits");
    assert!(!app.instance.read_only().is_on(), "the mode is not on while the batch runs");
    release.send(()).unwrap();

    let written = tokio::time::timeout(HANG_GUARD, writing).await.expect("the write ends").unwrap().unwrap();
    let written = answer_of(written).await;
    assert_eq!(outcome(&written), "ok", "the batch in progress commits: {}", written.body);
    let seq = tokio::time::timeout(HANG_GUARD, entering).await.expect("the enter ends").unwrap();
    assert!(app.instance.read_only().is_on());
    assert!(i64::try_from(seq).unwrap() > before, "the commit of the batch is before the mode: {seq} > {before}");
    assert_eq!(i64::try_from(seq).unwrap(), app.seq(), "the enter gives the sequence number of the last commit");
    let note = send(&app, json_request("GET", &format!("/api/notes/ro/note/{}", test_id("held")), None)).await;
    assert_eq!(note.body["note"]["title"], "from a route", "{}", note.body);
    app.close().await;
}

/// R3: a job that was enqueued before the mode does not start in the mode: the runner waits, and the row stays `waiting`
/// with no attempt. After `leave` it runs and writes its row. The enqueue is held on the writer so that the enter comes
/// right after its commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_do_not_start() {
    let app = open().await;
    let mut client = app.socket().await;
    let jobs = app.instance.jobs_for_tests();
    let (held, release) = app.instance.hold_next_write_for_tests("enqueue");
    let mut request = json_request("POST", "/api/notes/ro/job", Some(&note_body("job-row")));
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(PEER)));
    let enqueuing = ferrobase_log::spawn(app.instance.router().oneshot(request));
    tokio::time::timeout(HANG_GUARD, held).await.expect("the writer holds the enqueue").unwrap();
    let mut entering = Box::pin(app.instance.enter_read_only());
    assert!(poll_once(&mut entering.as_mut()).await.is_pending(), "the enter waits for the enqueue");
    release.send(()).unwrap();

    let enqueued = answer_of(tokio::time::timeout(HANG_GUARD, enqueuing).await.expect("the enqueue ends").unwrap().unwrap()).await;
    assert_eq!(outcome(&enqueued), "ok", "{}", enqueued.body);
    let job = enqueued.body["job"].as_str().unwrap().to_string();
    tokio::time::timeout(HANG_GUARD, entering).await.expect("the enter ends").unwrap();
    tokio::time::timeout(HANG_GUARD, jobs.read_only_waits_for_tests(1)).await.expect("the runner waits for the end of the mode");
    assert_eq!(app.job(&job), Some(("waiting".to_string(), 0, None)), "the job did not start in the mode");

    app.instance.leave_read_only();
    let frame = frame_with(&mut client, &test_id("job-row")).await;
    assert!(frame.to_string().contains("from a job"), "{frame}");
    tokio::time::timeout(HANG_GUARD, jobs.ended_for_tests(1)).await.expect("the run ends");
    assert_eq!(app.job(&job), None, "the job ran after the mode and its row went");
    app.close().await;
}

/// R3, a run in progress: a job that the runner claimed before the mode runs in the mode, and its write gets `read_only`.
/// The run does not count as an attempt: the job has one attempt, and after `leave` it runs again and writes its note. Its
/// end waits for the end of the mode, so the row stays `running` meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_meets_the_mode_runs_again_and_does_not_count() {
    let app = open().await;
    let mut client = app.socket().await;
    let jobs = app.instance.jobs_for_tests();
    jobs.hold_claims_for_tests();
    let body = json!({ "id": test_id("once-row"), "owner": test_id(USER), "once": true });
    let enqueued = send(&app, json_request("POST", "/api/notes/ro/job", Some(&body))).await;
    assert_eq!(outcome(&enqueued), "ok", "{}", enqueued.body);
    let job = enqueued.body["job"].as_str().unwrap().to_string();
    tokio::time::timeout(HANG_GUARD, jobs.held_claims_for_tests(1)).await.expect("the runner claims the job");
    tokio::time::timeout(HANG_GUARD, app.instance.enter_read_only()).await.expect("the enter ends").unwrap();

    jobs.hold_ends_for_tests();
    jobs.release_claims_for_tests();
    tokio::time::timeout(HANG_GUARD, jobs.held_ends_for_tests(1)).await.expect("the run ends in the mode");
    assert_eq!(app.job(&job), Some(("running".to_string(), 1, None)), "the claim of the run is before the mode");
    jobs.release_ends_for_tests();

    app.instance.leave_read_only();
    let frame = frame_with(&mut client, &test_id("once-row")).await;
    assert!(frame.to_string().contains("from a job"), "the job ran again after the mode: {frame}");
    tokio::time::timeout(HANG_GUARD, jobs.ended_for_tests(2)).await.expect("two runs end");
    assert_eq!(app.job(&job), None, "the second run is done and its row went");
    app.close().await;
}

/// F4 of the review, the twin of the test above: a job that throws an error with the code `read_only` itself while the
/// mode is off is counted: it has one attempt, so it fails. Mutation: the code alone makes the run uncounted → the row
/// goes back to `waiting` with no attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forged_read_only_of_a_job_counts_as_an_attempt() {
    let app = open().await;
    let jobs = app.instance.jobs_for_tests();
    let body = json!({ "id": test_id("forged-row"), "owner": test_id(USER), "forged": true });
    let enqueued = send(&app, json_request("POST", "/api/notes/ro/job", Some(&body))).await;
    assert_eq!(outcome(&enqueued), "ok", "{}", enqueued.body);
    let job = enqueued.body["job"].as_str().unwrap().to_string();
    tokio::time::timeout(HANG_GUARD, jobs.ended_for_tests(1)).await.expect("the run ends");
    let (state, attempts, error) = app.job(&job).expect("a failed job keeps its row");
    assert_eq!((state.as_str(), attempts), ("failed", 1), "the forged refusal counts: {error:?}");
    app.close().await;
}

/// F1 of the review: a write of auth (a sign-in makes a session) in the mode answers 503 `read_only` with
/// `Retry-After: 2`, not 500 `storage`. The twins: the same sign-in passes before the mode and after the leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_auth_write_is_refused_with_503_read_only() {
    let app = open().await;
    let sign_in = json!({ "name": format!("{USER}@example.test"), "password": "a long password of a test user" });
    let before = send(&app, json_request("POST", "/api/auth/sign-in", Some(&sign_in))).await;
    assert_eq!(outcome(&before), "ok", "{}", before.body);
    tokio::time::timeout(HANG_GUARD, app.instance.enter_read_only()).await.expect("the enter ends").unwrap();
    let during = send(&app, json_request("POST", "/api/auth/sign-in", Some(&sign_in))).await;
    assert_eq!(outcome(&during), REFUSED, "{}", during.body);
    app.instance.leave_read_only();
    let after = send(&app, json_request("POST", "/api/auth/sign-in", Some(&sign_in))).await;
    assert_eq!(outcome(&after), "ok", "{}", after.body);
    app.close().await;
}

/// R4: after `leave`, each write path passes again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leave_restores_writes() {
    let app = open().await;
    let mut client = app.socket().await;
    tokio::time::timeout(HANG_GUARD, app.instance.enter_read_only()).await.expect("the enter ends").unwrap();
    assert_eq!(write_each(&app, &mut client, "during").await, all_refused());
    app.instance.leave_read_only();
    assert!(!app.instance.read_only().is_on());
    assert_eq!(write_each(&app, &mut client, "after").await, all_ok(), "each write passes after the mode");
    app.close().await;
}

/// R5: the sequence number does not move while the mode is on, also when each write path tries; its twin moves after
/// `leave`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sequence_does_not_move_while_on() {
    let app = open().await;
    let mut client = app.socket().await;
    let seq = tokio::time::timeout(HANG_GUARD, app.instance.enter_read_only()).await.expect("the enter ends").unwrap();
    let seq = i64::try_from(seq).unwrap();
    assert_eq!(app.seq(), seq);
    assert_eq!(write_each(&app, &mut client, "during").await, all_refused());
    assert_eq!(app.seq(), seq, "no write moved the sequence number");
    let again = tokio::time::timeout(HANG_GUARD, app.instance.enter_read_only()).await.expect("the second enter ends").unwrap();
    assert_eq!(i64::try_from(again).unwrap(), seq, "a second enter gives the same number");
    app.instance.leave_read_only();
    assert_eq!(write_each(&app, &mut client, "after").await, all_ok());
    assert!(app.seq() > seq, "the writes after the mode move the number");
    app.close().await;
}
