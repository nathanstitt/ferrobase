//! The files service in `serve` and `dev` (plan 1e-2, Task 11): the routes are served after the ready line, the start
//! empties `tmp`, the rule of plain HTTP of `/api/auth` holds for the file routes, and the trim runs each hour of the
//! clock. Each wait is on the ready line, an answer or an event of the test clock; `HANG_GUARD` is a failure.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[path = "common/dev.rs"]
#[expect(dead_code, reason = "the harness is shared with the other tests of the dev session")]
mod dev;
#[path = "common/files_scene.rs"]
#[expect(dead_code, reason = "the scene is shared with the other tests of the files routes")]
mod files_scene;

use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use common::{EXAMPLE, start_app};
use dev::{Harness, repo};
use ferrobase::file_settings::FileSettings;
use ferrobase::files_http::start_trim;
use ferrobase_data::Clock;
use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use files_scene::{Scene, code, guard};
use serde_json::Value;
use tokio::sync::mpsc;
use tower::ServiceExt;

/// The status, the `x-content-type-options` header and the JSON body of a refused request.
fn refused(result: Result<ureq::Response, ureq::Error>) -> (u16, Option<String>, Value) {
    match result {
        Err(ureq::Error::Status(status, response)) => {
            let nosniff = response.header("x-content-type-options").map(ToString::to_string);
            (status, nosniff, serde_json::from_str(&response.into_string().unwrap()).unwrap_or(Value::Null))
        }
        other => panic!("not a refusal: {other:?}"),
    }
}

/// W1: the three routes are served after the ready line (the 401 and 404 of the files router, not the 404 of
/// `/api/{*rest}`), with `nosniff`.
#[test]
fn the_routes_are_served() {
    let data = tempfile::tempdir().unwrap();
    let server = start_app(Path::new(EXAMPLE), data.path());
    let url = &server.url;

    let (status, nosniff, body) = refused(ureq::post(&format!("{url}/api/files")).send_bytes(b"hello"));
    assert_eq!((status, code(&body)), (401, "invalid_token"), "{body}");
    assert_eq!(nosniff.as_deref(), Some("nosniff"));

    let (status, _, body) = refused(ureq::get(&format!("{url}/api/files/{}", test_id("none"))).call());
    assert_eq!((status, code(&body)), (404, "not_found"), "{body}");

    let (status, nosniff, body) =
        refused(ureq::post(&format!("{url}/api/files/sign")).set("content-type", "application/json").send_string("{\"ids\":[]}"));
    assert_eq!((status, code(&body)), (401, "invalid_token"), "{body}");
    assert_eq!(nosniff.as_deref(), Some("nosniff"));
}

/// A stray file (a replace mark that no commit settled, a row of the trash of no blob): the next start of `serve` sweeps
/// both, before it serves. The example app has no `file` field, and the sweep keeps a reference of a field that the schema
/// does not name, so the stray reference is a mark.
#[test]
fn a_start_sweeps_the_references_and_the_blobs() {
    let data = tempfile::tempdir().unwrap();
    drop(start_app(Path::new(EXAMPLE), data.path()));
    let db = data.path().join("db/data.sqlite");
    let counts = || {
        let connection = ferrobase_data::connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let count = |sql: &str| connection.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        (count("SELECT count(*) FROM _files"), count("SELECT count(*) FROM _file_refs"), count("SELECT count(*) FROM _file_trash"))
    };
    {
        let connection = ferrobase_data::connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let (id, hash, trash) = (test_id("stray"), "a".repeat(64), "b".repeat(64));
        connection
            .execute(
                "INSERT INTO _files (id, hash, size, type, name, owner, public, created_at, attached_at) \
                 VALUES (?1, ?2, 0, 'text/plain', 'stray', NULL, 1, 0, 1)",
                rusqlite::params![id, hash],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, 'notes/notes', 'nothere', '!cover:' || ?1)",
                [&id],
            )
            .unwrap();
        connection.execute("INSERT INTO _file_trash (hash, at) VALUES (?1, 0)", [&trash]).unwrap();
    }
    assert_eq!(counts(), (1, 1, 1), "the stray file was not written");
    drop(start_app(Path::new(EXAMPLE), data.path()));
    assert_eq!(counts(), (0, 0, 0), "the start did not sweep the stray file");
}

/// W2: the start empties `<data>/files/tmp`, the leftovers of a crash.
#[test]
fn a_start_empties_tmp() {
    let data = tempfile::tempdir().unwrap();
    let tmp = data.path().join("files").join("tmp");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&tmp).unwrap();
    let left = tmp.join("left");
    std::fs::write(&left, b"half an upload").unwrap();

    let server = start_app(Path::new(EXAMPLE), data.path());
    assert!(!left.exists(), "the start left a file in tmp");
    drop(server);
}

/// W5: the rule of plain HTTP of `/api/auth` holds for `POST /api/files` in `dev`: a bearer over plain HTTP from a peer
/// that the session does not list is 403 `insecure_transport`, and the rule comes before the token.
#[tokio::test]
async fn a_bearer_over_plain_http_from_an_unlisted_peer_is_refused() {
    let h = Harness::start(&repo().join("example"), &[], |_| {}).await;
    let mut request = Request::post("/api/files").header("authorization", "Bearer not-read").body(Body::from("hello")).unwrap();
    request.headers_mut().insert("host", format!("127.0.0.1:{}", h.port).parse().unwrap());
    request.extensions_mut().insert(ConnectInfo("10.9.9.8:50000".parse::<SocketAddr>().unwrap()));
    let response = guard("the request", h.plain_peers.clone().oneshot(request)).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!((status, code(&body)), (403, "insecure_transport"), "{body}");
    h.stop().await;
}

/// A clock that tells each wait it is given, so that the test knows the trim sleeps (an event, never a poll).
struct Watched {
    inner: ferrobase_sync::test_support::TestClock,
    waits: mpsc::UnboundedSender<i64>,
}

impl Clock for Watched {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        // The receiver is gone only when the test ends.
        let _ = self.waits.send(at_ms - self.inner.now_ms());
        self.inner.sleep_until(at_ms)
    }
}

/// W4: the trim waits an hour of its clock, then deletes the unattached file that is older than `files.unattachedHours`,
/// and waits for the next hour. The second wait tells that the trim ended.
#[tokio::test]
async fn the_trim_runs_each_hour_of_the_clock() {
    let scene = Scene::start(FileSettings::default()).await;
    let (_, token) = scene.member().await;
    let (status, body) = scene.upload(&token, "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(scene.file_rows(), 1);

    let (waits_in, mut waits) = mpsc::unbounded_channel();
    let clock = Arc::new(Watched { inner: scene.auth.clock().clone(), waits: waits_in });
    let trim = start_trim(&scene.files, clock);
    let first = guard("the first wait of the trim", waits.recv()).await.unwrap();
    assert_eq!(first, 3_600_000, "the trim waits one hour");
    assert_eq!(scene.file_rows(), 1, "the trim ran before its hour");

    scene.auth.clock().advance(Duration::from_secs(25 * 3600));
    guard("the second wait of the trim", waits.recv()).await.unwrap();
    assert_eq!(scene.file_rows(), 0, "the trim did not delete the old unattached file");
    trim.abort();
    let _ = tokio::time::timeout(HANG_GUARD, trim).await;
}
