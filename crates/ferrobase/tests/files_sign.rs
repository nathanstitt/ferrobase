//! `POST /api/files/sign` (part 1e-2, Task 10, a security task): a caller gets a signed URL only for a file that the
//! caller may read, a hidden id and a missing id get the same answer (the id is left out), and the end is bounded.
//!
//! Time moves only on the test clock, which these tests do not move: `expiresAt` is the clock plus the setting.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input. `HANG_GUARD` is a failure
//! path only.
// The scene is shared with the other file tests; this file uses a part of it.
#[allow(dead_code)]
#[path = "common/files_scene.rs"]
mod files_scene;

use axum::body::Body;
use axum::http::Request;
use ferrobase::file_settings::FileSettings;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_data::test_id;
use files_scene::{Scene, code, send_from};
use serde_json::{Value, json};

const MINUTE_MS: i64 = 60_000;

/// `POST /api/files/sign` with a raw body: the status and the JSON answer.
async fn sign_raw(scene: &Scene, token: Option<&str>, body: String) -> (u16, Value) {
    let mut request = Request::builder().method("POST").uri("/api/files/sign").header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let (status, _, bytes) = scene.send(request.body(Body::from(body)).unwrap()).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn sign(scene: &Scene, token: &str, ids: &[&str]) -> (u16, Value) {
    sign_raw(scene, Some(token), json!({ "ids": ids }).to_string()).await
}

async fn upload_id(scene: &Scene, token: &str, name: &str, bytes: &[u8]) -> String {
    let (status, body) = scene.upload(token, name, "text/plain", bytes).await;
    assert_eq!(status, 200, "{body}");
    body["id"].as_str().unwrap().to_string()
}

/// The path and query of a URL that the server gave.
fn path_of(url: &str) -> &str {
    &url[url.find("/api/files/").unwrap()..]
}

async fn get_url(scene: &Scene, url: &str) -> u16 {
    let request = Request::builder().method("GET").uri(path_of(url)).body(Body::empty()).unwrap();
    scene.send(request).await.0
}

/// The keys of the `urls` of an answer, sorted.
fn keys(answer: &Value) -> Vec<String> {
    let mut keys: Vec<String> = answer["urls"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

fn sorted(mut ids: Vec<&str>) -> Vec<String> {
    ids.sort_unstable();
    ids.into_iter().map(str::to_string).collect()
}

#[tokio::test]
async fn sign_gives_the_readable_ids_only() {
    let scene = Scene::start(FileSettings::default()).await;
    let (a_id, a) = scene.member().await;
    let (_, b) = scene.member().await;
    let one = upload_id(&scene, &a, "one.txt", b"one").await;
    let two = upload_id(&scene, &a, "two.txt", b"two").await;
    let three = upload_id(&scene, &a, "three.txt", b"three").await;
    let loose = upload_id(&scene, &a, "loose.txt", b"loose").await;
    scene.attach(&a_id, "doc", &one);
    scene.attach(&a_id, "secret", &two);
    scene.attach(&a_id, "photo", &three);
    let none = test_id("none");

    let (status, answer) = sign(&scene, &b, &[&one, &two, &three, &none, "x", &loose]).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(keys(&answer), sorted(vec![&one, &three]));
    let signed = answer["urls"][&one].as_str().unwrap();
    assert!(signed.contains("exp=") && signed.contains("sig="), "{signed}");
    let public = answer["urls"][&three].as_str().unwrap();
    assert!(!public.contains('?'), "{public}");
    let now = scene.files.now_ms();
    assert_eq!(answer["expiresAt"], json!(now + 60 * MINUTE_MS));
    // A request with no bearer to the URL of the first file reads it (Task 9).
    assert_eq!(get_url(&scene, signed).await, 200);
    assert_eq!(get_url(&scene, public).await, 200);

    // The twin: the owner gets the file that B did not get, and the unattached file of the owner.
    let (status, answer) = sign(&scene, &a, &[&one, &two, &three, &none, "x", &loose]).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(keys(&answer), sorted(vec![&one, &two, &three, &loose]));
}

#[tokio::test]
async fn a_private_record_hides_its_file_from_the_signer() {
    let scene = Scene::start(FileSettings::default()).await;
    let (a_id, a) = scene.member().await;
    let (_, b) = scene.member().await;
    let file = upload_id(&scene, &a, "private.txt", b"private").await;
    let open = upload_id(&scene, &a, "open.txt", b"open").await;
    scene.attach_private(&a_id, &file);
    scene.attach(&a_id, "doc", &open);
    // One request that reads two collections: each file follows the read rule of its own collection.
    let (status, answer) = sign(&scene, &b, &[&file, &open]).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(keys(&answer), sorted(vec![&open]));
    let (status, answer) = sign(&scene, &a, &[&file, &open]).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(keys(&answer), sorted(vec![&file, &open]));
}

#[tokio::test]
async fn limits_of_the_request() {
    let scene = Scene::start(FileSettings::default()).await;
    let (_, token) = scene.member().await;
    let id = test_id("limit");

    let many: Vec<String> = (0..101).map(|number| test_id(&format!("many{number}"))).collect();
    let (status, body) = sign_raw(&scene, Some(&token), json!({ "ids": many }).to_string()).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));
    // The twin: 100 ids are in the limit.
    let (status, body) = sign_raw(&scene, Some(&token), json!({ "ids": &many[..100] }).to_string()).await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = sign_raw(&scene, Some(&token), json!({ "ids": [] }).to_string()).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));
    let (status, body) = sign_raw(&scene, Some(&token), json!({ "ids": [], "x": 1 }).to_string()).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));
    let (status, body) = sign_raw(&scene, Some(&token), json!({ "ids": [&id], "x": 1 }).to_string()).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));

    // A body of 17 KiB is refused; a body of exactly 16 KiB is read.
    let base = json!({ "ids": [&id] }).to_string();
    let padded = |total: usize| format!("{base}{}", " ".repeat(total - base.len()));
    let (status, body) = sign_raw(&scene, Some(&token), padded(17 * 1024)).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));
    let (status, body) = sign_raw(&scene, Some(&token), padded(16 * 1024)).await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = sign_raw(&scene, Some(&token), "not json".to_string()).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));

    let (status, body) = sign_raw(&scene, None, base.clone()).await;
    assert_eq!((status, code(&body)), (401, "invalid_token"));

    let user = scene.auth.make_user("member").await;
    let write_only = scene.auth.api_token(&user, &["write"]).await;
    let (status, body) = sign_raw(&scene, Some(&write_only), base.clone()).await;
    assert_eq!((status, code(&body)), (403, "insufficient_scope"));
    // The twin: a token with the scope `read` signs.
    let read = scene.auth.api_token(&user, &["read"]).await;
    let (status, body) = sign_raw(&scene, Some(&read), base).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn a_url_after_the_access_ends() {
    let scene = Scene::start(FileSettings::default()).await;
    let (a_id, a) = scene.member().await;
    let (_, b) = scene.member().await;
    let file = upload_id(&scene, &a, "freed.txt", b"freed").await;
    let note = scene.attach(&a_id, "doc", &file);

    let (status, answer) = sign(&scene, &b, &[&file]).await;
    assert_eq!(status, 200, "{answer}");
    let url = answer["urls"][&file].as_str().unwrap().to_string();
    assert_eq!(get_url(&scene, &url).await, 200);

    scene.clear(&a_id, &note, "doc");
    // The file is freed: its row is gone, so the URL gives 404, and a new request signs nothing.
    assert_eq!(get_url(&scene, &url).await, 404);
    let (status, answer) = sign(&scene, &b, &[&file]).await;
    assert_eq!(status, 200, "{answer}");
    assert!(answer["urls"].as_object().unwrap().is_empty(), "{answer}");
}

/// The keys of the `urls` of an answer, in the order of the answer.
fn ordered(answer: &Value) -> Vec<String> {
    answer["urls"].as_object().unwrap().keys().cloned().collect()
}

#[tokio::test]
async fn ids_that_are_no_texts_are_refused_and_duplicates_count_once() {
    let scene = Scene::start(FileSettings::default()).await;
    let (a_id, a) = scene.member().await;
    let (status, body) = sign_raw(&scene, Some(&a), json!({ "ids": [1] }).to_string()).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"));

    let one = upload_id(&scene, &a, "one.txt", b"one").await;
    let two = upload_id(&scene, &a, "two.txt", b"two").await;
    scene.attach(&a_id, "doc", &one);
    scene.attach(&a_id, "photo", &two);
    // The keys follow the request, after the duplicates are removed, in each run.
    for _ in 0..3 {
        let (status, answer) = sign(&scene, &a, &[&two, &one, &two, &one]).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(ordered(&answer), vec![two.clone(), one.clone()]);
    }
    let (_, answer) = sign(&scene, &a, &[&one, &two]).await;
    assert_eq!(ordered(&answer), vec![one, two]);
}

/// An impersonation session reads as its target: it signs what the target may read and nothing hidden from the target.
/// (A file with the mark of a replace, a place field that starts with `!`, cannot be reached over HTTP: only the write
/// path of the database makes it, and the route skips it with the same `is_mark` as the download.)
#[tokio::test]
async fn an_impersonation_session_signs_as_its_target() {
    let scene = Scene::start(FileSettings::default()).await;
    let (a_id, a) = scene.member().await;
    let target = scene.auth.make_user("member").await;
    let actor = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&target, &actor).await;
    let shared = upload_id(&scene, &a, "shared.txt", b"shared").await;
    let hidden = upload_id(&scene, &a, "hidden.txt", b"hidden").await;
    scene.attach(&a_id, "doc", &shared);
    scene.attach_private(&a_id, &hidden);
    let (status, answer) = sign(&scene, &acting.access_token, &[&shared, &hidden]).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(keys(&answer), sorted(vec![&shared]));
}

#[tokio::test]
async fn a_body_that_stops_ends_after_the_wait() {
    let scene = Scene::start(FileSettings::default()).await;
    let (_, token) = scene.member().await;
    let held = scene.hold_sign(&token).await;
    scene.auth.clock().advance(std::time::Duration::from_millis(files_scene::IDLE_MS.unsigned_abs()));
    let (status, body) = held.answer().await;
    assert_eq!((status, code(&body)), (408, "request_timeout"));
    // The twin: a whole body in time is read.
    let (status, body) = sign(&scene, &token, &[&test_id("twin")]).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn the_end_follows_the_setting() {
    let scene = Scene::start(FileSettings { url_minutes: 5, ..FileSettings::default() }).await;
    let (a_id, a) = scene.member().await;
    let file = upload_id(&scene, &a, "short.txt", b"short").await;
    scene.attach(&a_id, "doc", &file);
    let (status, answer) = sign(&scene, &a, &[&file]).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["expiresAt"], json!(scene.files.now_ms() + 5 * MINUTE_MS));
    let url = answer["urls"][&file].as_str().unwrap();
    assert!(url.contains(&format!("exp={}", scene.files.now_ms() + 5 * MINUTE_MS)), "{url}");
}

/// G1 (the plain HTTP plan of 2026-12-14, ruling 3): a bearer next to a signed URL, over plain HTTP from a peer that the
/// rule refuses, is 403 `insecure_transport`: the rule reads the header, not the branch. The twins: the signed URL alone
/// passes from that peer, and the bearer passes from loopback and from a trusted proxy.
#[tokio::test]
async fn a_bearer_beside_a_signed_url_takes_the_plain_http_rule() {
    let scene = Scene::start(FileSettings::default()).await;
    let (a_id, a) = scene.member().await;
    let one = upload_id(&scene, &a, "one.txt", b"one").await;
    scene.attach(&a_id, "doc", &one);
    let (status, answer) = sign(&scene, &a, &[&one]).await;
    assert_eq!(status, 200, "{answer}");
    let signed = answer["urls"][&one].as_str().unwrap().to_string();
    let router = scene.router_with(scene.caller(), PlainHttpPeers::LoopbackAndProxies(vec!["10.0.0.0/8".parse().unwrap()]));
    let get = |bearer: Option<&str>| {
        let mut request = Request::builder().method("GET").uri(path_of(&signed));
        if let Some(token) = bearer {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.body(Body::empty()).unwrap()
    };

    let (status, _, bytes) = send_from(&router, "192.0.2.1:5000", get(Some(&a))).await;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!((status, code(&body)), (403, "insecure_transport"), "{body}");

    assert_eq!(send_from(&router, "192.0.2.1:5000", get(None)).await.0, 200, "the signature alone");
    assert_eq!(send_from(&router, "127.0.0.1:5000", get(Some(&a))).await.0, 200, "loopback");
    assert_eq!(send_from(&router, "10.1.2.3:5000", get(Some(&a))).await.0, 200, "a trusted proxy");
}
