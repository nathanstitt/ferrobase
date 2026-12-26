//! The thumbnail route and `files.get` of server code share one thumbnail work (the cap of 2 decodes is one for both) in
//! a running server, after a package operation, and in a dev session. The count of decodes of the work of the file routes
//! shows it: it rises for a thumbnail that server code makes first, and for one that the route makes first.
//!
//! Test rules: no sleep, no poll, no fixed port. `HANG_GUARD` is a failure path only.
use crate::{common, dev};

use std::{net::SocketAddr, path::Path};

use axum::{Router, body::Body, extract::ConnectInfo, http::Request, response::Response};
use common::{copy_dir, ferrobase, in_process::backup_in};
use ferrobase::{AuthServe, AuthStart, Embedding, Instance, InstanceSpec, Settings, thumbs_http::ThumbWork};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::Value;
use tower::ServiceExt as _;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/thumb_app");

/// A PNG of one colour: each `shade` is another blob, which has no stored thumbnail yet.
fn png(shade: u8) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    RgbaImage::from_pixel(128, 128, Rgba([shade, 0, 0, 255])).write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

fn request(method: &str, path: &str, body: Vec<u8>) -> Request<Body> {
    Request::builder().method(method).uri(path).body(Body::from(body)).unwrap()
}

/// The answer of a server that a test drives with no listener.
trait Sends {
    async fn answer(&self, request: Request<Body>) -> Response;

    /// The body of the answer, which must be a 200.
    async fn ok(&self, request: Request<Body>) -> Vec<u8> {
        let what = format!("{} {}", request.method(), request.uri());
        let response = self.answer(request).await;
        let status = response.status();
        let body =
            tokio::time::timeout(HANG_GUARD, axum::body::to_bytes(response.into_body(), usize::MAX)).await.expect("the body ends").unwrap();
        assert_eq!(status, 200, "{what}: {}", String::from_utf8_lossy(&body));
        body.to_vec()
    }
}

impl Sends for Router {
    async fn answer(&self, mut request: Request<Body>) -> Response {
        request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
        tokio::time::timeout(HANG_GUARD, self.clone().oneshot(request)).await.expect("the answer comes").unwrap()
    }
}

impl Sends for dev::Harness {
    async fn answer(&self, request: Request<Body>) -> Response {
        self.request(request).await
    }
}

/// A new picture of the colour `shade`.
async fn make(server: &impl Sends, shade: u8) -> String {
    let body = server.ok(request("POST", "/api/demo/make", png(shade))).await;
    serde_json::from_slice::<Value>(&body).unwrap()["id"].as_str().unwrap().to_string()
}

/// Server code makes the thumbnail of one picture and the route that of another: `work`, which is the work of the file
/// routes, counts both decodes, and no more for the second read of each.
async fn assert_one_work(server: &impl Sends, work: &ThumbWork, shades: [u8; 2]) {
    let by_code = |id: &str| request("GET", &format!("/api/demo/thumb?id={id}"), Vec::new());
    let by_route = |id: &str| request("GET", &format!("/api/files/{id}/thumb/64x64"), Vec::new());
    let start = work.decodes();

    let first = make(server, shades[0]).await;
    let thumbnail = server.ok(by_code(&first)).await;
    assert_eq!(work.decodes(), start + 1, "server code decodes in the work of the file routes");
    assert_eq!(server.ok(by_route(&first)).await, thumbnail);
    assert_eq!(work.decodes(), start + 1, "the route reads the thumbnail that server code made");

    let second = make(server, shades[1]).await;
    let thumbnail = server.ok(by_route(&second)).await;
    assert_eq!(work.decodes(), start + 2, "the route decodes in the same work");
    assert_eq!(server.ok(by_code(&second)).await, thumbnail);
    assert_eq!(work.decodes(), start + 2);
}

/// `serve`, also with the pool that a package operation loads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instance_has_one_thumbnail_work_also_after_an_operation() {
    let root = ferrobase_testlog::private_tempdir();
    copy_dir(Path::new(FIXTURE), root.path());
    let app = root.path().join("app");
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.join("node_modules")).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let flags = vec![("http.publicUrl".to_string(), common::PUBLIC_URL.to_string())];
    let spec = InstanceSpec {
        app_dir: &app,
        data: data.path(),
        prebuilt: None,
        source_maps: false,
        settings: Settings { auth: AuthStart { flags, ..Default::default() }, backup: backup_in(data.path()), ..Settings::default() },
        auth: AuthServe::product(),
        engine_counts: EngineCounts::new(),
        embedding: Embedding::Standalone { port: 0 },
    };
    let opened = tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends").unwrap();
    let instance = opened.instance;
    let (router, work) = (instance.router(), instance.thumb_work_for_tests());

    assert_one_work(&router, &work, [10, 20]).await;

    let mut install = ferrobase(&["package", "install"]);
    install.arg(root.path().join("extra").canonicalize().unwrap()).arg("--app").arg(&app).arg("--data").arg(data.path()).arg("--json");
    let output = ferrobase_log::spawn_blocking(move || common::guarded_output(&mut install)).await.unwrap();
    assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert_eq!(router.ok(request("GET", "/api/extra/hello", Vec::new())).await, b"extra", "the new pool serves");

    assert_one_work(&router, &work, [30, 40]).await;

    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "{closed:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dev_session_has_one_thumbnail_work() {
    let package = |file: &str| std::fs::read_to_string(format!("{FIXTURE}/app/packages/demo/{file}")).unwrap();
    let files = ["manifest.ts", "schema.ts", "migrations/0001_init.sql", "server/index.ts"];
    let texts: Vec<(String, String)> = files.iter().map(|file| (format!("packages/demo/{file}"), package(file))).collect();
    let added: Vec<(&str, &str)> = texts.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    let harness = dev::Harness::start(&dev::repo().join("e2e/fixture-dev"), &added, |_| {}).await;
    let work = harness.thumbs.clone();

    assert_one_work(&harness, &work, [10, 20]).await;

    harness.stop().await;
}
