//! The router and the listener of `fbtest` on a real database (plan 4b, fix round 1 of Task 4).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{Database, Options, PackageAccess, PackageName, Peers, Schema};
use ferrobase_js::{PackageSecretError, PackageSecrets};
use ferrobase_packages::rust_package::{PackageContext, RustPackage};
use ferrobase_pkg_fbtest::Fbtest;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tower::ServiceExt;

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<zeroize::Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

struct Fixture {
    cx: Arc<PackageContext>,
    _dir: tempfile::TempDir,
}

/// A context of `fbtest` with its private table, and the bound socket `greet` when `listener` is given.
fn fixture(listener: Option<std::net::TcpListener>) -> Fixture {
    let dir = ferrobase_testlog::private_tempdir();
    let database = Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open");
    database
        .with_writer(|conn| conn.execute_batch("CREATE TABLE _fbtest_tokens (id TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL) STRICT;"))
        .expect("writer")
        .expect("table");
    let package = PackageName::parse("fbtest").expect("name");
    let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
    let scope = PackageScope { package: package.clone(), private_tables: ["_fbtest_tokens".to_string()].into(), access };
    let listeners = listener.map(|socket| ("greet".to_string(), socket)).into_iter().collect();
    let cx = PackageContext::new(
        package,
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        BTreeMap::from([("greeting".to_string(), Some(json!("hello")))]),
        Arc::new(NoSecrets),
        listeners,
    );
    Fixture { cx: Arc::new(cx), _dir: dir }
}

async fn send(router: &axum::Router, method: Method, uri: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder().method(method).uri(uri).body(Body::from(body.to_string())).expect("request");
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096).await.expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_token_sent_two_times_is_a_client_error_with_a_code() {
    let fixture = fixture(None);
    let router = Fbtest::default().router(&fixture.cx);

    let (first, _) = send(&router, Method::POST, "/api/fbtest/tokens", "abc").await;
    assert_eq!(first, StatusCode::NO_CONTENT);
    let (second, body) = send(&router, Method::POST, "/api/fbtest/tokens", "abc").await;
    assert_eq!(second, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "fbtest_token_exists");

    // The twin: a new token passes, and the state counts the two tokens that were stored.
    let (other, _) = send(&router, Method::POST, "/api/fbtest/tokens", "abd").await;
    assert_eq!(other, StatusCode::NO_CONTENT);
    let (_, state) = send(&router, Method::GET, "/api/fbtest/state", "").await;
    assert_eq!(state["tokens"], 2);
}

/// The fallback of the router (plan dav-1c, ruling 14) answers a path outside the package's own paths with the path and
/// the method; a path below `/api/fbtest` or `/.well-known/fbtest` that no route has is 404.
#[tokio::test]
async fn the_fallback_answers_a_claimed_path_and_not_an_own_path() {
    let fixture = fixture(None);
    let router = Fbtest::default().router(&fixture.cx);
    let propfind = Method::from_bytes(b"PROPFIND").expect("method");
    assert_eq!(send(&router, propfind, "/fbalias/x", "").await, (StatusCode::OK, json!({"claimed": "/fbalias/x", "method": "PROPFIND"})));
    assert_eq!(send(&router, Method::GET, "/fbtestx", "").await, (StatusCode::OK, json!({"claimed": "/fbtestx", "method": "GET"})));
    for path in ["/api/fbtest/nothing", "/api/fbtest"] {
        let (status, body) = send(&router, Method::POST, path, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert_eq!(body["error"]["code"], "not_found", "{path}: {body}");
    }
    let (status, body) = send(&router, Method::GET, "/api/fbtest/echo-of?package=crm&text=a", "").await;
    assert_eq!((status, &body["error"]["code"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("fbtest_no_pool")), "{body}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_handle_that_drops_without_stop_ends_the_listener_task() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = socket.local_addr().expect("addr");
    let fixture = fixture(Some(socket));
    let handle = Fbtest::default().start(fixture.cx.clone()).await.expect("start");

    // The twin: while the handle lives, the task greets.
    let mut stream = tokio::net::TcpStream::connect(address).await.expect("connect");
    let mut text = String::new();
    stream.read_to_string(&mut text).await.expect("read");
    assert_eq!(text, "hello\r\n");

    drop(handle);
    // One yield lets the runtime (one thread) run the cancelled task, which drops the listener.
    tokio::task::yield_now().await;
    assert!(tokio::net::TcpStream::connect(address).await.is_err(), "the listener is closed");
}
