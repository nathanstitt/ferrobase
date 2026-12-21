//! The download of a file from an S3 store (part 1e-5, Task 9, a security task): the 302 to a presigned URL after the
//! access check, the proxy when the redirect is off, and that no answer to a caller who may not read a file has a
//! `Location`.
//!
//! The router is the file router of `ferrobase::files_http` over a `TestAuth`, with an `S3Blobs` on the S3 server of the
//! process as the store. One test clock is the clock of the auth service, of the store and of the S3 server.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only; each test starts its own scene and server.
#[allow(dead_code)]
#[path = "common/files_scene.rs"]
mod files_scene;

use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Request};
use bytes::Bytes;
use ferrobase::file_settings::FileSettings;
use ferrobase_data::test_id;
use ferrobase_s3::S3Limits;
use ferrobase_s3::test_server::S3Server;
use ferrobase_testlog::Capturing;
use files_scene::{S3_KEY, Scene, code, guard, s3_server, send_to};

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn json_of(bytes: &Bytes) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap_or(serde_json::Value::Null)
}

const CSP: &str = "sandbox; default-src 'none'";

fn request(method: &str, token: Option<&str>, path: &str, extra: &[(&str, &str)]) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    request.body(Body::empty()).unwrap()
}

async fn fetch(scene: &Scene, method: &str, token: Option<&str>, path: &str, extra: &[(&str, &str)]) -> (u16, HeaderMap, Bytes) {
    scene.send(request(method, token, path, extra)).await
}

async fn get(scene: &Scene, token: Option<&str>, id: &str) -> (u16, HeaderMap, Bytes) {
    fetch(scene, "GET", token, &format!("/api/files/{id}"), &[]).await
}

/// The `Location` of an answer.
fn location(headers: &HeaderMap) -> String {
    header(headers, "location").expect("a Location header").to_string()
}

/// A GET of a `Location`, as the browser sends it (no redirect followed): the status, the headers and the body.
async fn follow(location: &str, extra: &[(&str, &str)]) -> (u16, HeaderMap, Bytes) {
    let client = ferrobase_client_tls::builder().unwrap().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let mut request = client.get(location);
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let response = guard("the S3 answer", request.send()).await.unwrap();
    let (status, headers) = (response.status().as_u16(), response.headers().clone());
    let body = guard("the S3 body", response.bytes()).await.unwrap();
    (status, headers, body)
}

/// The value of the query parameter `name` of a URL.
fn query_of(url: &str, name: &str) -> Option<String> {
    reqwest::Url::parse(url).unwrap().query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

async fn upload_id(scene: &Scene, token: &str, name: &str, content_type: &str, bytes: &[u8]) -> String {
    let (status, body) = scene.upload(token, name, content_type, bytes).await;
    assert_eq!(status, 200, "{body}");
    body["id"].as_str().unwrap().to_string()
}

/// The scene with the redirect on or off, and the members A and B.
async fn start(redirect: bool) -> (Scene, S3Server, (String, String), (String, String)) {
    start_with(redirect, S3Limits::default()).await
}

async fn start_with(redirect: bool, limits: S3Limits) -> (Scene, S3Server, (String, String), (String, String)) {
    let server = s3_server().await;
    let scene = Scene::start_s3(FileSettings::default(), &server, redirect, limits).await;
    let a = scene.member().await;
    let b = scene.member().await;
    (scene, server, a, b)
}

#[tokio::test]
async fn a_reader_gets_a_redirect() {
    let (scene, server, (_, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "hello.txt", "text/plain", b"hello").await;

    let (status, headers, body) = get(&scene, Some(&a), &id).await;
    assert_eq!(status, 302);
    assert!(body.is_empty());
    let target = location(&headers);
    assert!(target.starts_with(&server.endpoint()), "the Location is on the S3 endpoint");
    assert_eq!(header(&headers, "cache-control"), Some("no-store"));
    assert_eq!(header(&headers, "referrer-policy"), Some("no-referrer"));
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(query_of(&target, "X-Amz-Expires").as_deref(), Some("300"));

    let (status, headers, body) = follow(&target, &[]).await;
    assert_eq!((status, &body[..]), (200, &b"hello"[..]));
    assert_eq!(header(&headers, "content-type"), Some("text/plain"));
    // The S3 answer has no `nosniff`, so plain text is an attachment there (a browser could sniff it as HTML).
    assert_eq!(header(&headers, "content-disposition"), Some("attachment; filename=\"hello.txt\"; filename*=UTF-8''hello.txt"));
}

#[tokio::test]
async fn the_other_inline_types_stay_inline_on_the_redirect() {
    let (scene, _server, (_, a), _) = start(true).await;
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
    let image = upload_id(&scene, &a, "dot.png", "image/png", png).await;
    let pdf = upload_id(&scene, &a, "doc.pdf", "application/pdf", b"%PDF-1.4\n%%EOF\n").await;
    for (id, kind) in [(image, "image/png"), (pdf, "application/pdf")] {
        let (status, headers, _) = get(&scene, Some(&a), &id).await;
        assert_eq!(status, 302);
        let target = location(&headers);
        assert_eq!(query_of(&target, "response-content-type").as_deref(), Some(kind));
        let disposition = query_of(&target, "response-content-disposition").expect("a forced disposition");
        assert!(disposition.starts_with("inline"), "{kind}: {disposition}");
    }
}

#[tokio::test]
async fn the_presign_life_follows_the_rest_of_a_signed_url() {
    let settings = FileSettings::default();
    let url_ms = settings.url_minutes * 60_000;
    let (scene, _server, (a_id, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "s.txt", "text/plain", b"signed").await;
    scene.attach(&a_id, "secret", &id);
    let path = signed_path(&scene, &a, &id).await;

    // 99.5 s are left. The plan rounds the life up to whole seconds (ruling 12), so the presigned URL can outlive the
    // signed URL by less than one second, and never by more.
    let left_ms = 99_500;
    scene.auth.clock().advance(Duration::from_millis(url_ms - left_ms));
    let (status, headers, _) = fetch(&scene, "GET", None, &path, &[]).await;
    assert_eq!(status, 302);
    let life: u64 = query_of(&location(&headers), "X-Amz-Expires").unwrap().parse().unwrap();
    assert_eq!(life, 100);
    assert!(life * 1000 >= left_ms && life * 1000 < left_ms + 1000, "the life {life} s is the rest, rounded up");
}

#[tokio::test]
async fn no_access_no_redirect() {
    let (scene, server, (a_id, a), (_, b)) = start(true).await;
    let id = upload_id(&scene, &a, "mine.txt", "text/plain", b"mine").await;
    let hidden = upload_id(&scene, &a, "hidden.txt", "text/plain", b"hidden").await;
    scene.attach(&a_id, "secret", &hidden);
    let seen = server.seen();
    assert!(!seen.is_empty(), "the uploads reached the server");

    let missing = test_id("none");
    let denied = [
        get(&scene, Some(&b), &id).await,
        get(&scene, None, &id).await,
        get(&scene, Some(&b), &missing).await,
        // The hidden field: the read rule of `secret` is `owner == user`.
        get(&scene, Some(&b), &hidden).await,
        get(&scene, None, &hidden).await,
    ];
    for (status, headers, body) in &denied {
        assert_eq!(*status, 404);
        assert!(headers.get("location").is_none());
        assert_eq!(code(&json_of(body)), "not_found");
    }
    // A hidden file and a missing file give one answer.
    assert_eq!((denied[3].0, &denied[3].1, &denied[3].2), (denied[2].0, &denied[2].1, &denied[2].2));
    assert_eq!(server.seen(), seen, "a denied request reaches no S3 request");

    // The twins: the owner gets a redirect for the same files.
    for file in [&id, &hidden] {
        let (status, headers, _) = get(&scene, Some(&a), file).await;
        assert_eq!(status, 302);
        assert!(headers.get("location").is_some());
    }
}

/// The path of the signed URL of `id`, from `POST /api/files/sign`.
async fn signed_path(scene: &Scene, token: &str, id: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/api/files/sign")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({ "ids": [id] }).to_string()))
        .unwrap();
    let (status, _, body) = scene.send(request).await;
    assert_eq!(status, 200);
    let url = json_of(&body)["urls"][id].as_str().expect("a signed URL").to_string();
    let at = url.find("/api/files/").unwrap();
    url[at..].to_string()
}

#[tokio::test]
async fn a_signed_url_and_its_life() {
    let settings = FileSettings::default();
    let url_seconds = settings.url_minutes * 60;
    let (scene, _server, (a_id, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "s.txt", "text/plain", b"signed").await;
    scene.attach(&a_id, "secret", &id);
    let path = signed_path(&scene, &a, &id).await;

    // The URL has 100 s left: the presigned URL lives 100 s, not 300 s.
    scene.auth.clock().advance(Duration::from_secs(url_seconds - 100));
    let (status, headers, _) = fetch(&scene, "GET", None, &path, &[]).await;
    assert_eq!(status, 302);
    assert_eq!(query_of(&location(&headers), "X-Amz-Expires").as_deref(), Some("100"));

    // A changed `sig` is refused, with no `Location`.
    // A middle character: the last one can hold unused bits, and a change there fails the decoding, not the MAC.
    let sig_at = path.rfind("sig=").expect("a sig") + "sig=".len();
    let sig = &path[sig_at..];
    let middle = sig_at + sig.len() / 2;
    let swapped = if path.as_bytes()[middle] == b'A' { "B" } else { "A" };
    let forged = format!("{}{swapped}{}", &path[..middle], &path[middle + 1..]);
    assert_ne!(forged, path);
    let (status, headers, body) = fetch(&scene, "GET", None, &forged, &[]).await;
    assert_eq!(status, 403);
    assert_eq!(code(&json_of(&body)), "invalid_signature");
    assert!(headers.get("location").is_none());

    scene.auth.clock().advance(Duration::from_secs(101));
    let (status, headers, body) = fetch(&scene, "GET", None, &path, &[]).await;
    assert_eq!(status, 403);
    assert_eq!(code(&json_of(&body)), "url_expired");
    assert!(headers.get("location").is_none());
}

#[tokio::test]
async fn a_matching_etag_is_a_304_not_a_redirect() {
    let (scene, _server, (_, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "e.txt", "text/plain", b"etag").await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let path = format!("/api/files/{id}");

    let (status, headers, body) = fetch(&scene, "GET", Some(&a), &path, &[("if-none-match", &format!("\"{hash}\""))]).await;
    assert_eq!(status, 304);
    assert!(headers.get("location").is_none());
    assert!(body.is_empty());
    // The twin: another tag is a redirect.
    let (status, headers, _) = fetch(&scene, "GET", Some(&a), &path, &[("if-none-match", "\"other\"")]).await;
    assert_eq!(status, 302);
    assert!(headers.get("location").is_some());
}

/// A HEAD is answered from the row with the headers of the download: no 302 (a presigned URL is signed for a GET, so a
/// client that follows it with HEAD gets 403) and no S3 request, with the redirect on and off.
#[tokio::test]
async fn a_head_is_answered_from_the_row() {
    for redirect in [true, false] {
        let (scene, server, (_, a), _) = start(redirect).await;
        let id = upload_id(&scene, &a, "digits.txt", "text/plain", b"0123456789").await;
        let hash = scene.files.get(&id).unwrap().unwrap().hash;
        let path = format!("/api/files/{id}");
        let seen = server.seen();

        let (status, headers, body) = fetch(&scene, "HEAD", Some(&a), &path, &[]).await;
        assert_eq!((status, body.is_empty()), (200, true), "redirect {redirect}");
        assert!(headers.get("location").is_none(), "redirect {redirect}: no Location");
        assert_eq!(header(&headers, "content-length"), Some("10"));
        assert_eq!(header(&headers, "content-type"), Some("text/plain"));
        assert_eq!(header(&headers, "etag"), Some(format!("\"{hash}\"").as_str()));
        assert_eq!(header(&headers, "cache-control"), Some("private, no-cache"));
        assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
        assert_eq!(header(&headers, "content-security-policy"), Some(CSP));
        assert_eq!(header(&headers, "content-disposition"), Some("inline; filename=\"digits.txt\"; filename*=UTF-8''digits.txt"));

        let (status, headers, _) = fetch(&scene, "HEAD", Some(&a), &path, &[("range", "bytes=2-4")]).await;
        assert_eq!(status, 206);
        assert_eq!(header(&headers, "content-range"), Some("bytes 2-4/10"));
        assert_eq!(header(&headers, "content-length"), Some("3"));
        assert_eq!(server.seen(), seen, "redirect {redirect}: a HEAD sends no S3 request");

        // The access check is the one of the GET.
        let (status, headers, _) = fetch(&scene, "HEAD", None, &path, &[]).await;
        assert_eq!(status, 404);
        assert!(headers.get("location").is_none());
    }
}

#[tokio::test]
async fn head_and_range() {
    let (scene, _server, (_, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "digits.txt", "text/plain", b"0123456789").await;
    let path = format!("/api/files/{id}");

    let (status, headers, body) = fetch(&scene, "HEAD", Some(&a), &path, &[]).await;
    assert_eq!(status, 200);
    assert!(body.is_empty());
    assert!(headers.get("location").is_none());

    let (status, headers, body) = fetch(&scene, "GET", Some(&a), &path, &[("range", "bytes=0-1")]).await;
    assert_eq!(status, 302);
    assert!(body.is_empty());
    let (status, headers, body) = follow(&location(&headers), &[("range", "bytes=0-1")]).await;
    assert_eq!((status, &body[..]), (206, &b"01"[..]));
    assert_eq!(header(&headers, "content-range"), Some("bytes 0-1/10"));
}

#[tokio::test]
async fn a_public_file_with_no_bearer() {
    let (scene, _server, (a_id, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "p.txt", "text/plain", b"public").await;
    // Not held by a public field yet: the one answer of a hidden file.
    let (status, headers, _) = get(&scene, None, &id).await;
    assert_eq!(status, 404);
    assert!(headers.get("location").is_none());

    scene.attach(&a_id, "photo", &id);
    let (status, headers, _) = get(&scene, None, &id).await;
    assert_eq!(status, 302);
    let (status, _, body) = follow(&location(&headers), &[]).await;
    assert_eq!((status, &body[..]), (200, &b"public"[..]));

    // The twin: a file of a field that is not public gives no redirect with no bearer.
    let doc = upload_id(&scene, &a, "d.txt", "text/plain", b"doc").await;
    scene.attach(&a_id, "doc", &doc);
    let (status, headers, _) = get(&scene, None, &doc).await;
    assert_eq!(status, 404);
    assert!(headers.get("location").is_none());
}

#[tokio::test]
async fn the_redirect_ends() {
    let (scene, _server, (_, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "end.txt", "text/plain", b"ends").await;
    let (status, headers, _) = get(&scene, Some(&a), &id).await;
    assert_eq!(status, 302);
    let target = location(&headers);

    let (status, _, body) = follow(&target, &[]).await;
    assert_eq!((status, &body[..]), (200, &b"ends"[..]));
    scene.auth.clock().advance(Duration::from_secs(301));
    let (status, _, _) = follow(&target, &[]).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn the_proxy_keeps_the_headers() {
    let (scene, _server, (_, a), _) = start(false).await;
    let id = upload_id(&scene, &a, "digits.txt", "text/plain", b"0123456789").await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let path = format!("/api/files/{id}");

    let (status, headers, body) = fetch(&scene, "GET", Some(&a), &path, &[]).await;
    assert_eq!((status, &body[..]), (200, &b"0123456789"[..]));
    assert!(headers.get("location").is_none());
    assert_eq!(header(&headers, "content-security-policy"), Some(CSP));
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(&headers, "etag"), Some(format!("\"{hash}\"").as_str()));
    assert_eq!(header(&headers, "accept-ranges"), Some("bytes"));

    let (status, headers, body) = fetch(&scene, "GET", Some(&a), &path, &[("range", "bytes=2-4")]).await;
    assert_eq!((status, &body[..]), (206, &b"234"[..]));
    assert_eq!(header(&headers, "content-range"), Some("bytes 2-4/10"));

    let page = upload_id(&scene, &a, "page.html", "text/html", b"<p>hi</p>").await;
    let (status, headers, _) = get(&scene, Some(&a), &page).await;
    assert_eq!(status, 200);
    assert!(header(&headers, "content-disposition").unwrap().starts_with("attachment"));

    // With the redirect on, the presigned URL of an HTML file forces the attachment.
    let (redirecting, _server, (_, c), _) = start(true).await;
    let page = upload_id(&redirecting, &c, "page.html", "text/html", b"<p>hi</p>").await;
    let (status, headers, _) = get(&redirecting, Some(&c), &page).await;
    assert_eq!(status, 302);
    let disposition = query_of(&location(&headers), "response-content-disposition").expect("a forced disposition");
    assert!(disposition.starts_with("attachment"), "{disposition}");
    let (status, answer, _) = follow(&location(&headers), &[]).await;
    assert_eq!(status, 200);
    assert!(header(&answer, "content-disposition").unwrap().starts_with("attachment"));
}

#[tokio::test]
async fn a_full_set_of_streams_is_503() {
    let (scene, server, (_, a), _) = start_with(false, S3Limits { downloads: 1, ..S3Limits::default() }).await;
    let id = upload_id(&scene, &a, "held.txt", "text/plain", b"held bytes").await;
    let path = format!("/api/files/{id}");

    let held = server.hold("GET");
    let router = scene.router.clone();
    let first = ferrobase_log::spawn({
        let request = request("GET", Some(&a), &path, &[]);
        async move { send_to(&router, request).await }
    });
    guard("the first GET at the server", held.reached()).await;

    let (status, headers, body) = fetch(&scene, "GET", Some(&a), &path, &[]).await;
    assert_eq!(status, 503);
    assert_eq!(code(&json_of(&body)), "server_busy");
    assert_eq!(header(&headers, "retry-after"), Some("1"));

    held.release();
    let (status, _, body) = guard("the first GET", first).await.unwrap();
    assert_eq!((status, &body[..]), (200, &b"held bytes"[..]));
}

#[tokio::test]
async fn a_presign_fault_is_a_500_with_no_url() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let (scene, _server, (_, a), _) = start(true).await;
    let id = upload_id(&scene, &a, "f.txt", "text/plain", b"fault").await;
    let (status, _, _) = get(&scene, Some(&a), &id).await;
    assert_eq!(status, 302, "the twin: with a secret the answer is a redirect");

    scene.set_s3_secret(None);
    let (status, headers, body) = get(&scene, Some(&a), &id).await;
    assert_eq!(status, 500);
    assert!(headers.get("location").is_none());
    let answer = json_of(&body);
    assert_eq!(code(&answer), "server_error");
    let request = answer.pointer("/error/requestId").and_then(serde_json::Value::as_str).expect("a request id").to_string();
    let text = String::from_utf8_lossy(&body);
    assert!(!text.contains("X-Amz-") && !text.contains(S3_KEY), "{text}");

    let failures: Vec<_> = log.all().into_iter().filter(|event| event.field("request") == Some(request.as_str())).collect();
    assert_eq!(failures.len(), 1, "one log line has the request id");
    for event in log.all() {
        let line = format!("{} {} {:?} {:?}", event.target, event.message, event.fields, event.spans);
        assert!(!line.contains("X-Amz-") && !line.contains(S3_KEY), "{line}");
    }
}
