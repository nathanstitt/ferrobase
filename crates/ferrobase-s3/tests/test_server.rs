//! The test S3 server (part 1e-5, task 3): its checks of each request and its tools. The tests sign their requests with
//! `rusty-s3`, at the time of the `TestClock` of the server. No test waits for real time.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::TestClock;
use ferrobase_s3::test_server::{S3Server, Seen};
use ferrobase_sync::test_support::HANG_GUARD;
use reqwest::{Client, Method, Response, StatusCode};
use rusty_s3::actions::{
    AbortMultipartUpload, CompleteMultipartUpload, CreateMultipartUpload, DeleteObject, GetObject, HeadBucket, HeadObject, PutObject,
    UploadPart,
};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use url::Url;

const KEY: &str = "AKIATESTSERVER";
const SECRET: &str = "secret-of-the-test-server";
const REGION: &str = "eu-test-1";
const BUCKET: &str = "test-bucket";
/// 2026-12-14T00:00:00Z.
const START_MS: i64 = 1_797_206_400_000;
const LIFE: Duration = Duration::from_secs(300);

struct Scene {
    server: S3Server,
    clock: TestClock,
    client: Client,
    bucket: Bucket,
    credentials: Credentials,
}

impl Scene {
    async fn start() -> Scene {
        let clock = TestClock::at(START_MS);
        let server = S3Server::start(Arc::new(clock.clone()), BUCKET, REGION, KEY, SECRET).await;
        let endpoint: Url = server.endpoint().parse().expect("the endpoint is a URL");
        let bucket = Bucket::new(endpoint, UrlStyle::Path, BUCKET, REGION).expect("bucket");
        Scene { server, clock, client: ferrobase_s3::http_client().expect("client"), bucket, credentials: Credentials::new(KEY, SECRET) }
    }

    fn time(&self) -> jiff::Timestamp {
        jiff::Timestamp::from_millisecond(ferrobase_data::Clock::now_ms(&self.clock)).expect("a time")
    }

    fn put_url(&self, key: &str) -> Url {
        PutObject::new(&self.bucket, Some(&self.credentials), key).sign_with_time(LIFE, &self.time())
    }

    fn get_url(&self, key: &str) -> Url {
        GetObject::new(&self.bucket, Some(&self.credentials), key).sign_with_time(LIFE, &self.time())
    }

    async fn put(&self, key: &str, body: &'static [u8]) -> Response {
        self.client.put(self.put_url(key)).body(body).send().await.expect("a PUT")
    }

    async fn get(&self, key: &str) -> Response {
        self.client.get(self.get_url(key)).send().await.expect("a GET")
    }

    /// A signed request of a rusty-s3 action, sent with `method` and `body`.
    async fn send(&self, method: Method, url: Url, body: Vec<u8>) -> Response {
        self.client.request(method, url).body(body).send().await.expect("a request")
    }
}

fn seen_of(method: &str, key: &str, status: u16) -> (String, String, u16) {
    (method.to_string(), key.to_string(), status)
}

fn brief(seen: &[Seen]) -> Vec<(String, String, u16)> {
    seen.iter().map(|one| (one.method.clone(), one.key.clone(), one.status)).collect()
}

#[tokio::test]
async fn a_signed_put_and_get() {
    let scene = Scene::start().await;
    assert_eq!(scene.put("k1", b"abc").await.status(), StatusCode::OK);
    assert_eq!(scene.object_text("k1"), Some("abc".to_string()));

    let whole = scene.get("k1").await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.bytes().await.expect("body"), Bytes::from_static(b"abc"));

    let ranged = scene.client.get(scene.get_url("k1")).header("Range", "bytes=1-1").send().await.expect("a ranged GET");
    assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(ranged.headers().get("content-range").and_then(|value| value.to_str().ok()), Some("bytes 1-1/3"));
    assert_eq!(ranged.bytes().await.expect("body"), Bytes::from_static(b"b"));

    let head_url = HeadObject::new(&scene.bucket, Some(&scene.credentials), "k1").sign_with_time(LIFE, &scene.time());
    let head = scene.send(Method::HEAD, head_url, Vec::new()).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers().get("content-length").and_then(|value| value.to_str().ok()), Some("3"));

    let delete_url = DeleteObject::new(&scene.bucket, Some(&scene.credentials), "k1").sign_with_time(LIFE, &scene.time());
    assert_eq!(scene.send(Method::DELETE, delete_url.clone(), Vec::new()).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(scene.get("k1").await.status(), StatusCode::NOT_FOUND);
    assert!(scene.server.keys().is_empty());
    assert_eq!(scene.send(Method::DELETE, delete_url, Vec::new()).await.status(), StatusCode::NO_CONTENT, "a missing key is a 204 too");

    let seen = scene.server.seen();
    assert_eq!(
        brief(&seen[..6]),
        vec![
            seen_of("PUT", "k1", 200),
            seen_of("GET", "k1", 200),
            seen_of("GET", "k1", 206),
            seen_of("HEAD", "k1", 200),
            seen_of("DELETE", "k1", 204),
            seen_of("GET", "k1", 404),
        ]
    );
    assert!(seen[0].query.iter().any(|name| name == "X-Amz-Signature"), "the names of the query: {:?}", seen[0].query);
    assert!(seen[0].query.iter().all(|name| !name.contains('=')), "the record has names only");
    assert_eq!(scene.server.count("GET"), 3);
    assert_eq!(scene.server.count("PUT"), 1);
}

impl Scene {
    fn object_text(&self, key: &str) -> Option<String> {
        self.server.object(key).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[tokio::test]
async fn a_bad_signature_is_refused() {
    let scene = Scene::start().await;

    // Another secret.
    let other = Credentials::new(KEY, "another-secret");
    let url = PutObject::new(&scene.bucket, Some(&other), "k2").sign_with_time(LIFE, &scene.time());
    let answer = scene.send(Method::PUT, url, b"abc".to_vec()).await;
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);
    assert!(answer.text().await.expect("body").contains("SignatureDoesNotMatch"));

    // Another key id.
    let other = Credentials::new("AKIAOTHER", SECRET);
    let url = PutObject::new(&scene.bucket, Some(&other), "k2").sign_with_time(LIFE, &scene.time());
    assert_eq!(scene.send(Method::PUT, url, b"abc".to_vec()).await.status(), StatusCode::FORBIDDEN);

    // A changed key: the URL of `k2` used for `k3`.
    let mut url = scene.put_url("k2");
    url.set_path(&url.path().replace("/k2", "/k3"));
    assert_eq!(scene.send(Method::PUT, url, b"abc".to_vec()).await.status(), StatusCode::FORBIDDEN);

    // A method that was not signed: the URL of a GET used for a PUT and for a DELETE.
    assert_eq!(scene.send(Method::PUT, scene.get_url("k2"), b"abc".to_vec()).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(scene.send(Method::DELETE, scene.get_url("k2"), Vec::new()).await.status(), StatusCode::FORBIDDEN);

    // A signature with one changed byte, and a parameter that is given twice.
    let url = scene.put_url("k2");
    let mut changed = url.to_string();
    let at = changed.find("X-Amz-Signature=").expect("signature") + "X-Amz-Signature=".len();
    let first = if changed.as_bytes()[at] == b'0' { "1" } else { "0" };
    changed.replace_range(at..=at, first);
    assert_eq!(scene.send(Method::PUT, changed.parse().expect("url"), b"abc".to_vec()).await.status(), StatusCode::FORBIDDEN);
    let twice: Url = format!("{url}&X-Amz-Expires=604800").parse().expect("url");
    assert_eq!(scene.send(Method::PUT, twice, b"abc".to_vec()).await.status(), StatusCode::FORBIDDEN);

    // A URL with no query.
    let mut bare = scene.put_url("k2");
    bare.set_query(None);
    assert_eq!(scene.send(Method::PUT, bare, b"abc".to_vec()).await.status(), StatusCode::FORBIDDEN);

    assert!(scene.server.keys().is_empty(), "no refused request stored a byte");

    // `set_secret`: the old secret fails and the new one passes.
    assert_eq!(scene.put("k2", b"abc").await.status(), StatusCode::OK);
    scene.server.set_secret("the-new-secret");
    assert_eq!(scene.put("k2", b"xyz").await.status(), StatusCode::FORBIDDEN);
    assert_eq!(scene.object_text("k2"), Some("abc".to_string()));
    let fresh = Credentials::new(KEY, "the-new-secret");
    let url = PutObject::new(&scene.bucket, Some(&fresh), "k2").sign_with_time(LIFE, &scene.time());
    assert_eq!(scene.send(Method::PUT, url, b"xyz".to_vec()).await.status(), StatusCode::OK);
    assert_eq!(scene.object_text("k2"), Some("xyz".to_string()));
}

#[tokio::test]
async fn the_life_of_a_url() {
    let scene = Scene::start().await;
    scene.server.insert("k3", Bytes::from_static(b"abc"));
    let early = scene.get_url("k3");
    let late = scene.get_url("k3");

    scene.clock.advance(Duration::from_secs(299));
    assert_eq!(scene.client.get(early).send().await.expect("GET").status(), StatusCode::OK);

    scene.clock.advance(Duration::from_secs(2));
    let expired = scene.client.get(late).send().await.expect("GET");
    assert_eq!(expired.status(), StatusCode::FORBIDDEN);
    assert!(expired.text().await.expect("body").contains("AccessDenied"));

    // A URL that is signed in the future is refused too.
    let future = GetObject::new(&scene.bucket, Some(&scene.credentials), "k3")
        .sign_with_time(LIFE, &jiff::Timestamp::from_millisecond(ferrobase_data::Clock::now_ms(&scene.clock) + 60_000).expect("time"));
    assert_eq!(scene.client.get(future).send().await.expect("GET").status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn held_and_failed_requests() {
    let scene = Scene::start().await;
    let hold = scene.server.hold("PUT");
    let url = scene.put_url("k4");
    let client = scene.client.clone();
    let task = ferrobase_spawn::spawn(async move { client.put(url).body("abc").send().await.map(|answer| answer.status()) });

    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the request reaches the hold");
    assert_eq!(scene.server.count("PUT"), 1);
    assert!(!task.is_finished(), "the held request has no answer");
    assert!(scene.server.object("k4").is_none());
    hold.release();
    let status = tokio::time::timeout(HANG_GUARD, task).await.expect("an answer").expect("the task").expect("a PUT");
    assert_eq!(status, StatusCode::OK);
    assert!(scene.server.object("k4").is_some());

    scene.server.fail_next("GET", 503, 1, "mk-v4");
    let failed = scene.get("k4").await;
    assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(failed.text().await.expect("body").contains("mk-v4"));
    assert_eq!(scene.get("k4").await.status(), StatusCode::OK);

    // A failure is for a method: a PUT is not failed by a GET failure.
    scene.server.fail_next("DELETE", 500, 2, "mk-v4b");
    assert_eq!(scene.put("k4", b"abc").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_bucket_and_the_headers_of_an_answer() {
    let scene = Scene::start().await;
    let head = HeadBucket::new(&scene.bucket, Some(&scene.credentials)).sign_with_time(LIFE, &scene.time());
    assert_eq!(scene.send(Method::HEAD, head, Vec::new()).await.status(), StatusCode::OK);

    let other = Bucket::new(scene.server.endpoint().parse().expect("url"), UrlStyle::Path, "other-bucket", REGION).expect("bucket");
    let url = GetObject::new(&other, Some(&scene.credentials), "k5").sign_with_time(LIFE, &scene.time());
    let wrong = scene.client.get(url).send().await.expect("GET");
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
    assert!(wrong.text().await.expect("body").contains("NoSuchBucket"));

    scene.server.insert("dir/k5", Bytes::from_static(b"hello"));
    let mut action = GetObject::new(&scene.bucket, Some(&scene.credentials), "dir/k5");
    action.query_mut().insert("response-content-type", "image/png");
    action.query_mut().insert("response-content-disposition", "attachment; filename=\"a.png\"");
    action.query_mut().insert("response-cache-control", "private, max-age=300");
    let answer = scene.client.get(action.sign_with_time(LIFE, &scene.time())).send().await.expect("GET");
    assert_eq!(answer.status(), StatusCode::OK);
    let header = |name: &str| answer.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_string);
    assert_eq!(header("content-type").as_deref(), Some("image/png"));
    assert_eq!(header("content-disposition").as_deref(), Some("attachment; filename=\"a.png\""));
    assert_eq!(header("cache-control").as_deref(), Some("private, max-age=300"));

    // `last_query`: the credential and the signature are on the wire.
    let query = scene.server.last_query().expect("a query");
    assert!(query.contains("X-Amz-Signature="));
    assert!(query.contains(KEY));
    assert_eq!(scene.server.keys(), vec!["dir/k5".to_string()]);
}

#[tokio::test]
async fn range_tools() {
    let scene = Scene::start().await;
    scene.server.insert("k6", Bytes::from_static(b"0123456789"));
    scene.server.ignore_next_range();
    let ignored = scene.client.get(scene.get_url("k6")).header("Range", "bytes=2-3").send().await.expect("GET");
    assert_eq!(ignored.status(), StatusCode::OK);
    assert_eq!(ignored.bytes().await.expect("body"), Bytes::from_static(b"0123456789"));
    let honored = scene.client.get(scene.get_url("k6")).header("Range", "bytes=2-3").send().await.expect("GET");
    assert_eq!(honored.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(honored.bytes().await.expect("body"), Bytes::from_static(b"23"));
}

#[tokio::test]
async fn a_stalled_body_ends_when_the_server_drops() {
    let scene = Scene::start().await;
    scene.server.insert("k7", Bytes::from_static(b"0123456789"));
    scene.server.stall_next_body(4);
    let url = scene.get_url("k7");
    let mut answer = scene.client.get(url).send().await.expect("GET");
    assert_eq!(answer.status(), StatusCode::OK);
    let first = tokio::time::timeout(HANG_GUARD, answer.chunk()).await.expect("a chunk").expect("no error").expect("a chunk");
    assert_eq!(first, Bytes::from_static(b"0123"));
    drop(scene.server);
    let next = tokio::time::timeout(HANG_GUARD, answer.chunk()).await.expect("the body ends");
    assert!(next.is_err(), "the body of a dropped server is cut: {next:?}");
}

#[tokio::test]
async fn a_multipart_upload() {
    let scene = Scene::start().await;
    let create = CreateMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "big").sign_with_time(LIFE, &scene.time());
    let answer = scene.send(Method::POST, create, Vec::new()).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let parsed = CreateMultipartUpload::parse_response(&answer.text().await.expect("body")).expect("the XML of rusty-s3");
    let upload = parsed.upload_id().to_string();

    let part =
        |number: u16| UploadPart::new(&scene.bucket, Some(&scene.credentials), "big", number, &upload).sign_with_time(LIFE, &scene.time());
    let first_bytes = vec![b'a'; 5 * 1024 * 1024];
    let first = scene.send(Method::PUT, part(1), first_bytes.clone()).await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_etag = first.headers().get("etag").and_then(|value| value.to_str().ok()).expect("etag").to_string();
    let second = scene.send(Method::PUT, part(2), b"tail".to_vec()).await;
    assert_eq!(second.status(), StatusCode::OK);
    let second_etag = second.headers().get("etag").and_then(|value| value.to_str().ok()).expect("etag").to_string();
    assert_ne!(first_etag, second_etag);
    assert!(scene.server.object("big").is_none(), "no object before the complete");

    let complete = |etags: &[&str]| {
        let action = CompleteMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "big", &upload, etags.iter().copied());
        let url = action.sign_with_time(LIFE, &scene.time());
        (url, CompleteMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "big", &upload, etags.iter().copied()).body())
    };
    let (url, body) = complete(&[&first_etag, &second_etag]);
    let done = scene.send(Method::POST, url, body.into_bytes()).await;
    assert_eq!(done.status(), StatusCode::OK);
    rusty_s3::actions::CompleteMultipartUploadResponse::parse(&done.text().await.expect("body")).expect("the XML of rusty-s3");
    let stored = scene.server.object("big").expect("the object");
    assert_eq!(stored.len(), first_bytes.len() + 4);
    assert!(stored.ends_with(b"tail"));

    let (created, completed, aborted) = scene.server.multipart();
    assert_eq!((created, completed, aborted), (vec![upload.clone()], vec![upload.clone()], Vec::<String>::new()));

    // The complete of an upload that is gone is an error.
    let (url, body) = complete(&[&first_etag, &second_etag]);
    assert_eq!(scene.send(Method::POST, url, body.into_bytes()).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_small_part_that_is_not_the_last_is_refused_and_an_upload_aborts() {
    let scene = Scene::start().await;
    let create = CreateMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "small").sign_with_time(LIFE, &scene.time());
    let answer = scene.send(Method::POST, create, Vec::new()).await;
    let upload = CreateMultipartUpload::parse_response(&answer.text().await.expect("body")).expect("xml").upload_id().to_string();
    let part = |number: u16| {
        UploadPart::new(&scene.bucket, Some(&scene.credentials), "small", number, &upload).sign_with_time(LIFE, &scene.time())
    };
    let one = scene.send(Method::PUT, part(1), b"one".to_vec()).await;
    let one = one.headers().get("etag").and_then(|value| value.to_str().ok()).expect("etag").to_string();
    let two = scene.send(Method::PUT, part(2), b"two".to_vec()).await;
    let two = two.headers().get("etag").and_then(|value| value.to_str().ok()).expect("etag").to_string();
    let etags = [one.as_str(), two.as_str()];
    let action = CompleteMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "small", &upload, etags.iter().copied());
    let url = action.sign_with_time(LIFE, &scene.time());
    let body = CompleteMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "small", &upload, etags.iter().copied()).body();
    let refused = scene.send(Method::POST, url, body.into_bytes()).await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(refused.text().await.expect("body").contains("EntityTooSmall"));
    assert!(scene.server.object("small").is_none());

    let abort = AbortMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "small", &upload).sign_with_time(LIFE, &scene.time());
    assert_eq!(scene.send(Method::DELETE, abort, Vec::new()).await.status(), StatusCode::NO_CONTENT);
    let (_, completed, aborted) = scene.server.multipart();
    assert!(completed.is_empty());
    assert_eq!(aborted, vec![upload.clone()]);
    // The upload is gone: a part answers 404.
    assert_eq!(scene.send(Method::PUT, part(3), b"x".to_vec()).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_failed_part() {
    let scene = Scene::start().await;
    let create = CreateMultipartUpload::new(&scene.bucket, Some(&scene.credentials), "failing").sign_with_time(LIFE, &scene.time());
    let answer = scene.send(Method::POST, create, Vec::new()).await;
    let upload = CreateMultipartUpload::parse_response(&answer.text().await.expect("body")).expect("xml").upload_id().to_string();
    scene.server.fail_part(2, 500);
    let part = |number: u16| {
        UploadPart::new(&scene.bucket, Some(&scene.credentials), "failing", number, &upload).sign_with_time(LIFE, &scene.time())
    };
    assert_eq!(scene.send(Method::PUT, part(1), b"one".to_vec()).await.status(), StatusCode::OK);
    assert_eq!(scene.send(Method::PUT, part(2), b"two".to_vec()).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
}
