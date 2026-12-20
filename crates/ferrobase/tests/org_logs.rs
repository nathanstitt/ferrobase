//! The log of each org (plan 9-1, Task 4, rulings 16 and 17) [Security]: a line of the work of org A goes to the log
//! database and the Sentry client of A, never to those of B or of the process, and a panic goes to the org that
//! panicked.
//!
//! The binary has the one subscriber of a shard as its global subscriber: the routing layer of a `LogRoutes` (`routes`).
//! Each test opens two supervised instances, A and B, in this process, of one copy of the example with the server code
//! of `tests/fixtures/org_logs`; each registers its delivery for its `org` span. Each org has its own data directory and
//! its own env file, whose DSN names its own test
//! Sentry server (`ferrobase_log::test_support::SentryServer`, an HTTP server on loopback port 0 that keeps each
//! envelope). Requests go to the router of each instance with `oneshot`, as a shard gives them. A test reads the log
//! database of each org after the close of both, when each line is written.
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on an answer, the end count of the job runner or an
//! envelope; `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::OnceLock;

use axum::{body::Body, extract::ConnectInfo, http::Request};
use common::{
    copy_dir, example_copy,
    in_process::{backup_in, org_layers, prebuilt_of},
    private_dir,
};
use ferrobase::{AuthServe, Embedding, Instance, InstanceSpec, Settings};
use ferrobase_js::EngineCounts;
use ferrobase_log::test_support::SentryServer;
use ferrobase_sync::protocol::PROTOCOL_VERSION;
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// The peer of each request: a loopback address, as the shard front gives it.
const PEER: ([u8; 4], u16) = ([127, 0, 0, 1], 40_000);

/// The log of the process of this binary: its dispatch is the global subscriber, set at the first call.
fn routes() -> &'static ferrobase_log::LogRoutes {
    static ROUTES: OnceLock<ferrobase_log::LogRoutes> = OnceLock::new();
    ROUTES.get_or_init(|| {
        ferrobase_testlog::keep_call_sites_open();
        let routes = ferrobase_log::LogRoutes::new(false);
        tracing::dispatcher::set_global_default(routes.dispatch().clone()).expect("the global subscriber");
        routes
    })
}

/// True for the panic event of ruling 13.
fn is_panic(event: &Value) -> bool {
    event["exception"]["values"][0]["type"] == "panic"
}

/// One org: its data directory, the private directory of its supervisor (the env file) and its Sentry server.
struct Org {
    name: &'static str,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
    sentry: SentryServer,
}

impl Org {
    fn new(name: &'static str) -> Org {
        Org { name, data: private_dir(), supervisor: private_dir(), sentry: SentryServer::start() }
    }

    /// The lines of the log database of this org that hold `marker`.
    fn lines_with(&self, marker: &str) -> Vec<ferrobase_log::read::ReadLine> {
        lines_in(self.data.path(), Some(marker))
    }

    /// The panic events that came to the Sentry server of this org.
    fn panic_events(&self) -> Vec<Value> {
        self.sentry.events().into_iter().filter(is_panic).collect()
    }

    /// Returns when `n` panic events came to the Sentry server of this org, within the hang guard.
    fn reach_panics(&self, n: usize) {
        self.sentry.reach_events_within(is_panic, n, HANG_GUARD);
    }
}

/// The lines of the log database of the data directory `data` that hold `marker` (each line for none).
fn lines_in(data: &Path, marker: Option<&str>) -> Vec<ferrobase_log::read::ReadLine> {
    // The read follows no link, and the temporary directory of macOS is below the link `/var`.
    let data = std::fs::canonicalize(data).unwrap();
    let grep = marker.map(str::to_string);
    let query = ferrobase_log::read::Query { min_level: tracing::Level::TRACE, since: None, grep, limit: 100_000 };
    let (lines, _) = ferrobase_log::read::read(&ferrobase_log::database::log_file(&data), &query, 0).expect("the log rows");
    lines
}

/// The app of both orgs and its build (an org never builds, ruling 2b), and the two orgs.
struct Two {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
    a: Org,
    b: Org,
}

impl Two {
    fn new() -> Two {
        ferrobase_testlog::keep_call_sites_open();
        let app = example_copy();
        copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/org_logs"), app.path());
        let index = app.path().join("packages/notes/server/index.ts");
        let source = std::fs::read_to_string(&index).unwrap();
        std::fs::write(&index, source + "import './org-logs'\n").unwrap();
        let prebuilt = prebuilt_of(app.path());
        Two { app, prebuilt, a: Org::new("a"), b: Org::new("b") }
    }

    /// The supervised spec of `org`: its env file gives the DSN of its own Sentry server.
    fn spec<'a>(&'a self, org: &'a Org) -> InstanceSpec<'a> {
        self.spec_with(org, "")
    }

    /// As [`Two::spec`], with the lines `more` at the end of the env file of the org.
    fn spec_with<'a>(&'a self, org: &'a Org, more: &str) -> InstanceSpec<'a> {
        let env = format!("FERROBASE_LOG_SENTRY_DSN={}\n{more}", org.sentry.dsn("orgkey"));
        InstanceSpec {
            app_dir: self.app.path(),
            data: org.data.path(),
            prebuilt: Some(self.prebuilt.path()),
            source_maps: false,
            settings: Settings { backup: backup_in(org.data.path()), ..Settings::default() },
            auth: AuthServe::product(),
            engine_counts: EngineCounts::new(),
            embedding: Embedding::Supervised {
                org: org.name.to_string(),
                layers: org_layers(org.supervisor.path(), &env),
                log_routes: routes().clone(),
                supervisor: std::sync::Arc::new(ferrobase_packages::supervisor::NoSupervisor),
            },
        }
    }

    /// Opens A and B.
    async fn open(&self) -> (Instance, Instance) {
        (open(self.spec(&self.a)).await, open(self.spec(&self.b)).await)
    }
}

/// Opens `spec` within the hang guard.
async fn open(spec: InstanceSpec<'_>) -> Instance {
    tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends").expect("the open succeeds").instance
}

/// Closes `instance` in order, within the hang guard: its log writer writes each line that waits.
async fn close(instance: Instance) {
    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "the close stops in order: {closed:?}");
}

/// The JSON answer of a POST of `body` to `path` of `instance`, which must succeed.
async fn post(instance: &Instance, path: &str, body: Value) -> Value {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(PEER)));
    let response = tokio::time::timeout(HANG_GUARD, instance.router().oneshot(request)).await.expect("the request ends").unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert_eq!(status, 200, "POST {path}: {text}");
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("POST {path}: not JSON: {text}"))
}

/// Asserts that the line of `marker` is in the log database of `own` and not in that of `other`.
fn only_in(own: &Org, other: &Org, marker: &str) {
    assert!(!own.lines_with(marker).is_empty(), "the line {marker} is in the log database of org {}", own.name);
    assert!(other.lines_with(marker).is_empty(), "the line {marker} of org {} is in the log database of org {}", own.name, other.name);
}

/// Runs `body` on a new runtime with four workers. The test Sentry servers own runtimes of their own, so a test makes
/// them before this runtime, outside it.
fn run(body: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap().block_on(body);
}

/// L1: a `warn` line of a job of A goes to the log database of A only, and the line of a job of B to that of B only.
#[test]
fn a_line_of_a_job_goes_to_its_own_log_database() {
    let two = Two::new();
    run(job_lines(&two));
}

async fn job_lines(two: &Two) {
    let (a, b) = two.open().await;
    for (instance, marker) in [(&a, "job-line-of-org-a"), (&b, "job-line-of-org-b")] {
        let ended = instance.jobs_for_tests().ended_for_tests(1);
        let enqueued = post(instance, "/api/notes/org-logs/job", json!({ "marker": marker })).await;
        assert_eq!(enqueued["ok"], true, "{enqueued}");
        tokio::time::timeout(HANG_GUARD, ended).await.expect("the job ends");
    }
    close(a).await;
    close(b).await;
    only_in(&two.a, &two.b, "job-line-of-org-a");
    only_in(&two.b, &two.a, "job-line-of-org-b");
}

/// L2: a panic in a task that a route of A spawns goes to the Sentry client of A (and to its log database), and the
/// panic of B to B's; neither reaches the other.
#[test]
fn a_panic_of_a_task_goes_to_its_org() {
    let two = Two::new();
    run(panics(&two));
}

async fn panics(two: &Two) {
    let (a, b) = two.open().await;
    let answer = post(&a, "/_test/log/panic-in-task", json!({})).await;
    assert_eq!(answer["panicked"], true, "{answer}");
    // The hook flushes the client of the org before the task ends; the wait is a failure path only.
    two.a.reach_panics(1);
    assert_eq!(two.a.panic_events().len(), 1, "the panic of A is in the Sentry of A");
    assert!(two.b.panic_events().is_empty(), "the panic of A is in the Sentry of B");

    let answer = post(&b, "/_test/log/panic-in-task", json!({})).await;
    assert_eq!(answer["panicked"], true, "{answer}");
    two.b.reach_panics(1);
    assert_eq!(two.b.panic_events().len(), 1, "the panic of B is in the Sentry of B");
    assert_eq!(two.a.panic_events().len(), 1, "the panic of B is in the Sentry of A");
    close(a).await;
    close(b).await;
    // The text of the panic is in the log database of the org that panicked only.
    for org in [&two.a, &two.b] {
        let lines = org.lines_with("org-logs-panic-marker");
        assert_eq!(lines.len(), 1, "one panic line in the log database of org {}", org.name);
        assert_eq!(lines[0].target, ferrobase_log::sentry::PANIC_TARGET);
    }
}

/// L3: a line of a blocking task that a route of A spawns, and a line of server code (a runtime thread of the pool of A),
/// go to the log database of A only; the same for B.
#[test]
fn a_blocking_task_and_a_js_thread_keep_the_dispatch() {
    let two = Two::new();
    run(blocking_and_js_lines(&two));
}

async fn blocking_and_js_lines(two: &Two) {
    let (a, b) = two.open().await;
    for (instance, name) in [(&a, "a"), (&b, "b")] {
        let answer = post(instance, "/_test/log/blocking", json!({ "marker": format!("blocking-line-of-org-{name}") })).await;
        assert_eq!(answer["ok"], true, "{answer}");
        let answer = post(instance, "/api/notes/org-logs/warn", json!({ "marker": format!("js-line-of-org-{name}") })).await;
        assert_eq!(answer["ok"], true, "{answer}");
    }
    close(a).await;
    close(b).await;
    for (own, other) in [(&two.a, &two.b), (&two.b, &two.a)] {
        only_in(own, other, &format!("blocking-line-of-org-{}", own.name));
        only_in(own, other, &format!("js-line-of-org-{}", own.name));
    }
}

/// L4: a line that no org's work logs goes to the delivery of the process (with its own log database here), not to an
/// org; a line of an org does not go to the process; and the opens and closes of two orgs under the global subscriber
/// cause no panic (review C1 of Task 4a: with a dispatch for each org, a span of a dependency task crossed span stores).
#[test]
fn a_line_with_no_org_goes_to_the_process() {
    let process_data = private_dir();
    let config = ferrobase_log::database::DatabaseConfig { level: tracing::level_filters::LevelFilter::INFO, keep_days: 14 };
    // The one test of this binary that opens the log database of the process.
    routes().process().open_database(process_data.path(), config).expect("the log database of the process opens");
    let two = Two::new();
    run(async {
        let (a, b) = two.open().await;
        // The thread of the test runs the work of no org.
        tracing::warn!(target: "ferrobase::test", marker = "line-of-the-process", "org_log_test");
        let answer = post(&a, "/_test/log/blocking", json!({ "marker": "blocking-line-of-org-a" })).await;
        assert_eq!(answer["ok"], true, "{answer}");
        close(a).await;
        close(b).await;
    });
    // Later lines of the process are dropped: its directory goes at the end of the test.
    routes().process().stop();
    let process_lines = lines_in(process_data.path(), None);
    let panics: Vec<_> = process_lines.iter().filter(|line| line.target == ferrobase_log::sentry::PANIC_TARGET).collect();
    assert!(panics.is_empty(), "the opens and closes made panics: {:?}", panics.iter().map(|line| &line.message).collect::<Vec<_>>());
    assert!(!lines_in(process_data.path(), Some("line-of-the-process")).is_empty(), "the line with no org is in the log of the process");
    for org in [&two.a, &two.b] {
        assert!(org.lines_with("line-of-the-process").is_empty(), "the line with no org is in the log database of org {}", org.name);
    }
    assert!(!two.a.lines_with("blocking-line-of-org-a").is_empty(), "the line of A is in the log database of A");
    assert!(lines_in(process_data.path(), Some("blocking-line-of-org-a")).is_empty(), "the line of A is in the log of the process");
}

/// L7 (Task 4b): a line that an answer body of A logs while the test reads it (with no span, after the handler
/// returned, as hyper polls a body) goes to the log database of A only; the same for B.
#[test]
fn a_line_of_an_answer_body_goes_to_its_own_log_database() {
    let two = Two::new();
    run(body_lines(&two));
}

async fn body_lines(two: &Two) {
    let (a, b) = two.open().await;
    for (instance, name) in [(&a, "a"), (&b, "b")] {
        let answer = post(instance, "/_test/log/body", json!({ "marker": format!("body-line-of-org-{name}") })).await;
        assert_eq!(answer["ok"], true, "{answer}");
    }
    close(a).await;
    close(b).await;
    only_in(&two.a, &two.b, "body-line-of-org-a");
    only_in(&two.b, &two.a, "body-line-of-org-b");
}

/// L5: `clippy.toml` refuses each spawn function of Tokio and `std` that starts work with no span (plan 9-1, Task 4b);
/// the clippy run of the last commands proves that no site of our crates calls one.
#[test]
fn the_lint_bans_tokio_spawn() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../clippy.toml")).expect("clippy.toml");
    let banned = [
        "tokio::spawn",
        "tokio::task::spawn",
        "tokio::task::spawn_local",
        "tokio::task::spawn_blocking",
        "tokio::task::JoinSet::spawn",
        "tokio::task::JoinSet::spawn_blocking",
        "tokio::task::JoinSet::spawn_on",
        "tokio::task::JoinSet::spawn_blocking_on",
        "tokio::task::JoinSet::spawn_local",
        "tokio::task::JoinSet::spawn_local_on",
        "tokio::task::LocalSet::spawn_local",
        "tokio::runtime::Handle::spawn",
        "tokio::runtime::Handle::spawn_blocking",
        "tokio::runtime::Runtime::spawn",
        "tokio::runtime::Runtime::spawn_blocking",
        "std::thread::spawn",
        "std::thread::Builder::spawn",
        "std::thread::Builder::spawn_scoped",
        "std::thread::Scope::spawn",
    ];
    for path in banned {
        let entry = text.lines().find(|line| line.contains(&format!("{{ path = \"{path}\", reason = ")));
        let entry = entry.unwrap_or_else(|| panic!("clippy.toml has no entry for {path}"));
        assert!(entry.contains("which keeps the app's log span"), "the reason of {path} names the helper: {entry}");
    }
}

/// L6 (Task 4b): a line of a sync WebSocket session of A goes to the log database of A only, and the line of a session of
/// B to that of B only. The test serves the router of each org with no span, as the front of a shard does. Each client
/// sends a `hello` whose `build` is the marker of its org; the server keeps it in the field `client.build` of the
/// `connection` span, so each later line of the session (its `connection closed` line at the latest) holds it.
#[test]
fn a_line_of_a_websocket_session_goes_to_its_own_log_database() {
    let two = Two::new();
    run(session_lines(&two));
}

/// The count of the lines of the log database of `org` whose spans hold `marker`.
fn lines_in_spans(org: &Org, marker: &str) -> usize {
    lines_in(org.data.path(), None).iter().filter(|line| line.spans.to_string().contains(marker)).count()
}

async fn session_lines(two: &Two) {
    // The lines of a session are at `debug`.
    const DEBUG: &str = "FERROBASE_LOG_SQLITE_LEVEL=debug\n";
    let (a, b) = (open(two.spec_with(&two.a, DEBUG)).await, open(two.spec_with(&two.b, DEBUG)).await);
    for (instance, marker) in [(&a, "ws-session-of-org-a"), (&b, "ws-session-of-org-b")] {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = instance.router();
        let serving = ferrobase_log::spawn(async move {
            let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
        });
        let mut client = Client::connect_raw(port).await;
        let hello = json!({ "t": "hello", "protocol": PROTOCOL_VERSION, "token": "not-a-token", "build": marker });
        client.send(hello).await;
        let answer = tokio::time::timeout(HANG_GUARD, client.next()).await.expect("the hello gets an answer");
        assert_ne!(answer["t"], "ready", "a hello with no valid token is refused: {answer}");
        drop(client);
        serving.abort();
    }
    // The close of each instance closes its sockets and waits for their sessions, then writes each line that waits.
    close(a).await;
    close(b).await;
    for (own, other, marker) in [(&two.a, &two.b, "ws-session-of-org-a"), (&two.b, &two.a, "ws-session-of-org-b")] {
        assert!(lines_in_spans(own, marker) > 0, "a line of the session {marker} is in the log database of org {}", own.name);
        assert_eq!(lines_in_spans(other, marker), 0, "a line of the session {marker} is in the log database of org {}", other.name);
    }
}
