//! The upload `POST /api/files` (part 1e-2, Task 8, a security task): who may upload, the size limit on the bytes read,
//! the slots of uploads at one time, the name header, a body that is cut or idle, and the headers of each answer.
//!
//! The router is the file router of `ferrobase::files_http` over the auth service of a `TestAuth`; a request goes to it
//! with `oneshot`. A held upload has a channel body that the test fills; time moves only on the test clock.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only.
#[path = "common/files_scene.rs"]
mod files_scene;

use axum::body::Body;
use axum::http::Request;
use bytes::Bytes;
use ferrobase::file_settings::FileSettings;
use files_scene::{Scene, code};
use serde_json::{Value, json};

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
    let row = tokio::task::spawn_blocking(move || files.get(&id)).await.unwrap().unwrap().expect("the row of the upload");
    assert_eq!(row.owner.as_ref().map(ToString::to_string), Some(user));
    assert_eq!(row.attached_at, None);
    assert_eq!(scene.file_rows(), 1);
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
