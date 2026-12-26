//! The one convert service of a shard (plan 9-1, the convert service of rebase 3): the shard makes one service from its
//! own settings (`convert.*` of the shard command) and gives it to each org, so `convert.workers` is the count of
//! workers of the process. A standalone `serve` makes its own service from its own settings. A line of the conversion of
//! an org goes to the log of that org.
//!
//! The shard tests drive a `Shard` in this process through its HTTP socket (`ferrobase::shard::serve_http`, one
//! `Ferrobase-Org` header for each request). The binary has the one subscriber of a shard as its global subscriber. Each
//! org opens one copy of the example with no JS listener, with the server code of the fixture `shard_convert` (a route
//! that converts a small input with `convert.file` in server code, and gives the code of its failure); all orgs open one
//! build of it. The test routes of `test-support` hold a place with a `test.gate` worker in the request span of an
//! org, read the count of the running workers of the service of that org, and open the gate.
//!
//! Rules: no sleep, no poll, no fixed port. A test waits on an answer or the stop of the shard; `HANG_GUARD` is a
//! failure path only. Each "does not reach" has a twin that reaches.
use crate::common;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use common::{
    PUBLIC_URL, copy_dir,
    in_process::{convert_worker, prebuilt_of, process_log_routes},
    shard::{HttpConn, example_copy_with_no_js_listener, guarded, supervisor_dir},
};
use ferrobase::shard::{OpenRequest, OrgName, Shard, ShardCode, serve_http};
use ferrobase::shard_settings::ShardSettings;
use ferrobase_convert::service::ConvertSettings;
use serde_json::{Value, json};

/// The app that each org opens, and its build.
struct Shared {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
}

/// The copy of the example with the server code of the fixture `shard_convert`, and its build, made once.
fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let app = example_copy_with_no_js_listener();
        copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shard_convert"), app.path());
        let index = app.path().join("packages/notes/server/index.ts");
        let source = std::fs::read_to_string(&index).unwrap();
        std::fs::write(&index, source + "import './shard-convert'\n").unwrap();
        let prebuilt = prebuilt_of(app.path());
        Shared { app, prebuilt }
    })
}

/// An org: its name, its data directory and the private directory of its supervisor (the env file).
struct Org {
    name: &'static str,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    fn new(name: &'static str) -> Org {
        Org { name, data: ferrobase_testlog::private_tempdir(), supervisor: supervisor_dir("") }
    }

    /// The request of its open, with the keys `more` in its `set`.
    fn request_with(&self, more: &[(&str, &str)]) -> OpenRequest {
        let mut set = json!({ "http.publicUrl": PUBLIC_URL });
        for (key, value) in more {
            set[*key] = json!(value);
        }
        let body = json!({
            "org": self.name,
            "appDir": shared().app.path(),
            "data": self.data.path(),
            "prebuilt": shared().prebuilt.path(),
            "set": set,
            "envFile": self.supervisor.path().join("supervisor.env"),
        });
        OpenRequest::from_body(serde_json::from_value(body).unwrap()).unwrap()
    }

    /// The lines of the log database of this org (read after the stop of the shard) that hold `marker`.
    fn lines_with(&self, marker: &str) -> Vec<ferrobase_log::read::ReadLine> {
        // The read follows no link, and the temporary directory of macOS is below the link `/var`.
        let data = std::fs::canonicalize(self.data.path()).unwrap();
        let query =
            ferrobase_log::read::Query { min_level: tracing::Level::TRACE, since: None, grep: Some(marker.to_string()), limit: 1000 };
        ferrobase_log::read::read(&ferrobase_log::database::log_file(&data), &query, 0).expect("the log rows").0
    }
}

/// The convert settings of these tests: `workers` places, and no wait for a place, so that a call with no free place
/// gets `server_busy` at once.
fn convert_settings(workers: usize) -> ConvertSettings {
    ConvertSettings { workers, wait: Duration::ZERO, ..ConvertSettings::default() }
}

/// Runs `body` on a new runtime with four workers.
fn run(body: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap().block_on(body);
}

/// A shard in this process with its HTTP socket, in a private directory.
struct Scene {
    shard: Arc<Shard>,
    http: PathBuf,
    _dir: tempfile::TempDir,
}

impl Scene {
    /// A shard whose convert service has `workers` places and no wait.
    fn start(workers: usize) -> Scene {
        Scene::start_with(convert_settings(workers))
    }

    /// A shard whose convert service has the settings `convert`.
    fn start_with(convert: ConvertSettings) -> Scene {
        let settings = ShardSettings { convert, ..ShardSettings::default() };
        let shard = Arc::new(Shard::new(settings, process_log_routes().clone(), convert_worker()));
        let dir = ferrobase_testlog::private_tempdir();
        let http = dir.path().join("http.sock");
        // The shard runs as the uid of the test, as the shard of `ferrobase shard` with no supervisor.
        let own = nix::unistd::geteuid().as_raw();
        ferrobase_log::spawn(serve_http(tokio::net::UnixListener::bind(&http).unwrap(), Arc::clone(&shard), own, None));
        Scene { shard, http, _dir: dir }
    }

    /// Opens `org`.
    async fn open(&self, org: &Org) {
        guarded("the open", self.shard.open(org.request_with(&[])))
            .await
            .unwrap_or_else(|error| panic!("the open of {}: {error}", org.name));
    }

    /// A request of the org `org` through the HTTP socket, which must answer 200; its JSON body.
    async fn call(&self, org: &str, method: &str, path: &str, body: Option<&Value>) -> Value {
        let answer = HttpConn::connect(&self.http).await.send(method, path, &[("Ferrobase-Org", org)], body).await;
        assert_eq!(answer.status, 200, "{method} {path} of {org}: {answer:?}");
        answer.body
    }

    /// The count of the running workers of the convert service of `org`.
    async fn running(&self, org: &str) -> u64 {
        self.call(org, "GET", "/_test/convert/running", None).await["running"].as_u64().unwrap()
    }

    /// Starts one `test.gate` call in the request span of `org`, and returns when its worker runs: the count of the
    /// running workers of the service of `org` is read before the call, and the wait is for a count above it. The task
    /// gives the answer of the call when the gate opens.
    async fn hold_place(self: &Arc<Self>, org: &'static str) -> tokio::task::JoinHandle<Value> {
        let before = self.running(org).await;
        let scene = Arc::clone(self);
        let gate = ferrobase_log::spawn(async move { scene.call(org, "POST", "/_test/convert/gate", None).await });
        self.call(org, "GET", &format!("/_test/convert/running/above/{before}"), None).await;
        gate
    }

    /// Starts one `test.gate` call in the background pool with the org gate of `org`, and returns when its worker runs,
    /// as [`Scene::hold_place`] does.
    async fn hold_background(self: &Arc<Self>, org: &'static str) -> tokio::task::JoinHandle<Value> {
        let before = self.running(org).await;
        let scene = Arc::clone(self);
        let gate = ferrobase_log::spawn(async move { scene.call(org, "POST", "/_test/convert/background-gate", None).await });
        // A call that is refused starts no worker, so the guard fails the test in the place of a wait for ever.
        guarded("the worker of the hold", self.call(org, "GET", &format!("/_test/convert/running/above/{before}"), None)).await;
        gate
    }

    /// The code of one conversion of server code in `org` to the format `to`: `worked`, or the code of its failure.
    async fn convert(&self, org: &str, to: &str) -> String {
        let answer = self.call(org, "POST", "/api/notes/shard-convert/file", Some(&json!({ "to": to }))).await;
        answer["code"].as_str().unwrap_or_else(|| panic!("a code: {answer}")).to_string()
    }

    /// Stops the shard in order: each org closes, and its log writer writes each line that waits.
    async fn stop(&self) {
        guarded("the stop", self.shard.stop()).await.unwrap();
    }
}

// C1: two orgs of one shard share the two places of `convert.workers`: a `test.gate` call of each org holds one, and a
// conversion of server code of either org gets `server_busy` (the wait is 0). The twin: when the gate opens, the places
// are free, and a conversion of each org runs (its input is no docx, so it is `convert_failed`, not `server_busy`).
#[test]
fn two_orgs_share_the_places_of_the_shard() {
    let (a, b) = (Org::new("conva"), Org::new("convb"));
    run(async {
        let scene = Arc::new(Scene::start(2));
        scene.open(&a).await;
        scene.open(&b).await;
        let held_a = scene.hold_place(a.name).await;
        let held_b = scene.hold_place(b.name).await;
        assert_eq!(scene.running(a.name).await, 2, "the service of org a runs the worker of org b too");
        assert_eq!(scene.convert(a.name, "pdf").await, "server_busy", "org a: both places of the shard are held");
        assert_eq!(scene.convert(b.name, "pdf").await, "server_busy", "org b: both places of the shard are held");
        scene.call(a.name, "POST", "/_test/convert/open-gate", None).await;
        assert_eq!(guarded("the gate of a", held_a).await.unwrap(), json!({ "ok": true }));
        assert_eq!(guarded("the gate of b", held_b).await.unwrap(), json!({ "ok": true }));
        assert_eq!(scene.convert(a.name, "pdf").await, "convert_failed", "org a converts when a place is free");
        assert_eq!(scene.convert(b.name, "pdf").await, "convert_failed", "org b converts when a place is free");
        // The close of org a drops only its clone: the service of the shard stays for org b.
        guarded("the close of a", scene.shard.close(&OrgName::parse(a.name).unwrap(), Duration::from_secs(10))).await.unwrap();
        assert_eq!(scene.convert(b.name, "pdf").await, "convert_failed", "org b converts after the close of org a");
        scene.stop().await;
    });
}

// CV8 (ruling 24): each org of a shard has its own org gate. Org a and org b each hold their gate at the same time; a
// second background call of org a is `server_busy` at once, though a third background place (and each foreground
// place) is free: only the gate of org a refuses it. The twin: when the gate of the service opens, both calls answer,
// and org a holds its gate again.
#[test]
fn two_orgs_each_have_a_gate() {
    let (a, b) = (Org::new("gatea"), Org::new("gateb"));
    run(async {
        let settings = ConvertSettings { background_workers: 3, ..convert_settings(3) };
        let scene = Arc::new(Scene::start_with(settings));
        scene.open(&a).await;
        scene.open(&b).await;
        let held_a = scene.hold_background(a.name).await;
        let held_b = scene.hold_background(b.name).await;
        assert_eq!(scene.running(a.name).await, 2, "the background calls of both orgs run");
        // A call that waited would answer only when the gate opens, so the guard fails the test in its place.
        let again = guarded("a second call of org a", scene.call(a.name, "POST", "/_test/convert/background-gate", None)).await;
        assert_eq!(again, json!({ "code": "server_busy" }), "a second background call of org a");
        scene.call(a.name, "POST", "/_test/convert/open-gate", None).await;
        assert_eq!(guarded("the gate of a", held_a).await.unwrap(), json!({ "ok": true }));
        assert_eq!(guarded("the gate of b", held_b).await.unwrap(), json!({ "ok": true }));
        // The gate of the service stays open now, so a new call answers at once.
        let after = scene.call(a.name, "POST", "/_test/convert/background-gate", None).await;
        assert_eq!(after, json!({ "ok": true }), "org a after its call");
        scene.stop().await;
    });
}

// C2: a line of the conversion of an org goes to the log of that org. The worker refuses an unknown format, and the
// service logs the refusal (with the name of the format) on the task of the call, which keeps the span of the caller.
// Each org converts to a format of its own name; each log has its own line and not the line of the other org.
#[test]
fn a_line_of_a_conversion_goes_to_its_org() {
    let (a, b) = (Org::new("loga"), Org::new("logb"));
    let (format_a, format_b) = ("zzshardconverta", "zzshardconvertb");
    run(async {
        let scene = Scene::start(2);
        scene.open(&a).await;
        scene.open(&b).await;
        assert_eq!(scene.convert(a.name, format_a).await, "unsupported_format");
        assert_eq!(scene.convert(b.name, format_b).await, "unsupported_format");
        scene.stop().await;
    });
    assert!(!a.lines_with(format_a).is_empty(), "the line of org a is in its log");
    assert!(!b.lines_with(format_b).is_empty(), "the line of org b is in its log");
    assert!(a.lines_with(format_b).is_empty(), "the line of org b is not in the log of org a");
    assert!(b.lines_with(format_a).is_empty(), "the line of org a is not in the log of org b");
}

// C3: a key `convert.*` in the `set` of an open is refused (`shard_level_key`): the shard has one service, from the
// settings of the shard command, so the value of one org would have no effect. The twin: the same open with no such key
// opens.
#[test]
fn a_convert_key_of_an_org_is_refused() {
    let org = Org::new("convkey");
    run(async {
        let scene = Scene::start(2);
        let refused = guarded("the open", scene.shard.open(org.request_with(&[("convert.workers", "8")]))).await;
        let error = refused.expect_err("a convert key in the set is refused");
        assert_eq!(error.code, ShardCode::ShardLevelKey, "{error}");
        assert!(error.message.contains("convert.workers"), "{error}");
        scene.open(&org).await;
        scene.stop().await;
    });
}

// C3b: the same refusal for the env name of a key `convert.*` in the env file of the supervisor. The twin: an env file
// with another key of the shard (`FERROBASE_LOG_SENTRY_ENVIRONMENT`) opens.
#[test]
fn a_convert_key_in_the_env_file_is_refused() {
    let name = ferrobase_config::Registry::env_name("convert.workers");
    let refused_org =
        Org { name: "convenv", data: ferrobase_testlog::private_tempdir(), supervisor: supervisor_dir(&format!("{name}=8\n")) };
    let opened_org = Org {
        name: "convenvok",
        data: ferrobase_testlog::private_tempdir(),
        supervisor: supervisor_dir("FERROBASE_LOG_SENTRY_ENVIRONMENT=test\n"),
    };
    run(async {
        let scene = Scene::start(2);
        let refused = guarded("the open", scene.shard.open(refused_org.request_with(&[]))).await;
        let error = refused.expect_err("a convert key in the env file is refused");
        assert_eq!(error.code, ShardCode::ShardLevelKey, "{error}");
        assert!(error.message.contains("convert.workers") && error.message.contains("the env file"), "{error}");
        scene.open(&opened_org).await;
        scene.stop().await;
    });
}

/// The JSON body of a request to the standalone server `server`, which must answer 200.
fn standalone_call(server: &common::Server, method: &str, path: &str, body: Option<&Value>) -> Value {
    let url = format!("{}{path}", server.url);
    let request = ureq::request(method, &url);
    let response = match body {
        Some(body) => request.set("content-type", "application/json").send_string(&body.to_string()),
        None => request.call(),
    };
    let response = response.unwrap_or_else(|error| panic!("{method} {url}: {error}"));
    serde_json::from_str(&response.into_string().unwrap()).unwrap()
}

// C4: the twin of C1 in a standalone `serve`: the server makes its own service from its own flags, with one place. A
// `test.gate` call holds it, and a conversion of server code gets `server_busy`; when the gate opens, it converts.
#[test]
fn a_standalone_serve_has_its_own_places() {
    let data = ferrobase_testlog::private_tempdir();
    let server = std::sync::Arc::new(common::start_app_with(
        shared().app.path(),
        data.path(),
        &["--convert-workers", "1", "--convert-wait-ms", "0"],
    ));
    assert_eq!(standalone_call(&server, "GET", "/_test/convert", None)["workers"], 1);
    let gated = std::sync::Arc::clone(&server);
    let gate = ferrobase_log::spawn_thread(move || standalone_call(&gated, "POST", "/_test/convert/gate", None));
    standalone_call(&server, "GET", "/_test/convert/running/above/0", None);
    let convert = |to: &str| standalone_call(&server, "POST", "/api/notes/shard-convert/file", Some(&json!({ "to": to })))["code"].clone();
    assert_eq!(convert("pdf"), "server_busy", "the one place of the server is held");
    standalone_call(&server, "POST", "/_test/convert/open-gate", None);
    assert_eq!(gate.join().unwrap(), json!({ "ok": true }));
    assert_eq!(convert("pdf"), "convert_failed", "the server converts when its place is free");
}
