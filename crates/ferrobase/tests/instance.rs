//! One app as a value (plan 9-1, Task 1): `Instance::open` starts it, its router answers with no socket, and
//! `Instance::close` stops it in order. A supervised instance binds no TCP socket, so each request here goes to the router
//! with `oneshot` and a `ConnectInfo` of a loopback peer, as a shard gives it.
//!
//! Test rules: no sleep, no poll, no fixed port. `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{net::SocketAddr, path::Path, sync::Arc};

use axum::{body::Body, extract::ConnectInfo, http::Request};
use common::{
    PUBLIC_URL, copy_dir, example_copy,
    in_process::{backup_in, org_layers},
    private_dir,
};
use ferrobase::{AuthServe, Embedding, Instance, InstanceSpec, Opened, Settings};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// The peer of each request: a loopback address, as the shard front gives it.
const PEER: ([u8; 4], u16) = ([127, 0, 0, 1], 40_000);

/// The spec of an instance of `app` on `data`, with the settings of `serve_counted`.
fn spec<'a>(app: &'a Path, data: &'a Path, embedding: Embedding) -> InstanceSpec<'a> {
    let flags = vec![("http.publicUrl".to_string(), PUBLIC_URL.to_string())];
    let settings = Settings { auth: ferrobase::AuthStart { flags, ..Default::default() }, backup: backup_in(data), ..Settings::default() };
    InstanceSpec {
        app_dir: app,
        data,
        prebuilt: None,
        source_maps: false,
        settings,
        auth: AuthServe::product(),
        engine_counts: EngineCounts::new(),
        embedding,
    }
}

/// A supervised spec, with the org `org`: the public URL comes from the `set` of the supervisor, and its env file is in
/// the data directory.
fn supervised<'a>(app: &'a Path, data: &'a Path, org: &str) -> InstanceSpec<'a> {
    spec(app, data, Embedding::Supervised { org: org.to_string(), layers: org_layers(data, "") })
}

/// The layers of a supervised `spec`.
fn layers_of<'a, 'b>(spec: &'b mut InstanceSpec<'a>) -> &'b mut ferrobase::shard_settings::OrgLayers {
    match &mut spec.embedding {
        Embedding::Supervised { layers, .. } => layers,
        Embedding::Standalone { .. } => panic!("the spec is not supervised"),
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
    let (app, data) = (example_copy(), private_dir());
    let Opened { instance, ready } = open(supervised(app.path(), data.path(), "acme")).await.unwrap();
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
    let (app, data) = (example_copy(), private_dir());
    let first = open(supervised(app.path(), data.path(), "acme")).await.unwrap().instance;
    let refused = open(supervised(app.path(), data.path(), "acme-twin")).await.err().expect("the twin open is refused");
    assert!(format!("{refused:#}").contains("data_dir_locked"), "the twin open fails with data_dir_locked: {refused:#}");
    let (status, _) = request(&first, "GET", "/", None).await;
    assert_eq!(status, 200, "the first instance still serves after the refused twin");
    close(first).await;

    let second = open(supervised(app.path(), data.path(), "acme")).await.unwrap().instance;
    let (status, _) = request(&second, "GET", "/", None).await;
    assert_eq!(status, 200, "the second open of the closed directory serves");
    close(second).await;
}

/// A copy of the example with the server code of the fixture `two_apps` (a `kv` route), as `tests/two_apps.rs` makes.
fn two_apps_example() -> tempfile::TempDir {
    let app = example_copy();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/two_apps"), app.path());
    let index = app.path().join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    std::fs::write(&index, source + "import './two-apps'\n").unwrap();
    app
}

/// N3: two instances in one process, each on its own data directory: the router of each one answers its own value only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_instances_in_one_process() {
    let (app_a, data_a, app_b, data_b) = (two_apps_example(), private_dir(), two_apps_example(), private_dir());
    let a = open(supervised(app_a.path(), data_a.path(), "a")).await.unwrap().instance;
    let b = open(supervised(app_b.path(), data_b.path(), "b")).await.unwrap().instance;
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
    let (app, data) = (example_copy(), private_dir());
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    let mut spec = supervised(app.path(), data.path(), "acme");
    layers_of(&mut spec).set.insert("listeners.bind".to_string(), "fbtest.greet=127.0.0.1:0/plain".to_string());
    let refused = open(spec).await.err().expect("a bind refuses the open");
    assert!(format!("{refused:#}").contains("invalid_config: the supervisor gives listeners.bind"), "{refused:#}");
}

/// Ruling 20: a supervised instance starts no TLS service. `tls.mode` on from the supervisor refuses the open with
/// `invalid_config`, before the files are read; the twin with `tls.mode` off is N1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_on_refuses_a_supervised_open() {
    let (app, data) = (example_copy(), private_dir());
    let mut spec = supervised(app.path(), data.path(), "acme");
    let set = &mut layers_of(&mut spec).set;
    set.insert("http.publicUrl".to_string(), "https://acme.example.com".to_string());
    set.insert("tls.mode".to_string(), "files".to_string());
    set.insert("tls.certFile".to_string(), data.path().join("no.crt").display().to_string());
    set.insert("tls.keyFile".to_string(), data.path().join("no.key").display().to_string());
    let refused = open(spec).await.err().expect("tls.mode on refuses the open");
    assert!(format!("{refused:#}").contains("invalid_config: the supervisor gives tls.mode on"), "{refused:#}");
}

/// The engine counts of a spec are the ones that `kept_full` watches: counts past their bound end it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kept_full_ends_when_the_counts_pass_their_bound() {
    let (app, data) = (example_copy(), private_dir());
    let mut spec = supervised(app.path(), data.path(), "acme");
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
