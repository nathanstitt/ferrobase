//! The download `GET` and `HEAD /api/files/{id}` (part 1e-2, Task 9, a security task): who may read a file, the one
//! answer for a hidden and a missing file, signed URLs, public fields, ranges, and the headers that stop a browser from
//! running the content.
//!
//! The router is the file router of `ferrobase::files_http` over the auth service of a `TestAuth`; a request goes to it
//! with `oneshot`. Time moves only on the test clock.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only.
// The scene is shared with the upload tests; this file uses a part of it.
#[allow(dead_code)]
#[path = "common/files_scene.rs"]
mod files_scene;

use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Request};
use bytes::Bytes;
use ferrobase::file_settings::FileSettings;
use ferrobase_data::test_id;
use files_scene::{Scene, code};

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn json_of(bytes: &Bytes) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap_or(serde_json::Value::Null)
}

const CSP: &str = "sandbox; default-src 'none'";

/// A request with the method, the bearer (if any) and the extra headers.
async fn fetch(scene: &Scene, method: &str, token: Option<&str>, path: &str, extra: &[(&str, &str)]) -> (u16, HeaderMap, Bytes) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    scene.send(request.body(Body::empty()).unwrap()).await
}

async fn get(scene: &Scene, token: Option<&str>, id: &str) -> (u16, HeaderMap, Bytes) {
    fetch(scene, "GET", token, &format!("/api/files/{id}"), &[]).await
}

async fn upload_id(scene: &Scene, token: &str, name: &str, content_type: &str, bytes: &[u8]) -> String {
    let (status, body) = scene.upload(token, name, content_type, bytes).await;
    assert_eq!(status, 200, "{body}");
    body["id"].as_str().unwrap().to_string()
}

/// The two members A and B of each test.
async fn start() -> (Scene, (String, String), (String, String)) {
    let scene = Scene::start(FileSettings::default()).await;
    let a = scene.member().await;
    let b = scene.member().await;
    (scene, a, b)
}

#[tokio::test]
async fn the_owner_reads_an_unattached_file() {
    let (scene, (_, a), (_, b)) = start().await;
    let id = upload_id(&scene, &a, "hello.txt", "text/plain", b"hello").await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;

    let (status, headers, body) = get(&scene, Some(&a), &id).await;
    assert_eq!(status, 200);
    assert_eq!(&body[..], b"hello");
    assert_eq!(header(&headers, "content-type"), Some("text/plain"));
    assert_eq!(header(&headers, "content-length"), Some("5"));
    assert_eq!(header(&headers, "etag"), Some(format!("\"{hash}\"").as_str()));
    assert_eq!(header(&headers, "accept-ranges"), Some("bytes"));
    assert_eq!(header(&headers, "cache-control"), Some("private, no-cache"));
    assert!(header(&headers, "content-disposition").unwrap().starts_with("inline"));
    assert_eq!(header(&headers, "content-security-policy"), Some(CSP));
    assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));

    // A hidden file and a missing file give one answer.
    let (hidden_status, _, hidden) = get(&scene, Some(&b), &id).await;
    let (missing_status, _, missing) = get(&scene, Some(&b), &test_id("none")).await;
    assert_eq!(hidden_status, 404);
    assert_eq!(code(&json_of(&hidden)), "not_found");
    assert_eq!((hidden_status, &hidden), (missing_status, &missing));
    // The twin: a bad id and no bearer for an unattached file give the same answer too.
    let (no_bearer_status, _, no_bearer) = get(&scene, None, &id).await;
    assert_eq!((no_bearer_status, &no_bearer), (missing_status, &missing));
    let (bad_status, _, bad) = fetch(&scene, "GET", Some(&a), "/api/files/not-an-id", &[]).await;
    assert_eq!((bad_status, &bad), (missing_status, &missing));
}

#[tokio::test]
async fn the_read_rules_of_the_record() {
    let (scene, (a_id, a), (_, b)) = start().await;

    let shared = upload_id(&scene, &a, "shared.txt", "text/plain", b"shared").await;
    scene.attach(&a_id, "doc", &shared);
    let (status, _, body) = get(&scene, Some(&b), &shared).await;
    assert_eq!((status, &body[..]), (200, &b"shared"[..]));

    let secret = upload_id(&scene, &a, "secret.txt", "text/plain", b"secret").await;
    scene.attach(&a_id, "secret", &secret);
    let (status, _, body) = get(&scene, Some(&a), &secret).await;
    assert_eq!((status, &body[..]), (200, &b"secret"[..]));
    let (status, _, body) = get(&scene, Some(&b), &secret).await;
    assert_eq!(status, 404);
    assert_eq!(code(&json_of(&body)), "not_found");

    let private = upload_id(&scene, &a, "private.txt", "text/plain", b"private").await;
    scene.attach_private(&a_id, &private);
    let (status, _, body) = get(&scene, Some(&a), &private).await;
    assert_eq!((status, &body[..]), (200, &b"private"[..]));
    let (status, _, body) = get(&scene, Some(&b), &private).await;
    assert_eq!(status, 404);
    assert_eq!(code(&json_of(&body)), "not_found");
}

#[tokio::test]
async fn a_replaced_file_is_not_held_by_its_old_record() {
    let (scene, (a_id, a), (_, b)) = start().await;
    let first = upload_id(&scene, &a, "first.txt", "text/plain", b"first").await;
    let note = scene.attach(&a_id, "doc", &first);
    let second = upload_id(&scene, &a, "second.txt", "text/plain", b"second").await;
    scene.replace(&a_id, &note, "doc", &second);
    // The replaced file leaves its place at the commit: no reader gets it through the mark of the replace.
    let (status, _, _) = get(&scene, Some(&b), &first).await;
    assert_eq!(status, 404);
    let (status, _, body) = get(&scene, Some(&b), &second).await;
    assert_eq!((status, &body[..]), (200, &b"second"[..]));
}

#[tokio::test]
async fn html_and_svg_are_attachments() {
    let (scene, (_, a), _) = start().await;
    let html = upload_id(&scene, &a, "page.html", "text/html", b"<!DOCTYPE html><html><script>x</script></html>").await;
    let svg_bytes = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let svg = upload_id(&scene, &a, "image.svg", "image/svg+xml", svg_bytes).await;
    for id in [html, svg] {
        let (status, headers, _) = get(&scene, Some(&a), &id).await;
        assert_eq!(status, 200);
        assert!(header(&headers, "content-disposition").unwrap().starts_with("attachment"), "{headers:?}");
        assert_eq!(header(&headers, "content-security-policy"), Some(CSP));
        assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
    }
}

/// The path and query of a signed URL.
fn path_of(url: &str) -> String {
    let at = url.find("/api/files/").unwrap();
    url[at..].to_string()
}

#[tokio::test]
async fn a_signed_url() {
    let (scene, (a_id, a), _) = start().await;
    let id = upload_id(&scene, &a, "s.txt", "text/plain", b"signed").await;
    scene.attach(&a_id, "secret", &id);
    let now = scene.files.now_ms();
    let url = scene.files.url(&id, Some(now + 60_000)).unwrap();
    let path = path_of(&url);

    let (status, headers, body) = fetch(&scene, "GET", None, &path, &[]).await;
    assert_eq!((status, &body[..]), (200, &b"signed"[..]));
    assert_eq!(header(&headers, "cache-control"), Some("private, max-age=60"));

    let end = (now + 60_000).to_string();
    let forged = path.replace(&format!("exp={end}"), &format!("exp={}", now + 61_000));
    assert_ne!(forged, path);
    let (status, _, body) = fetch(&scene, "GET", None, &forged, &[]).await;
    assert_eq!(status, 403);
    assert_eq!(code(&json_of(&body)), "invalid_signature");

    // The signature comes first: a forged URL of a file that does not exist is 403 and not 404.
    let missing = format!("/api/files/{}?exp={end}&sig=AAAA", test_id("none"));
    let (status, _, body) = fetch(&scene, "GET", None, &missing, &[]).await;
    assert_eq!((status, code(&json_of(&body))), (403, "invalid_signature"));

    scene.auth.clock().advance(Duration::from_secs(60));
    let (status, _, body) = fetch(&scene, "GET", None, &path, &[]).await;
    assert_eq!(status, 403);
    assert_eq!(code(&json_of(&body)), "url_expired");
}

#[tokio::test]
async fn a_signed_url_with_the_largest_end_does_not_overflow() {
    let (scene, (a_id, a), _) = start().await;
    let id = upload_id(&scene, &a, "s.txt", "text/plain", b"signed").await;
    scene.attach(&a_id, "secret", &id);
    let url = scene.files.url(&id, Some(i64::MAX)).unwrap();
    let (status, headers, _) = fetch(&scene, "GET", None, &path_of(&url), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(header(&headers, "cache-control"), Some("private, max-age=31536000"));
}

#[tokio::test]
async fn a_public_file() {
    let (scene, (a_id, a), _) = start().await;
    let id = upload_id(&scene, &a, "p.txt", "text/plain", b"public").await;
    let (status, _, body) = get(&scene, None, &id).await;
    assert_eq!(status, 404);
    assert_eq!(code(&json_of(&body)), "not_found");

    scene.attach(&a_id, "photo", &id);
    let (status, headers, body) = get(&scene, None, &id).await;
    assert_eq!((status, &body[..]), (200, &b"public"[..]));
    assert_eq!(header(&headers, "cache-control"), Some("public, max-age=31536000, immutable"));

    // The twin: a file of a field that is not public gives no answer with no bearer.
    let other = upload_id(&scene, &a, "d.txt", "text/plain", b"doc").await;
    scene.attach(&a_id, "doc", &other);
    let (status, _, _) = get(&scene, None, &other).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn ranges_and_conditions() {
    let (scene, (_, a), _) = start().await;
    let id = upload_id(&scene, &a, "digits.txt", "text/plain", b"0123456789").await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let path = format!("/api/files/{id}");
    let ranged = |range: &'static str| {
        let scene = &scene;
        let a = &a;
        let path = &path;
        async move { fetch(scene, "GET", Some(a), path, &[("range", range)]).await }
    };

    let (status, headers, body) = ranged("bytes=2-4").await;
    assert_eq!((status, &body[..]), (206, &b"234"[..]));
    assert_eq!(header(&headers, "content-range"), Some("bytes 2-4/10"));
    assert_eq!(header(&headers, "content-length"), Some("3"));

    let (status, headers, body) = ranged("bytes=7-").await;
    assert_eq!((status, &body[..]), (206, &b"789"[..]));
    assert_eq!(header(&headers, "content-range"), Some("bytes 7-9/10"));

    let (status, headers, body) = ranged("bytes=-2").await;
    assert_eq!((status, &body[..]), (206, &b"89"[..]));
    assert_eq!(header(&headers, "content-range"), Some("bytes 8-9/10"));

    let (status, _, body) = ranged("bytes=0-1,4-5").await;
    assert_eq!((status, &body[..]), (200, &b"0123456789"[..]));

    let (status, headers, _) = ranged("bytes=10-").await;
    assert_eq!(status, 416);
    assert_eq!(header(&headers, "content-range"), Some("bytes */10"));

    // A range text that does not parse is ignored.
    let (status, _, body) = ranged("bytes=abc").await;
    assert_eq!((status, &body[..]), (200, &b"0123456789"[..]));

    let etag = format!("\"{hash}\"");
    let (status, headers, body) = fetch(&scene, "GET", Some(&a), &path, &[("if-none-match", &etag)]).await;
    assert_eq!((status, body.len()), (304, 0));
    assert_eq!(header(&headers, "etag"), Some(etag.as_str()));
    // The twin: another tag gives the file.
    let (status, _, body) = fetch(&scene, "GET", Some(&a), &path, &[("if-none-match", "\"other\"")]).await;
    assert_eq!((status, body.len()), (200, 10));

    let (status, headers, body) = fetch(&scene, "HEAD", Some(&a), &path, &[]).await;
    assert_eq!((status, body.len()), (200, 0));
    assert_eq!(header(&headers, "content-length"), Some("10"));
    assert_eq!(header(&headers, "etag"), Some(etag.as_str()));
}

#[tokio::test]
async fn a_deleted_record_hides_the_file() {
    let (scene, (a_id, a), _) = start().await;
    let id = upload_id(&scene, &a, "d.txt", "text/plain", b"doc").await;
    let note = scene.attach(&a_id, "doc", &id);
    assert_eq!(get(&scene, Some(&a), &id).await.0, 200);
    scene.delete_note(&a_id, &note);
    let (status, _, body) = get(&scene, Some(&a), &id).await;
    assert_eq!(status, 404);
    assert_eq!(code(&json_of(&body)), "not_found");
}

#[tokio::test]
async fn a_token_without_the_scope_read_gets_no_file() {
    let (scene, (a_id, a), _) = start().await;
    let id = upload_id(&scene, &a, "t.txt", "text/plain", b"token").await;
    scene.attach(&a_id, "doc", &id);
    let user = scene.auth.make_user("member").await;
    let write_only = scene.auth.api_token(&user, &["write"]).await;
    let (status, _, body) = get(&scene, Some(&write_only), &id).await;
    assert_eq!((status, code(&json_of(&body))), (403, "insufficient_scope"));
    // The twin: a token with the scope reads.
    let read = scene.auth.api_token(&user, &["read"]).await;
    assert_eq!(get(&scene, Some(&read), &id).await.0, 200);
}

#[tokio::test]
async fn a_lone_exp_or_sig_is_not_a_signature() {
    let (scene, (a_id, a), _) = start().await;
    let id = upload_id(&scene, &a, "l.txt", "text/plain", b"lone").await;
    scene.attach(&a_id, "secret", &id);
    let url = scene.files.url(&id, Some(scene.files.now_ms() + 60_000)).unwrap();
    let query = path_of(&url);
    let (exp, sig) = query.split_once('?').unwrap().1.split_once('&').unwrap();
    for lone in [exp, sig] {
        let path = format!("/api/files/{id}?{lone}");
        let (status, _, body) = fetch(&scene, "GET", None, &path, &[]).await;
        assert_eq!((status, code(&json_of(&body))), (404, "not_found"));
        // With a bearer that may read, the lone part is ignored.
        assert_eq!(fetch(&scene, "GET", Some(&a), &path, &[]).await.0, 200);
    }
}

#[tokio::test]
async fn a_bad_signature_is_refused_also_with_a_bearer() {
    let (scene, (a_id, a), _) = start().await;
    let id = upload_id(&scene, &a, "b.txt", "text/plain", b"bad").await;
    scene.attach(&a_id, "secret", &id);
    let now = scene.files.now_ms();
    let path = path_of(&scene.files.url(&id, Some(now + 60_000)).unwrap());
    let forged = path.replace(&format!("exp={}", now + 60_000), &format!("exp={}", now + 61_000));
    let (status, _, body) = fetch(&scene, "GET", Some(&a), &forged, &[]).await;
    assert_eq!((status, code(&json_of(&body))), (403, "invalid_signature"));
    // The twin: the same bearer with the good URL reads.
    assert_eq!(fetch(&scene, "GET", Some(&a), &path, &[]).await.0, 200);
}

#[tokio::test]
async fn a_name_with_a_quote_and_non_ascii_text() {
    let (scene, (_, a), _) = start().await;
    let id = upload_id(&scene, &a, "a%22b%20%C3%A9.txt", "text/plain", b"name").await;
    let (status, headers, _) = get(&scene, Some(&a), &id).await;
    assert_eq!(status, 200);
    assert_eq!(header(&headers, "content-disposition"), Some("inline; filename=\"a_b __.txt\"; filename*=UTF-8''a%22b%20%C3%A9.txt"));
}

/// The start sweep keeps a reference whose collection the schema no longer has (a rename that no migration step
/// carried): a download by bearer gives the answer of a hidden file, not a fault.
#[tokio::test]
async fn a_kept_reference_of_an_unknown_collection_hides_the_file() {
    let (scene, (a_id, a), (_, b)) = start().await;
    let id = upload_id(&scene, &a, "kept.txt", "text/plain", b"kept").await;
    scene.attach(&a_id, "doc", &id);
    let file = id.clone();
    scene
        .files
        .database()
        .with_writer(move |conn| conn.execute("UPDATE _file_refs SET collection = 'notes/gone' WHERE file = ?1", [file]))
        .unwrap()
        .unwrap();
    let (missing_status, _, missing) = get(&scene, Some(&b), &test_id("none")).await;
    for token in [&a, &b] {
        let (status, _, body) = get(&scene, Some(token), &id).await;
        assert_eq!((status, &body), (missing_status, &missing), "{}", String::from_utf8_lossy(&body));
    }
}

#[tokio::test]
async fn a_record_that_stops_the_read_hides_the_file() {
    let (scene, (a_id, a), (b_id, b)) = start().await;
    let id = upload_id(&scene, &a, "r.txt", "text/plain", b"rule").await;
    let note = scene.attach_private(&a_id, &id);
    assert_eq!(get(&scene, Some(&a), &id).await.0, 200);
    assert_eq!(get(&scene, Some(&b), &id).await.0, 404);
    scene.give_private(&a_id, &note, &b_id);
    let (status, _, body) = get(&scene, Some(&a), &id).await;
    assert_eq!((status, code(&json_of(&body))), (404, "not_found"));
    assert_eq!(get(&scene, Some(&b), &id).await.0, 200);
}

/// A HEAD is answered from the row (no open of the blob, on each store): a blob that is gone under its row is a fault
/// that only a GET sees.
#[tokio::test]
async fn a_head_does_not_open_the_blob() {
    let (scene, (_, a), _) = start().await;
    let id = upload_id(&scene, &a, "m.txt", "text/plain", b"gone").await;
    let hash = scene.files.get(&id).unwrap().unwrap().hash;
    let path = format!("/api/files/{id}");
    assert_eq!(fetch(&scene, "HEAD", Some(&a), &path, &[]).await.0, 200);
    let blobs = ferrobase_data::files::LocalBlobs::at(&scene.auth.data_dir().join("files")).unwrap();
    std::fs::remove_file(blobs.path_of(&hash).unwrap()).unwrap();
    let (head, headers, _) = fetch(&scene, "HEAD", Some(&a), &path, &[]).await;
    assert_eq!((head, header(&headers, "content-length")), (200, Some("4")));
    let (get_status, _, body) = get(&scene, Some(&a), &id).await;
    assert_eq!(get_status, 500);
    assert_eq!(code(&json_of(&body)), "server_error");
}
