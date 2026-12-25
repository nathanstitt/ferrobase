//! One app as a value (plan 9-1, Task 1): `Instance::open` starts it, its router answers with no socket, and
//! `Instance::close` stops it in order. A supervised instance binds no TCP socket, so each request here goes to the router
//! with `oneshot` and a `ConnectInfo` of a loopback peer, as a shard gives it.
//!
//! Test rules: no sleep, no poll, no fixed port. `HANG_GUARD` is a failure path only.
use crate::common;

use std::{net::SocketAddr, path::Path, sync::Arc};

use axum::{body::Body, extract::ConnectInfo, http::Request};
use common::{
    copy_dir,
    in_process::{backup_in, convert_service, org_layers, prebuilt_of},
    shard::example_copy_with_no_js_listener,
};
use ferrobase::{AuthServe, Embedding, Instance, InstanceSpec, Opened, Settings};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// The peer of each request: a loopback address, as the shard front gives it.
const PEER: ([u8; 4], u16) = ([127, 0, 0, 1], 40_000);

/// An org of a shard: its app, its build (an org never builds, ruling 2b), its data directory and the private directory
/// of its supervisor, which holds the env file.
struct Org {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    /// An org of `app`, built.
    fn of(app: tempfile::TempDir) -> Org {
        let prebuilt = prebuilt_of(app.path());
        Org { app, prebuilt, data: ferrobase_testlog::private_tempdir(), supervisor: ferrobase_testlog::private_tempdir() }
    }

    /// An org of a copy of the example, built.
    fn example() -> Org {
        Org::of(example_copy_with_no_js_listener())
    }

    /// The supervised spec of this org with the name `org`: the public URL comes from the `set` of the supervisor.
    fn spec(&self, org: &str) -> InstanceSpec<'_> {
        let settings = Settings { backup: backup_in(self.data.path()), ..Settings::default() };
        InstanceSpec {
            app_dir: self.app.path(),
            data: self.data.path(),
            prebuilt: Some(self.prebuilt.path()),
            source_maps: false,
            settings,
            auth: AuthServe::product(),
            engine_counts: EngineCounts::new(),
            embedding: Embedding::Supervised {
                org: org.to_string(),
                layers: org_layers(self.supervisor.path(), ""),
                log_routes: ferrobase_log::LogRoutes::new(false),
                supervisor: Arc::new(ferrobase_packages::supervisor::NoSupervisor),
                convert: convert_service(),
            },
        }
    }
}

/// The layers of a supervised `spec`.
fn layers_of<'a, 'b>(spec: &'b mut InstanceSpec<'a>) -> &'b mut ferrobase::shard_settings::OrgLayers {
    match &mut spec.embedding {
        Embedding::Supervised { layers, .. } => layers,
        Embedding::Standalone { .. } | Embedding::Bound { .. } => panic!("the spec is not supervised"),
    }
}

/// Opens `spec` within the hang guard.
async fn open(spec: InstanceSpec<'_>) -> anyhow::Result<Opened> {
    tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends")
}

/// Closes `instance` in order with 1001, within the hang guard, and asserts that the stop had no error.
async fn close(instance: Instance) {
    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "the close stops in order: {closed:?}");
}

/// The error of an open of `spec` that must be refused. An open that succeeds is closed in order, then fails the test.
async fn refused(spec: InstanceSpec<'_>, what: &str) -> anyhow::Error {
    match open(spec).await {
        Err(error) => error,
        Ok(opened) => {
            close(opened.instance).await;
            panic!("{what}: the open is not refused");
        }
    }
}

/// The status and the body text of a request to the router of `instance`.
async fn request(instance: &Instance, method: &str, path: &str, body: Option<Value>) -> (u16, String) {
    let mut builder = Request::builder().method(method).uri(path).header("host", "localhost");
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let mut request = builder.body(body.map_or_else(Body::empty, |body| Body::from(body.to_string()))).unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(PEER)));
    let response = tokio::time::timeout(HANG_GUARD, instance.router().oneshot(request)).await.expect("the request ends").unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The JSON answer of a request that must succeed.
async fn json_of(instance: &Instance, method: &str, path: &str, body: Option<Value>) -> Value {
    let (status, text) = request(instance, method, path, body).await;
    assert_eq!(status, 200, "{method} {path}: {text}");
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("{method} {path}: not JSON: {text}"))
}

/// N1: a supervised instance serves the app through its router, and binds no TCP port: its ready value has no `url`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_supervised_instance_answers_through_its_router() {
    let org = Org::example();
    let Opened { instance, ready } = open(org.spec("acme")).await.unwrap();
    assert_eq!(ready["event"], "ready", "{ready}");
    assert!(ready.get("url").is_none(), "a supervised instance listens on no port: {ready}");
    assert!(ready.get("tls").is_none(), "a supervised instance starts no TLS service: {ready}");
    let (status, index) = request(&instance, "GET", "/", None).await;
    assert_eq!(status, 200, "{index}");
    assert!(index.contains("<script type=\"module\""), "the router gives the web app: {index}");
    close(instance).await;
}

/// N2: the close releases the lock of the data directory: a second open of the same directory succeeds after it, and
/// its twin before the close fails with `data_dir_locked`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_ends_the_instance_and_frees_the_lock() {
    let org = Org::example();
    let first = open(org.spec("acme")).await.unwrap().instance;
    let refused = refused(org.spec("acme-twin"), "the twin open").await;
    assert!(format!("{refused:#}").contains("data_dir_locked"), "the twin open fails with data_dir_locked: {refused:#}");
    let (status, _) = request(&first, "GET", "/", None).await;
    assert_eq!(status, 200, "the first instance still serves after the refused twin");
    close(first).await;

    let second = open(org.spec("acme")).await.unwrap().instance;
    let (status, _) = request(&second, "GET", "/", None).await;
    assert_eq!(status, 200, "the second open of the closed directory serves");
    close(second).await;
}

/// A copy of the example with the server code of the fixture `two_apps` (a `kv` route), as `tests/two_apps.rs` makes.
fn two_apps_example() -> tempfile::TempDir {
    let app = example_copy_with_no_js_listener();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/two_apps"), app.path());
    let index = app.path().join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    std::fs::write(&index, source + "import './two-apps'\n").unwrap();
    app
}

/// N3: two instances in one process, each on its own data directory: the router of each one answers its own value only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_instances_in_one_process() {
    let (org_a, org_b) = (Org::of(two_apps_example()), Org::of(two_apps_example()));
    let a = open(org_a.spec("a")).await.unwrap().instance;
    let b = open(org_b.spec("b")).await.unwrap().instance;
    let kv = "/api/notes/two-apps/kv";
    assert_eq!(json_of(&a, "POST", kv, Some(json!({"value": "of A"}))).await["ok"], true);
    assert_eq!(json_of(&a, "GET", kv, None).await["value"], "of A", "A reads its value");
    assert_eq!(json_of(&b, "GET", kv, None).await["value"], Value::Null, "B reads the value of A");

    assert_eq!(json_of(&b, "POST", kv, Some(json!({"value": "of B"}))).await["ok"], true);
    assert_eq!(json_of(&b, "GET", kv, None).await["value"], "of B", "B reads its value");
    assert_eq!(json_of(&a, "GET", kv, None).await["value"], "of A", "A reads the value of B");
    close(a).await;
    close(b).await;
}

/// Ruling 20: a supervised instance binds no socket. A bind in `listeners.bind` that the supervisor gives refuses the
/// open with `invalid_config` (a bind in a file of the org is `shard_level_key`, `tests/shard_settings.rs`); the twin
/// with no bind is N1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listener_bind_refuses_a_supervised_open() {
    let app = example_copy_with_no_js_listener();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    let org = Org::of(app);
    let mut spec = org.spec("acme");
    layers_of(&mut spec).set.insert("listeners.bind".to_string(), "fbtest.greet=127.0.0.1:0/plain".to_string());
    let refused = refused(spec, "a bind").await;
    assert!(format!("{refused:#}").contains("invalid_config: the supervisor gives listeners.bind"), "{refused:#}");
}

/// Ruling 20: a supervised instance starts no TLS service. `tls.mode` on from the supervisor refuses the open with
/// `invalid_config`, before the files are read; the twin with `tls.mode` off is N1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_on_refuses_a_supervised_open() {
    let org = Org::example();
    let mut spec = org.spec("acme");
    let set = &mut layers_of(&mut spec).set;
    set.insert("http.publicUrl".to_string(), "https://acme.example.com".to_string());
    set.insert("tls.mode".to_string(), "files".to_string());
    set.insert("tls.certFile".to_string(), org.supervisor.path().join("no.crt").display().to_string());
    set.insert("tls.keyFile".to_string(), org.supervisor.path().join("no.key").display().to_string());
    let refused = refused(spec, "tls.mode on").await;
    assert!(format!("{refused:#}").contains("invalid_config: the supervisor gives tls.mode on"), "{refused:#}");
}

/// Ruling 2b: a shard never builds. A supervised open with no prebuilt directory, or with a native platform that no
/// prebuilt native directory gives, is `prebuilt_required`; the twin with the prebuilt directory is N1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_supervised_open_needs_a_prebuilt_directory() {
    let org = Org::example();
    let mut spec = org.spec("acme");
    spec.prebuilt = None;
    let error = refused(spec, "no prebuilt directory").await;
    assert!(format!("{error:#}").starts_with("prebuilt_required"), "{error:#}");
    let mut spec = org.spec("acme");
    spec.settings.native.platforms = vec![ferrobase_build::Platform::Ios];
    let error = refused(spec, "a native platform to build").await;
    assert!(format!("{error:#}").starts_with("prebuilt_required"), "{error:#}");
}

/// The engine counts of a spec are the ones that `kept_full` watches: counts past their bound end it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kept_full_ends_when_the_counts_pass_their_bound() {
    let org = Org::example();
    let mut spec = org.spec("acme");
    let counts = EngineCounts::new();
    spec.engine_counts = Arc::clone(&counts);
    let instance = open(spec).await.unwrap().instance;
    let kept = instance.kept_full();
    for _ in 0..=ferrobase_js::MAX_KEPT_RUNTIMES {
        counts.note_kept_for_tests();
    }
    tokio::time::timeout(HANG_GUARD, kept).await.expect("kept_full ends past the bound");
    close(instance).await;
}

/// Task 1 of plan test-e2e (ruling 1a): an instance opened with `Embedding::Bound` binds no HTTP socket; the slot of
/// `test-server` serves it on a listener of the caller. A request and a WebSocket upgrade go through the forward to the
/// router of the instance, `open_sockets` reads the hub of that instance, and the close of the slot closes its sockets in
/// order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bound_instance_serves_through_the_slot_of_the_test_server() {
    let org = Org::example();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let spec = InstanceSpec {
        app_dir: org.app.path(),
        data: org.data.path(),
        prebuilt: Some(org.prebuilt.path()),
        source_maps: false,
        settings: Settings {
            backup: backup_in(org.data.path()),
            // As `test-server`: the server's own address, with no config file of the machine.
            auth: ferrobase::AuthStart {
                flags: vec![("http.publicUrl".to_string(), "http://127.0.0.1".to_string())],
                no_config: true,
                ..ferrobase::AuthStart::default()
            },
            ..Settings::default()
        },
        auth: AuthServe::product(),
        engine_counts: EngineCounts::new(),
        embedding: Embedding::Bound { port },
    };
    let Opened { instance, ready } = open(spec).await.unwrap();
    assert_eq!(ready["url"], format!("http://127.0.0.1:{port}"), "the url is the one of the caller's listener: {ready}");
    let slot = ferrobase::test_server::Slot::new(instance);
    let served = ferrobase_log::spawn(slot.serve(tcp));
    let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
    let response = client.get(format!("http://127.0.0.1:{port}/")).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let index = response.text().await.unwrap();
    assert!(index.contains("<script type=\"module\""), "the forward gives the web app of the instance: {index}");
    assert_eq!(slot.open_sockets().await, 0);
    let (mut alice, _) = common::connect_as(port, org.data.path(), "alice", None).await;
    assert_eq!(slot.open_sockets().await, 1, "the upgrade went through the forward to the hub of the instance");
    let closed = tokio::time::timeout(HANG_GUARD, slot.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "the close stops in order: {closed:?}");
    assert_eq!(alice.read_close().await, Some((1001, "the server stops".to_string())));
    assert_eq!(slot.open_sockets().await, 0, "no instance after the close");
    served.abort();
}
