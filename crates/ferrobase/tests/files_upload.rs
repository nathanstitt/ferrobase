//! The upload `POST /api/files` (part 1e-2, Task 8, a security task): who may upload, the size limit on the bytes read,
//! the slots of uploads at one time, the name header, a body that is cut or idle, and the headers of each answer.
//!
//! The router is the file router of `ferrobase::files_http` over the auth service of a `TestAuth`; a request goes to it
//! with `oneshot`. A held upload has a channel body that the test fills; time moves only on the test clock. The cases of
//! a refusal that the client must read after its whole body use a loopback socket (G53).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only.
use crate::files_scene;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request};
use bytes::Bytes;
use ferrobase::file_settings::FileSettings;
use ferrobase::routes_http::{CallerRefusal, RouteCaller};
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_data::WriteError;
use ferrobase_js::RouteIdentity;
use files_scene::{Scene, code, send_from};
use serde_json::{Value, json};

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Each answer has `nosniff`; each error answer has `no-store`.
fn assert_safe_headers(status: u16, headers: &HeaderMap) {
    assert_eq!(header(headers, "x-content-type-options"), Some("nosniff"), "{status}");
    if status >= 400 {
        assert_eq!(header(headers, "cache-control"), Some("no-store"), "{status}");
    }
}

/// A caller source whose throttle refuses each request, and that gives the real callers.
struct Throttled(Arc<dyn RouteCaller>);

impl RouteCaller for Throttled {
    fn admit(&self, _peer: std::net::IpAddr, _forwarded_for: Option<&str>) -> Result<(), CallerRefusal> {
        Err(CallerRefusal { code: "rate_limited", status: 429, message: "slow down".to_string(), retry_after: Some(7) })
    }

    fn caller<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = Result<RouteIdentity, CallerRefusal>> + Send + 'a>> {
        self.0.caller(token)
    }
}

/// The settings of the tests: 1 MiB, two uploads at one time, one for each user.
fn settings() -> FileSettings {
    FileSettings { max_upload_mb: 1, uploads: 2, uploads_per_user: 1, ..FileSettings::default() }
}

const LIMIT: u64 = 1024 * 1024;

fn post(token: Option<&str>, headers: &[(&str, &str)], body: Body) -> Request<Body> {
    let mut request = Request::builder().method("POST").uri("/api/files");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(body).unwrap()
}

fn json_of(bytes: &Bytes) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

/// The two chunks of 600 KiB that are over the limit when they come together.
fn big_chunks() -> Body {
    let chunk = Bytes::from(vec![b'x'; 600 * 1024]);
    let chunks: Vec<Result<Bytes, std::io::Error>> = vec![Ok(chunk.clone()), Ok(chunk)];
    Body::from_stream(futures_util::stream::iter(chunks))
}

/// A store that is full: its `put` fails with `StorageFull`; each other call goes to the local store.
#[derive(Debug)]
struct FullStore(ferrobase_data::files::LocalBlobs);

impl ferrobase_data::files::BlobStore for FullStore {
    fn put<'a>(&'a self, _hash: &'a str, _temp: ferrobase_data::files::TempBlob) -> ferrobase_data::files::StoreFuture<'a, ()> {
        Box::pin(async { Err(std::io::Error::from(std::io::ErrorKind::StorageFull)) })
    }

    fn open<'a>(
        &'a self,
        hash: &'a str,
        range: Option<ferrobase_data::files::ByteRange>,
    ) -> ferrobase_data::files::StoreFuture<'a, ferrobase_data::files::BlobStream> {
        ferrobase_data::files::BlobStore::open(&self.0, hash, range)
    }

    fn delete<'a>(&'a self, hash: &'a str) -> ferrobase_data::files::StoreFuture<'a, bool> {
        ferrobase_data::files::BlobStore::delete(&self.0, hash)
    }

    fn exists<'a>(&'a self, hash: &'a str) -> ferrobase_data::files::StoreFuture<'a, bool> {
        ferrobase_data::files::BlobStore::exists(&self.0, hash)
    }

    fn presign_get<'a>(
        &'a self,
        hash: &'a str,
        get: ferrobase_data::files::PresignGet<'a>,
    ) -> ferrobase_data::files::StoreFuture<'a, Option<String>> {
        self.0.presign_get(hash, get)
    }

    fn identity(&self) -> ferrobase_data::files::StoreIdentity {
        self.0.identity()
    }
}

/// F5: an upload to a full store is `507 no_space` and leaves no row. The twin is U1 (the same upload to a store with room).
#[tokio::test]
async fn a_client_upload_to_a_full_store_is_507() {
    let scene = Scene::start_with_store(settings(), |root| {
        let local = ferrobase_data::files::LocalBlobs::at(root).unwrap_or_else(|error| panic!("the local store does not open: {error}"));
        Some(Arc::new(FullStore(local)))
    })
    .await;
    let (_user, token) = scene.member().await;
    let (status, body) = scene.upload(&token, "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 507, "{body}");
    assert_eq!(body["error"]["code"], "no_space", "{body}");
    assert_eq!(scene.file_rows(), 0);
}

/// U1: a member's upload gives its row, owned by the member and not attached.
#[tokio::test]
async fn an_upload_gives_its_row() {
    let scene = Scene::start(settings()).await;
    let (user, token) = scene.member().await;
    let (status, body) = scene.upload(&token, "a%20b.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap_or_else(|| panic!("no id in {body}")).to_string();
    assert!(ferrobase_data::is_ulid(&id), "{id}");
    assert_eq!(body, json!({"id": id, "size": 5, "type": "text/plain", "name": "a b.txt"}));

    let files = scene.files.clone();
    let row = ferrobase_log::spawn_blocking(move || files.get(&id)).await.unwrap().unwrap().expect("the row of the upload");
    assert_eq!(row.owner.as_ref().map(ToString::to_string), Some(user));
    assert_eq!(row.attached_at, None);
    assert_eq!(scene.file_rows(), 1);
}

/// U1b: a claimed type over 255 bytes is not stored, as any other bad claim: the type is `application/octet-stream`. The
/// twin: a claim of 255 bytes is stored.
#[tokio::test]
async fn a_long_claimed_type_falls_back() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let long = format!("{}/{}", "a".repeat(150), "b".repeat(149));
    let (status, body) = scene.upload(&token, "a.bin", &long, b"hello").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["type"], json!("application/octet-stream"), "300 bytes: {body}");
    let kept = format!("{}/{}", "a".repeat(150), "b".repeat(104));
    let (status, body) = scene.upload(&token, "a.bin", &kept, b"hello").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["type"], json!(kept), "255 bytes: {body}");
}

/// U2: no bearer and an API token without `write` are refused, and no row is made; the twin (a token with `write`)
/// uploads.
#[tokio::test]
async fn no_bearer_and_a_read_only_token() {
    let scene = Scene::start(settings()).await;
    let user = scene.auth.make_user("member").await;

    let (status, _, bytes) = scene.send(post(None, &[("x-file-name", "a.txt")], Body::from("hello"))).await;
    assert_eq!(status, 401);
    assert_eq!(code(&json_of(&bytes)), "invalid_token");

    let read_only = scene.auth.api_token(&user, &["read"]).await;
    let (status, body) = scene.upload(&read_only, "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(code(&body), "insufficient_scope");

    let (status, body) = scene.upload("not-a-token", "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(code(&body), "invalid_token");
    assert_eq!(scene.file_rows(), 0, "no refused upload makes a row");

    let writer = scene.auth.api_token(&user, &["write"]).await;
    let (status, body) = scene.upload(&writer, "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "the twin: a token with the scope write uploads: {body}");
    assert_eq!(scene.file_rows(), 1);
}

/// U3: a body over the limit is refused with `Content-Length` (at once) and without it (when the stream passes the
/// limit); no temp file and no row stay. The twin: a body under the limit passes.
#[tokio::test]
async fn over_the_limit() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;

    let declared = post(Some(&token), &[("content-length", "2097152"), ("x-file-name", "big.bin")], Body::empty());
    let (status, _, bytes) = scene.send(declared).await;
    let body = json_of(&bytes);
    assert_eq!(status, 413, "{body}");
    assert_eq!(code(&body), "too_large");
    assert_eq!(body["error"]["limit"], LIMIT);

    let (status, _, bytes) = scene.send(post(Some(&token), &[("x-file-name", "big.bin")], big_chunks())).await;
    let body = json_of(&bytes);
    assert_eq!(status, 413, "{body}");
    assert_eq!(code(&body), "too_large");
    assert_eq!(body["error"]["limit"], LIMIT);

    assert_eq!(scene.file_rows(), 0);
    assert_eq!(scene.tmp_entries(), Vec::<String>::new());

    let (status, body) = scene.upload(&token, "ok.bin", "application/octet-stream", &vec![b'x'; 600 * 1024]).await;
    assert_eq!(status, 200, "the twin: 600 KiB is under the limit: {body}");
    assert_eq!(body["size"], 600 * 1024);
}

/// U3 (cut): a body that ends with a read error stores nothing and is `upload_cut` (a closed channel with no error would
/// count as a whole upload); so does a body that ends short of its `Content-Length`. The twins: a body that ends clean at
/// its declared length is stored.
#[tokio::test]
async fn a_cut_body_stores_nothing() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;

    let held = scene.hold(&token).await;
    let (status, body) = held.cut().await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(code(&body), "upload_cut");
    assert_eq!(scene.file_rows(), 0);
    assert_eq!(scene.tmp_entries(), Vec::<String>::new());

    let short = post(Some(&token), &[("content-length", "10"), ("x-file-name", "short.txt")], Body::from("hello"));
    let (status, _, bytes) = scene.send(short).await;
    assert_eq!(status, 400, "{}", json_of(&bytes));
    assert_eq!(code(&json_of(&bytes)), "upload_cut");
    assert_eq!(scene.file_rows(), 0);
    assert_eq!(scene.tmp_entries(), Vec::<String>::new());

    let whole = post(Some(&token), &[("content-length", "5"), ("x-file-name", "whole.txt")], Body::from("hello"));
    let (status, _, bytes) = scene.send(whole).await;
    assert_eq!(status, 200, "the twin: {}", json_of(&bytes));
    assert_eq!(scene.file_rows(), 1);
}

/// U4: a name that is not UTF-8 or holds a control character is refused; no header gives the name `file`.
#[tokio::test]
async fn the_name_header() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    for name in ["%FF", "a%0Ab"] {
        let (status, body) = scene.upload(&token, name, "text/plain", b"hello").await;
        assert_eq!(status, 400, "{name}: {body}");
        assert_eq!(code(&body), "invalid_request");
    }
    assert_eq!(scene.file_rows(), 0);

    let (status, _, bytes) = scene.send(post(Some(&token), &[], Body::from("hello"))).await;
    let body = json_of(&bytes);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["name"], "file");
    assert_eq!(scene.file_rows(), 1);
}

/// U5: the slots. A held upload holds the slot of its user; another upload of that user is `too_many_uploads`, and an
/// upload of another user passes. Two held uploads fill the total and a third user is refused. A slot comes back when
/// its upload ends.
#[tokio::test]
async fn the_slots() {
    let scene = Scene::start(settings()).await;
    let (_, a) = scene.member().await;
    let (_, b) = scene.member().await;
    let (_, c) = scene.member().await;
    let (_, d) = scene.member().await;

    let held_a = scene.hold(&a).await;
    let refused = scene.send(post(Some(&a), &[("x-file-name", "two.txt")], Body::from("hello"))).await;
    assert_eq!(refused.0, 429, "{}", json_of(&refused.2));
    assert_eq!(code(&json_of(&refused.2)), "too_many_uploads");
    assert_eq!(refused.1.get("retry-after").and_then(|value| value.to_str().ok()), Some("1"));

    let (status, body) = scene.upload(&b, "b.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "the twin: another user passes while A is held: {body}");

    let held_b = scene.hold(&b).await;
    let (status, body) = scene.upload(&c, "c.txt", "text/plain", b"hello").await;
    assert_eq!(status, 429, "the total of 2 is full: {body}");
    assert_eq!(code(&body), "too_many_uploads");
    let (status, body) = scene.upload(&d, "d.txt", "text/plain", b"hello").await;
    assert_eq!(status, 429, "{body}");

    for held in [held_a, held_b] {
        let (status, body) = held.cut().await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(code(&body), "upload_cut");
    }
    let (status, body) = scene.upload(&a, "again.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "the slots are back: {body}");
    let (status, body) = scene.upload(&c, "c.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "{body}");
}

/// U5 (drop): a request that the client drops gives its slot back.
#[tokio::test]
async fn a_dropped_request_gives_its_slot_back() {
    let scene = Scene::start(settings()).await;
    let (_, a) = scene.member().await;
    let held = scene.hold(&a).await;
    let (_, _, bytes) = scene.send(post(Some(&a), &[], Body::from("hello"))).await;
    assert_eq!(code(&json_of(&bytes)), "too_many_uploads", "the positive control: the slot is held");
    // The handler future is dropped with its task, as a connection that closes drops it.
    held.abort().await;
    let (status, body) = scene.upload(&a, "again.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(scene.tmp_entries(), Vec::<String>::new());
}

/// U6: an upload with no frame for 30 s of the service clock is `upload_idle`; no row and no temp file stay.
#[tokio::test]
async fn an_idle_upload_ends() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let held = scene.hold(&token).await;
    scene.auth.clock().advance(std::time::Duration::from_millis(files_scene::IDLE_MS as u64));
    let (status, body) = held.answer().await;
    assert_eq!(status, 408, "{body}");
    assert_eq!(code(&body), "upload_idle");
    assert_eq!(scene.file_rows(), 0);
    assert_eq!(scene.tmp_entries(), Vec::<String>::new());
}

/// U7: each answer has `nosniff`, and each error answer has `no-store`.
#[tokio::test]
async fn nosniff_and_no_store() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let user = scene.auth.make_user("member").await;
    let read_only = scene.auth.api_token(&user, &["read"]).await;

    let answers = [
        scene.send(post(Some(&token), &[("x-file-name", "a.txt")], Body::from("hello"))).await,
        scene.send(post(None, &[], Body::from("hello"))).await,
        scene.send(post(Some(&read_only), &[], Body::from("hello"))).await,
        scene.send(post(Some(&token), &[("content-length", "2097152")], Body::empty())).await,
        scene.send(post(Some(&token), &[], big_chunks())).await,
        scene.send(post(Some(&token), &[("x-file-name", "%FF")], Body::from("hello"))).await,
    ];
    let statuses: Vec<u16> = answers.iter().map(|answer| answer.0).collect();
    assert_eq!(statuses, [200, 401, 403, 413, 413, 400]);
    for (status, headers, _) in &answers {
        assert_eq!(headers.get("x-content-type-options").and_then(|value| value.to_str().ok()), Some("nosniff"), "{status}");
        if *status >= 400 {
            assert_eq!(headers.get("cache-control").and_then(|value| value.to_str().ok()), Some("no-store"), "{status}");
        }
    }
}

/// U8: the headers on the answers of a full set of slots (429), an idle upload (408) and a cut upload (400).
#[tokio::test]
async fn the_headers_on_429_408_and_a_cut() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let held = scene.hold(&token).await;
    let (status, headers, _) = scene.send(post(Some(&token), &[], Body::from("hello"))).await;
    assert_eq!(status, 429);
    assert_safe_headers(status, &headers);

    scene.auth.clock().advance(std::time::Duration::from_millis(files_scene::IDLE_MS as u64));
    let (status, headers, _) = held.answer_full().await;
    assert_eq!(status, 408);
    assert_safe_headers(status, &headers);

    let held = scene.hold(&token).await;
    let (status, headers, _) = held.cut_full().await;
    assert_eq!(status, 400);
    assert_safe_headers(status, &headers);
}

/// U9: an impersonation session may not upload (spec 21: no write of an impersonation session without a mark of its actor);
/// the refusal comes before the body is read, and no row is made. The twin: the target's own session uploads.
#[tokio::test]
async fn an_impersonation_session_cannot_upload() {
    let scene = Scene::start(settings()).await;
    let (_, own) = scene.member().await;
    let target = scene.auth.make_user("member").await;
    let actor = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&target, &actor).await;

    let (status, headers, bytes) = scene.send(post(Some(&acting.access_token), &[], Body::from("hello"))).await;
    let body = json_of(&bytes);
    assert_eq!(status, 403, "{body}");
    assert_eq!(code(&body), "not_allowed");
    assert_safe_headers(status, &headers);
    assert_eq!(scene.file_rows(), 0);

    let (status, body) = scene.upload(&own, "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "the twin: a plain session uploads: {body}");
}

/// U10: the session ends while the body waits: the whole body then stores no row. The twin: the same upload with a live
/// session stores its row.
#[tokio::test]
async fn a_session_that_ended_during_the_upload_stores_nothing() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let held = scene.hold(&token).await;
    let (status, body) = held.finish().await;
    assert_eq!(status, 200, "the twin: {body}");
    assert_eq!(scene.file_rows(), 1);

    let (_, token) = scene.member().await;
    let held = scene.hold(&token).await;
    let out = scene.auth.http().with_bearer(&token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204);
    let (status, body) = held.finish().await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(code(&body), "session_ended");
    assert_eq!(scene.file_rows(), 1, "only the row of the twin");
    assert_eq!(scene.tmp_entries(), Vec::<String>::new());
}

/// U11: the user is disabled while the body waits: no row.
#[tokio::test]
async fn a_user_disabled_during_the_upload_stores_nothing() {
    let scene = Scene::start(settings()).await;
    let (user, token) = scene.member().await;
    let held = scene.hold(&token).await;
    scene.auth.auth().fail_next_user_change();
    let (database, id) = (scene.auth.database().clone(), user);
    ferrobase_log::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&id])?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .unwrap()
    .unwrap();
    scene.auth.user_changes_settled().await;
    let (status, body) = held.finish().await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(code(&body), "session_ended");
    assert_eq!(scene.file_rows(), 0);
}

/// U12: a bearer over plain HTTP from a peer that the rule refuses is 403 `insecure_transport` before the token is read.
/// The twin: a loopback peer passes.
#[tokio::test]
async fn a_bearer_over_plain_http_from_a_refused_peer() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let router = scene.router_with(scene.caller(), PlainHttpPeers::LoopbackAnd(Vec::new()));
    let request = || post(Some(&token), &[("x-file-name", "a.txt")], Body::from("hello"));
    let (status, headers, bytes) = send_from(&router, "192.0.2.1:5000", request()).await;
    assert_eq!(status, 403, "{}", json_of(&bytes));
    assert_eq!(code(&json_of(&bytes)), "insecure_transport");
    assert_safe_headers(status, &headers);
    assert_eq!(scene.file_rows(), 0);

    let (status, _, bytes) = send_from(&router, "127.0.0.1:5000", request()).await;
    assert_eq!(status, 200, "the twin: {}", json_of(&bytes));

    let proxied = scene.router_with(scene.caller(), PlainHttpPeers::LoopbackAndProxies(vec!["192.0.2.0/24".parse().unwrap()]));
    let (status, _, bytes) = send_from(&proxied, "198.51.100.1:5000", request()).await;
    assert_eq!((status, code(&json_of(&bytes))), (403, "insecure_transport"), "outside the trusted ranges");
    let (status, _, bytes) = send_from(&proxied, "192.0.2.1:5000", request()).await;
    assert_eq!(status, 200, "a trusted proxy: {}", json_of(&bytes));
}

/// U13: the throttle of the caller source refuses before the token is read, with its wait. The twin: the real source passes.
#[tokio::test]
async fn the_throttle_refuses() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let router = scene.router_with(Arc::new(Throttled(scene.caller())), PlainHttpPeers::loopback_only());
    let (status, headers, bytes) = send_from(&router, "127.0.0.1:5000", post(Some(&token), &[], Body::from("hello"))).await;
    assert_eq!(status, 429, "{}", json_of(&bytes));
    assert_eq!(code(&json_of(&bytes)), "rate_limited");
    assert_eq!(header(&headers, "retry-after"), Some("7"));
    assert_safe_headers(status, &headers);
    assert_eq!(scene.file_rows(), 0);

    let (status, _) = scene.upload(&token, "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200);
}

/// U14: a fault of the disk is 500 `server_error` with the id of the log line, and no path. The twin: the same upload
/// when the disk works.
#[tokio::test]
async fn a_storage_fault_is_500_with_a_request_id() {
    use std::os::unix::fs::PermissionsExt as _;
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let tmp = scene.auth.data_dir().join("files").join("tmp");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o500)).unwrap();
    let (status, body) = scene.upload(&token, "a.txt", "text/plain", b"hello").await;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(status, 500, "{body}");
    assert_eq!(code(&body), "server_error");
    let id = body["error"]["requestId"].as_str().unwrap_or_else(|| panic!("no requestId in {body}"));
    assert!(id.starts_with("upload-"), "{id}");
    assert!(!body.to_string().contains(scene.auth.data_dir().to_str().unwrap()), "no path in the answer: {body}");
    assert_eq!(scene.file_rows(), 0);

    let (status, body) = scene.upload(&token, "a.txt", "text/plain", b"hello").await;
    assert_eq!(status, 200, "the twin: {body}");
}

/// The bytes of the body that a G53 client sends: far over the limit of the scene (1 MiB) and over the socket buffers of
/// a loopback link, so that a server that stops reading part way resets the connection.
const OVER: usize = 32 * 1024 * 1024;

/// Serves the router of `scene` on a loopback port that the OS gives, and gives the port.
async fn serve(scene: &Scene) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = scene.router.clone().into_make_service_with_connect_info::<std::net::SocketAddr>();
    ferrobase_log::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

/// Sends `head` and then `body` as a browser does (it reads no answer before the whole body is sent), then reads the
/// connection to its end. Gives the status line, or the error of the write or the read (a reset connection).
async fn send_whole(port: u16, head: &str, body: &[&[u8]]) -> Result<String, String> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(head.as_bytes()).await.map_err(|error| format!("the write of the head failed: {error}"))?;
    for part in body {
        stream.write_all(part).await.map_err(|error| format!("the write of the body failed: {error}"))?;
    }
    let mut answer = Vec::new();
    let read = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, stream.read_to_end(&mut answer)).await;
    read.map_err(|_| "the server did not end the connection".to_string())?.map_err(|error| format!("the read failed: {error}"))?;
    let text = String::from_utf8_lossy(&answer);
    Ok(text.lines().next().unwrap_or_default().to_string())
}

/// G53: a client that sends its whole body over the limit before it reads reads the `413`, and not a reset: with a
/// `Content-Length` (refused at once) and with a chunked body (refused when the stream passes the limit). Before the fix
/// the server read and dropped at most 2 MiB of the rest, then closed with bytes unread.
#[tokio::test]
async fn a_client_that_sends_its_whole_body_over_the_limit_reads_the_413() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let port = serve(&scene).await;
    let bytes = vec![b'x'; OVER];

    let declared = format!(
        "POST /api/files HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nX-File-Name: big.bin\r\nContent-Length: {OVER}\r\n\r\n"
    );
    let answer = send_whole(port, &declared, &[&bytes]).await;
    assert!(answer.as_deref().is_ok_and(|status| status.starts_with("HTTP/1.1 413 ")), "with a Content-Length: {answer:?}");

    let chunked = format!(
        "POST /api/files HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nX-File-Name: big.bin\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    let size = format!("{:x}\r\n", 64 * 1024);
    let chunk = [size.as_bytes(), &bytes[..64 * 1024], b"\r\n"].concat();
    let mut body: Vec<&[u8]> = vec![&chunk; OVER / (64 * 1024)];
    body.push(b"0\r\n\r\n");
    let answer = send_whole(port, &chunked, &body).await;
    assert!(answer.as_deref().is_ok_and(|status| status.starts_with("HTTP/1.1 413 ")), "with a chunked body: {answer:?}");

    assert_eq!(scene.file_rows(), 0);
}

/// G53: a signed-in client reads the upload limit (`files.maxUploadMb`) at `GET /api/files/limits`, so that it can refuse
/// a large file before it sends it. A caller with no bearer and an API token without `read` are refused; a token with
/// `read` reads it.
#[tokio::test]
async fn a_signed_in_client_reads_the_upload_limit() {
    let scene = Scene::start(settings()).await;
    let (_, token) = scene.member().await;
    let get = |token: Option<&str>| {
        let mut request = Request::builder().method("GET").uri("/api/files/limits");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.body(Body::empty()).unwrap()
    };

    let (status, headers, bytes) = scene.send(get(Some(&token))).await;
    assert_eq!(status, 200, "{:?}", json_of(&bytes));
    assert_eq!(json_of(&bytes), json!({ "maxUploadMb": 1, "maxUploadBytes": LIMIT }));
    assert_eq!(header(&headers, "content-type"), Some("application/json"));
    assert_eq!(header(&headers, "cache-control"), Some("no-store"));
    assert_safe_headers(status, &headers);

    let (status, _, bytes) = scene.send(get(None)).await;
    assert_eq!(status, 401);
    assert_eq!(code(&json_of(&bytes)), "invalid_token");

    let user = scene.auth.make_user("member").await;
    let writer = scene.auth.api_token(&user, &["write"]).await;
    let (status, _, bytes) = scene.send(get(Some(&writer))).await;
    assert_eq!(status, 403);
    assert_eq!(code(&json_of(&bytes)), "insufficient_scope");

    let reader = scene.auth.api_token(&user, &["read"]).await;
    let (status, _, bytes) = scene.send(get(Some(&reader))).await;
    assert_eq!(status, 200, "the twin: a token with read: {:?}", json_of(&bytes));

    let plain = scene.router_with(scene.caller(), PlainHttpPeers::LoopbackAnd(Vec::new()));
    let (status, _, bytes) = send_from(&plain, "192.0.2.1:5000", get(Some(&token))).await;
    assert_eq!((status, code(&json_of(&bytes))), (403, "insecure_transport"), "a bearer over plain HTTP from a refused peer");

    let throttled = scene.router_with(Arc::new(Throttled(scene.caller())), PlainHttpPeers::loopback_only());
    let (status, _, bytes) = send_from(&throttled, "127.0.0.1:5000", get(Some(&token))).await;
    assert_eq!((status, code(&json_of(&bytes))), (429, "rate_limited"), "the throttle refuses");
}
