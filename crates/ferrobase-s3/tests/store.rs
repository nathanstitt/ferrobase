//! The S3 store (part 1e-5, task 4) against the test S3 server: put, open, delete, exists, multipart uploads, presigned
//! URLs, the secret key, deadlines, bounds, and that no secret reaches an error or a log line.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input (a large blob is a fixed pattern); the clock of the store and of the server is one
//! `TestClock`; a stalled request is a hold of the server and a `TestClock::advance` after `Hold::reached`; each test has
//! its own 0700 tempdir.

use std::future::Future;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::TestClock;
use ferrobase_data::files::{BlobStore, BlobStream, ByteRange, LocalBlobs, PresignGet, TempBlob};
use ferrobase_s3::store::{MIN_DOWNLOAD_BYTES_PER_SEC, download_too_slow};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{PART_BYTES, S3Blobs, S3Config, S3Error, S3Limits, S3Secret};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

const KEY: &str = "AKIATESTSTORE";
const SECRET: &str = "secret-of-the-store-test";
const REGION: &str = "eu-test-1";
const BUCKET: &str = "test-bucket";
/// 2026-12-14T00:00:00Z.
const START_MS: i64 = 1_797_206_400_000;
/// The SHA-256 of `hello world`.
const HELLO: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";
/// The store does not check the content, so a large blob has any hash.
const LARGE: &str = "abababababababababababababababababababababababababababababababab";

async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the wait of the test passed HANG_GUARD")
}

/// A secret that the test changes.
struct TestSecret(Mutex<(u64, Option<String>)>);

impl TestSecret {
    fn new(secret: &str) -> Arc<TestSecret> {
        Arc::new(TestSecret(Mutex::new((0, Some(secret.to_string())))))
    }

    fn set(&self, generation: u64, secret: Option<&str>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = (generation, secret.map(str::to_string));
    }
}

impl S3Secret for TestSecret {
    fn generation(&self) -> u64 {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(self.0.lock().unwrap_or_else(PoisonError::into_inner).1.clone().map(Zeroizing::new))
    }
}

struct Scene {
    server: S3Server,
    clock: TestClock,
    store: Arc<S3Blobs>,
    secret: Arc<TestSecret>,
    local: LocalBlobs,
    tmp: PathBuf,
    _dir: tempfile::TempDir,
}

fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode 0700");
    dir
}

impl Scene {
    async fn build(key: &str, secret: &str, limits: S3Limits) -> Scene {
        let clock = TestClock::at(START_MS);
        let server = S3Server::start(Arc::new(clock.clone()), BUCKET, REGION, key, secret).await;
        let secret = TestSecret::new(secret);
        let config = S3Config::new(&server.endpoint(), REGION, BUCKET, "", true, key).expect("a config");
        let dynamic: Arc<dyn S3Secret> = secret.clone();
        let store = S3Blobs::new(config, dynamic, Arc::new(clock.clone())).expect("a store").with_limits(limits);
        let dir = private_tempdir();
        let root = dir.path().join("files");
        let local = LocalBlobs::at(&root).expect("a local store for the temp files");
        Scene { server, clock, store: Arc::new(store), secret, local, tmp: root.join("tmp"), _dir: dir }
    }

    fn object_key(&self, hash: &str) -> String {
        self.store.config().object_key(hash).expect("a hash")
    }

    async fn temp(&self, bytes: &[u8]) -> TempBlob {
        let (temp, mut file) = self.local.temp().await.expect("a temp file");
        file.write_all(bytes).await.expect("write");
        file.flush().await.expect("flush");
        temp
    }

    fn tmp_entries(&self) -> usize {
        std::fs::read_dir(&self.tmp).expect("the temp area").count()
    }
}

async fn scene() -> Scene {
    Scene::build(KEY, SECRET, S3Limits::default()).await
}

async fn scene_with(limits: S3Limits) -> Scene {
    Scene::build(KEY, SECRET, limits).await
}

fn pattern(len: u64) -> Vec<u8> {
    (0..len).map(|index| u8::try_from(index % 251).expect("under 251")).collect()
}

async fn read_all(mut stream: BlobStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = guard(stream.next_chunk()).await.expect("a chunk") {
        out.extend_from_slice(&chunk);
    }
    out
}

fn text_of(error: S3Error) -> String {
    error.to_string()
}

/// A listener that answers each request with `reply` and closes. Gives its port.
async fn stub(reply: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
    let port = listener.local_addr().expect("address").port();
    ferrobase_spawn::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            ferrobase_spawn::spawn(async move {
                read_head(&mut stream).await;
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    port
}

/// A listener that answers one request with a 200 that promises a long body, and then sends one byte for each message.
async fn drip() -> (u16, mpsc::UnboundedSender<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
    let port = listener.local_addr().expect("address").port();
    let (sender, mut bytes) = mpsc::unbounded_channel::<Vec<u8>>();
    ferrobase_spawn::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else { return };
        read_head(&mut stream).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000000\r\n\r\n").await;
        let _ = stream.flush().await;
        while let Some(piece) = bytes.recv().await {
            if stream.write_all(&piece).await.is_err() || stream.flush().await.is_err() {
                return;
            }
        }
    });
    (port, sender)
}

async fn read_head(stream: &mut TcpStream) {
    let mut seen = Vec::new();
    let mut byte = [0_u8; 1];
    while !seen.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte).await {
            Ok(1) => seen.push(byte[0]),
            _ => return,
        }
    }
}

fn store_at(port: u16, clock: &TestClock) -> S3Blobs {
    let config = S3Config::new(&format!("http://127.0.0.1:{port}"), REGION, BUCKET, "", true, KEY).expect("a config");
    S3Blobs::new(config, TestSecret::new(SECRET), Arc::new(clock.clone())).expect("a store")
}

#[tokio::test]
async fn put_open_range_exists_delete() {
    let scene = scene().await;
    let store = &scene.store;
    guard(store.put(HELLO, scene.temp(b"hello world").await)).await.expect("put");

    let object = scene.server.object(&scene.object_key(HELLO)).expect("the object is on the server");
    assert_eq!(object, Bytes::from_static(b"hello world"));
    assert!(guard(store.exists(HELLO)).await.expect("exists"));
    assert_eq!(read_all(guard(store.open(HELLO, None)).await.expect("open")).await, b"hello world");
    let range = ByteRange { start: 6, len: 5 };
    assert_eq!(read_all(guard(store.open(HELLO, Some(range))).await.expect("open range")).await, b"world");
    assert_eq!(scene.tmp_entries(), 0, "the temp file is gone after the put");

    assert!(guard(store.delete(HELLO)).await.expect("delete"));
    assert!(!guard(store.exists(HELLO)).await.expect("exists"));
    let missing = guard(store.open(HELLO, None)).await.expect_err("a missing blob");
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    assert_eq!(store.identity(), store.config().identity());
}

#[tokio::test]
async fn a_hash_that_is_not_a_hash_sends_nothing() {
    let scene = scene().await;
    let error = guard(scene.store.exists("../x")).await.expect_err("not a hash");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    let temp = scene.temp(b"x").await;
    assert_eq!(guard(scene.store.put("ABC", temp)).await.expect_err("not a hash").kind(), ErrorKind::InvalidInput);
    assert!(scene.server.seen().is_empty(), "no request was sent");
    assert_eq!(scene.tmp_entries(), 0, "the temp file goes on this path too");
}

/// A put always sends the bytes: an object that exists now can still go by a DELETE of the sweep that timed out and
/// that the service does later, so "it exists" is no reason to skip the PUT.
#[tokio::test]
async fn an_existing_blob_is_sent_again() {
    let scene = scene().await;
    guard(scene.store.put(HELLO, scene.temp(b"hello world").await)).await.expect("first put");
    let (heads, puts) = (scene.server.count("HEAD"), scene.server.count("PUT"));
    guard(scene.store.put(HELLO, scene.temp(b"hello world").await)).await.expect("second put");
    assert_eq!(scene.server.count("PUT"), puts + 1, "the bytes were not sent again");
    assert_eq!(scene.server.count("HEAD"), heads, "a put sends no HEAD");
    assert_eq!(scene.server.object(&scene.object_key(HELLO)), Some(Bytes::from_static(b"hello world")));
    assert_eq!(scene.tmp_entries(), 0);
}

#[tokio::test]
async fn a_large_blob_is_a_multipart_upload() {
    let scene = scene().await;
    let bytes = pattern(2 * PART_BYTES + 5);
    guard(scene.store.put(LARGE, scene.temp(&bytes).await)).await.expect("put");

    let (created, completed, aborted) = scene.server.multipart();
    assert_eq!((created.len(), completed.len(), aborted.len()), (1, 1, 0));
    let seen = scene.server.seen();
    let parts = seen.iter().filter(|one| one.method == "PUT" && one.query.iter().any(|name| name == "partNumber")).count();
    assert_eq!(parts, 3);
    assert_eq!(scene.server.count("PUT"), 3, "a single PUT of the key was sent");
    assert_eq!(scene.server.count("POST"), 2, "one create and one complete");
    assert_eq!(scene.server.object(&scene.object_key(LARGE)).expect("the object"), Bytes::from(bytes));
    assert_eq!(scene.tmp_entries(), 0);
}

#[tokio::test]
async fn a_failed_part_aborts() {
    let scene = scene().await;
    scene.server.fail_part(2, 500);
    let bytes = pattern(2 * PART_BYTES + 5);
    let error = guard(scene.store.put(LARGE, scene.temp(&bytes).await)).await.expect_err("a failed part");
    assert_eq!(error.kind(), ErrorKind::Other);
    assert_eq!(error.to_string(), text_of(S3Error::Status(500)));

    let (created, completed, aborted) = scene.server.multipart();
    assert_eq!(created.len(), 1);
    assert_eq!(aborted, created, "the upload that was created is the one that was aborted");
    assert!(completed.is_empty());
    assert!(scene.server.object(&scene.object_key(LARGE)).is_none());
    assert!(scene.server.keys().is_empty());
    assert_eq!(scene.tmp_entries(), 0);
}

#[tokio::test]
async fn a_cancelled_multipart_upload_is_aborted() {
    let scene = scene().await;
    let part = scene.server.hold("PUT");
    let abort = scene.server.hold("DELETE");
    let store = Arc::clone(&scene.store);
    let temp = scene.temp(&pattern(2 * PART_BYTES + 5)).await;
    let task = ferrobase_spawn::spawn(async move { store.put(LARGE, temp).await });
    guard(part.reached()).await;
    task.abort();
    assert!(task.await.expect_err("cancelled").is_cancelled());

    // The drop of the cancelled put sends the abort by itself.
    guard(abort.reached()).await;
    let seen = scene.server.seen();
    let sent = seen.iter().find(|one| one.method == "DELETE").expect("an abort was sent");
    assert!(sent.query.iter().any(|name| name == "uploadId"));
    let (created, completed, _) = scene.server.multipart();
    assert_eq!(created.len(), 1);
    assert!(completed.is_empty());
    abort.release();
    part.release();
    assert_eq!(scene.tmp_entries(), 0, "the temp file went with the cancelled put");
}

#[tokio::test]
async fn a_presigned_get() {
    let scene = scene().await;
    scene.server.insert(&scene.object_key(HELLO), Bytes::from_static(b"hello world"));
    let get = PresignGet {
        life: Duration::from_secs(300),
        content_type: "image/png",
        disposition: "inline; filename=\"a.png\"",
        cache_control: "private, max-age=300",
    };
    let before = scene.server.seen().len();
    let url = guard(scene.store.presign_get(HELLO, get)).await.expect("presign").expect("a URL");
    assert_eq!(scene.server.seen().len(), before, "presign_get sent a request");
    assert!(url.contains("X-Amz-Expires=300"));

    let client = ferrobase_s3::http_client().expect("client");
    let answer = guard(client.get(&url).send()).await.expect("a GET");
    assert_eq!(answer.status().as_u16(), 200);
    assert_eq!(answer.headers().get("content-type").and_then(|value| value.to_str().ok()), Some("image/png"));
    assert_eq!(answer.headers().get("cache-control").and_then(|value| value.to_str().ok()), Some("private, max-age=300"));
    assert_eq!(guard(answer.bytes()).await.expect("body"), Bytes::from_static(b"hello world"));
    let query = scene.server.last_query().expect("a query");
    for name in ["response-content-type", "response-content-disposition", "response-cache-control"] {
        assert!(query.contains(name), "{name} is not in the query");
    }

    scene.clock.advance(Duration::from_secs(301));
    let late = guard(client.get(&url).send()).await.expect("a late GET");
    assert_eq!(late.status().as_u16(), 403);
    assert!(guard(scene.store.presign_get("nothash", get)).await.is_err());
}

#[tokio::test]
async fn a_presigned_get_lives_at_most_300_seconds() {
    let scene = scene().await;
    let get = |life| PresignGet { life, content_type: "text/plain", disposition: "inline", cache_control: "no-store" };
    let long = guard(scene.store.presign_get(HELLO, get(Duration::from_secs(3600)))).await.expect("presign").expect("a URL");
    assert!(long.contains("X-Amz-Expires=300"), "a caller cannot ask for more than 300 s");
    // The twin: a shorter life is kept.
    let short = guard(scene.store.presign_get(HELLO, get(Duration::from_secs(60)))).await.expect("presign").expect("a URL");
    assert!(short.contains("X-Amz-Expires=60"));
}

#[tokio::test]
async fn a_new_secret_is_used_at_the_next_request() {
    let scene = scene().await;
    guard(scene.store.put(HELLO, scene.temp(b"hello world").await)).await.expect("a put with s1");

    scene.server.set_secret("s2-of-the-store-test");
    scene.secret.set(1, Some("s2-of-the-store-test"));
    let other = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
    let other = &other[..64];
    guard(scene.store.put(other, scene.temp(b"two").await)).await.expect("a put with s2");
    let get = PresignGet { life: Duration::from_secs(60), content_type: "text/plain", disposition: "inline", cache_control: "no-store" };
    let url = guard(scene.store.presign_get(other, get)).await.expect("presign").expect("a URL");
    let answer = guard(ferrobase_s3::http_client().expect("client").get(&url).send()).await.expect("a GET");
    assert_eq!(answer.status().as_u16(), 200, "a presigned URL after a change is signed with the new secret");

    // The twin of the refusals: the old secret no longer passes the server.
    scene.secret.set(2, Some(SECRET));
    let refused = guard(scene.store.exists(HELLO)).await.expect_err("the old secret");
    assert_eq!(refused.to_string(), text_of(S3Error::Status(403)));

    let long = "x".repeat(300);
    for (generation, secret) in [(3, None), (4, Some(long.as_str())), (5, Some("has a space")), (6, Some(""))] {
        scene.secret.set(generation, secret);
        let error = guard(scene.store.exists(HELLO)).await.expect_err("no valid secret");
        assert_eq!(error.to_string(), text_of(S3Error::NoCredentials), "generation {generation}");
        assert!(guard(scene.store.presign_get(HELLO, get)).await.is_err());
    }
}

#[tokio::test]
async fn a_stalled_head_ends_at_its_deadline() {
    let scene = scene().await;
    // The twin: with no hold the call passes with no advance.
    assert!(!guard(scene.store.exists(HELLO)).await.expect("no hold"));

    let hold = scene.server.hold("HEAD");
    let store = Arc::clone(&scene.store);
    let task = ferrobase_spawn::spawn(async move { store.exists(HELLO).await });
    guard(hold.reached()).await;
    scene.clock.advance(Duration::from_secs(30));
    let error = guard(task).await.expect("the task").expect_err("the deadline");
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert_eq!(error.to_string(), text_of(S3Error::Timeout));
    hold.release();
}

#[tokio::test]
async fn a_stalled_put_ends_at_its_deadline() {
    let scene = scene().await;
    let hold = scene.server.hold("PUT");
    let store = Arc::clone(&scene.store);
    let temp = scene.temp(b"hello world").await;
    let task = ferrobase_spawn::spawn(async move { store.put(HELLO, temp).await });
    guard(hold.reached()).await;
    scene.clock.advance(Duration::from_secs(120));
    let error = guard(task).await.expect("the task").expect_err("the deadline");
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert_eq!(scene.tmp_entries(), 0, "the temp file is gone");
    hold.release();
}

#[tokio::test]
async fn a_stalled_download_ends_at_its_idle_limit() {
    let scene = scene().await;
    let key = scene.object_key(HELLO);
    scene.server.insert(&key, Bytes::from(pattern(200_000)));

    // The twin: with no stall the whole object arrives and no advance is needed.
    assert_eq!(read_all(guard(scene.store.open(HELLO, None)).await.expect("open")).await.len(), 200_000);

    scene.server.stall_next_body(65_536);
    let mut stream = guard(scene.store.open(HELLO, None)).await.expect("open");
    let mut got = 0;
    while got < 65_536 {
        let chunk = guard(stream.next_chunk()).await.expect("a chunk").expect("not the end");
        got += chunk.len();
    }
    assert_eq!(got, 65_536);
    let next = ferrobase_spawn::spawn(async move { stream.next_chunk().await });
    scene.clock.advance(Duration::from_secs(30));
    let error = guard(next).await.expect("the task").expect_err("the idle limit");
    assert_eq!(error.kind(), ErrorKind::TimedOut);
}

#[tokio::test]
async fn a_dropped_download_closes_its_connection() {
    let scene = scene().await;
    scene.server.insert(&scene.object_key(HELLO), Bytes::from(pattern(200_000)));
    scene.server.stall_next_body(65_536);
    let mut dropped = scene.server.stalled_bodies_dropped();
    let mut stream = guard(scene.store.open(HELLO, None)).await.expect("open");
    let first = guard(stream.next_chunk()).await.expect("a chunk").expect("not the end");
    assert!(!first.is_empty());
    assert_eq!(*dropped.borrow(), 0, "the body is still open");

    // No clock move: only the drop of the stream can end the read of the body.
    drop(stream);
    guard(dropped.wait_for(|count| *count >= 1)).await.expect("the server is alive");
}

#[tokio::test]
async fn a_download_that_is_too_slow_ends() {
    let floor = MIN_DOWNLOAD_BYTES_PER_SEC;
    assert!(!download_too_slow(0, 59_999), "inside the grace time");
    assert!(download_too_slow(0, 60_000), "no byte at the end of the grace time");
    assert!(!download_too_slow(floor * 60, 60_000), "exactly the floor");
    assert!(download_too_slow(floor * 60 - 1, 60_000), "just under the floor");
    assert!(!download_too_slow(1, 10_000), "a slow start is inside the grace time");

    // A body that drips one byte at a time: each wait is under the idle limit, the sum is over the grace time.
    let clock = TestClock::at(START_MS);
    let (port, bytes) = drip().await;
    let store = store_at(port, &clock);
    let mut stream = guard(store.open(HELLO, None)).await.expect("open");
    for byte in *b"abc" {
        bytes.send(vec![byte]).expect("the stub is alive");
        let chunk = guard(stream.next_chunk()).await.expect("a chunk").expect("not the end");
        assert_eq!(chunk.as_ref(), [byte]);
        clock.advance(Duration::from_secs(25));
    }
    bytes.send(vec![b'd']).expect("the stub is alive");
    let error = guard(stream.next_chunk()).await.expect_err("the floor of the rate");
    assert_eq!(error.kind(), ErrorKind::TimedOut);
}

#[tokio::test]
async fn a_fast_start_does_not_hide_a_later_drip() {
    // 8 MiB at once, then one byte for each 25 s. The average of the whole download stays above the floor for a long
    // time (8 MiB / 150 s is 55 KiB/s); the last 60 s of waiting do not.
    let clock = TestClock::at(START_MS);
    let (port, bytes) = drip().await;
    let store = store_at(port, &clock);
    let mut stream = guard(store.open(HELLO, None)).await.expect("open");
    let burst: usize = 8 * 1024 * 1024;
    bytes.send(vec![7_u8; burst]).expect("the stub is alive");
    let mut got = 0;
    while got < burst {
        got += guard(stream.next_chunk()).await.expect("a chunk").expect("not the end").len();
    }
    for _ in 0..5 {
        clock.advance(Duration::from_secs(25));
        bytes.send(vec![1]).expect("the stub is alive");
        let chunk = guard(stream.next_chunk()).await.expect("a chunk while the window is open").expect("not the end");
        assert_eq!(chunk.len(), 1);
    }
    clock.advance(Duration::from_secs(25));
    bytes.send(vec![1]).expect("the stub is alive");
    let error = guard(stream.next_chunk()).await.expect_err("the floor of the rate in the last window");
    assert_eq!(error.kind(), ErrorKind::TimedOut);
}

#[tokio::test]
async fn requests_are_bounded() {
    let scene = scene_with(S3Limits { requests: 2, ..S3Limits::default() }).await;
    let [first, second, third] = [scene.server.hold("HEAD"), scene.server.hold("HEAD"), scene.server.hold("HEAD")];
    let mut waits = scene.store.permit_waits();
    let tasks: Vec<_> = (0..3)
        .map(|_| {
            let store = Arc::clone(&scene.store);
            ferrobase_spawn::spawn(async move { store.exists(HELLO).await })
        })
        .collect();
    guard(first.reached()).await;
    guard(second.reached()).await;
    guard(waits.wait_for(|count| *count >= 1)).await.expect("the store is alive");
    assert_eq!(scene.server.count("HEAD"), 2, "a third request got no permit");

    first.release();
    guard(third.reached()).await;
    assert_eq!(scene.server.count("HEAD"), 3);
    second.release();
    third.release();
    for task in tasks {
        assert!(!guard(task).await.expect("the task").expect("an answer"));
    }
}

#[tokio::test]
async fn downloads_are_bounded() {
    let scene = scene_with(S3Limits { downloads: 2, ..S3Limits::default() }).await;
    scene.server.insert(&scene.object_key(HELLO), Bytes::from_static(b"hello world"));
    let first = guard(scene.store.open(HELLO, None)).await.expect("the first stream");
    let second = guard(scene.store.open(HELLO, None)).await.expect("the second stream");
    let third = guard(scene.store.open(HELLO, None)).await.expect_err("no free stream");
    assert_eq!(third.kind(), ErrorKind::WouldBlock);

    drop(first);
    let again = guard(scene.store.open(HELLO, None)).await.expect("a stream after a drop");
    assert_eq!(read_all(again).await, b"hello world");
    drop(second);
}

const FORBIDDEN: [&str; 5] = ["mk-secret-p10", "X-Amz-Signature", "X-Amz-Credential", "mk-key-p10", "mk-body-p10"];

fn assert_clean(what: &str, text: &str) {
    for marker in FORBIDDEN {
        assert!(!text.contains(marker), "{what} holds {marker}: {text}");
    }
}

fn assert_error_clean(what: &str, error: &std::io::Error) {
    assert_clean(what, &error.to_string());
    assert_clean(what, &format!("{error:?}"));
}

#[tokio::test]
async fn no_secret_in_an_error_or_a_log() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::build("mk-key-p10", "mk-secret-p10", S3Limits::default()).await;
    let mut errors = Vec::new();

    scene.server.fail_next("PUT", 403, 1, "mk-body-p10");
    errors.push(guard(scene.store.put(HELLO, scene.temp(b"hello world").await)).await.expect_err("a refused put"));
    scene.server.fail_next("HEAD", 500, 1, "mk-body-p10");
    errors.push(guard(scene.store.exists(HELLO)).await.expect_err("a refused head"));
    // The twin: the key id is on the wire, so only the texts of the store are clean.
    let query = scene.server.last_query().expect("a query");
    assert!(query.contains("mk-key-p10"), "the credential of the request holds the key id");

    // A closed port.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.local_addr().expect("address").port()
    };
    let lost = store_at(port, &scene.clock);
    errors.push(guard(lost.exists(HELLO)).await.expect_err("a closed port"));

    // A multipart upload whose abort fails.
    scene.server.fail_part(2, 500);
    scene.server.fail_next("DELETE", 500, 1, "mk-body-p10");
    errors.push(guard(scene.store.put(LARGE, scene.temp(&pattern(2 * PART_BYTES + 5)).await)).await.expect_err("a failed part"));
    let (created, _, aborted) = scene.server.multipart();
    assert_eq!(created.len(), 1);
    assert!(aborted.is_empty(), "the abort was refused");

    assert_eq!(errors.len(), 4);
    for (index, error) in errors.iter().enumerate() {
        assert_error_clean(&format!("error {index}"), error);
    }
    assert_eq!(errors[0].to_string(), text_of(S3Error::Status(403)));
    assert_eq!(errors[2].to_string(), text_of(S3Error::Connect));

    let events = log.all();
    let failed = log.named("s3_abort_failed");
    assert_eq!(failed.len(), 1, "the failed abort is logged once");
    assert_eq!(failed[0].level, tracing::Level::WARN);
    assert_eq!(failed[0].target, "ferrobase_s3");
    assert_eq!(failed[0].field("kind"), Some("status"));
    for event in &events {
        assert_clean("a log line", &format!("{event:?}"));
    }
}

#[tokio::test]
async fn a_redirect_is_a_status_and_its_location_is_not_logged() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let port = stub(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/mk-location?X-Amz-Signature=mk-loc-sig\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    let store = store_at(port, &TestClock::at(START_MS));
    let error = guard(store.exists(HELLO)).await.expect_err("a redirect");
    assert_eq!(error.to_string(), text_of(S3Error::Status(307)));
    let error = guard(store.open(HELLO, None)).await.expect_err("a redirect");
    assert_eq!(error.to_string(), text_of(S3Error::Status(307)));
    let dir = private_tempdir();
    let local = LocalBlobs::at(&dir.path().join("files")).expect("local");
    let (temp, mut file) = local.temp().await.expect("temp");
    file.write_all(b"x").await.expect("write");
    file.flush().await.expect("flush");
    let error = guard(store.put(HELLO, temp)).await.expect_err("a redirect");
    assert_eq!(error.to_string(), text_of(S3Error::Status(307)));
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains("mk-location") && !text.contains("mk-loc-sig"), "{text}");
    }
    let events = log.all();
    for event in &events {
        let line = format!("{event:?}");
        assert!(!line.contains("mk-location") && !line.contains("mk-loc-sig"), "{line}");
    }
}

#[tokio::test]
async fn a_range_must_be_a_range() {
    let scene = scene().await;
    scene.server.insert(&scene.object_key(HELLO), Bytes::from_static(b"hello world"));
    let range = Some(ByteRange { start: 6, len: 5 });
    scene.server.ignore_next_range();
    let error = guard(scene.store.open(HELLO, range)).await.expect_err("a 200 for a range");
    assert_eq!(error.to_string(), text_of(S3Error::BadAnswer));
    assert_eq!(read_all(guard(scene.store.open(HELLO, range)).await.expect("the next range")).await, b"world");
}

#[tokio::test]
async fn an_empty_range_and_a_range_past_the_end_are_empty_streams() {
    let scene = scene().await;
    scene.server.insert(&scene.object_key(HELLO), Bytes::from_static(b"hello world"));
    let before = scene.server.seen().len();
    let empty = guard(scene.store.open(HELLO, Some(ByteRange { start: 3, len: 0 }))).await.expect("an empty range");
    assert!(read_all(empty).await.is_empty());
    assert_eq!(scene.server.seen().len(), before, "an empty range sends no request");

    // The local store gives an empty stream for a start past the end; S3 answers 416.
    let past = guard(scene.store.open(HELLO, Some(ByteRange { start: 500, len: 5 }))).await.expect("past the end");
    assert!(read_all(past).await.is_empty());
    assert_eq!(scene.server.count("GET"), 1);
}

#[tokio::test]
async fn the_probe() {
    let scene = scene().await;
    guard(scene.store.probe()).await.expect("a probe");

    scene.server.fail_next("HEAD", 403, 1, "x");
    assert_eq!(guard(scene.store.probe()).await, Err(S3Error::Status(403)));

    let hold = scene.server.hold("HEAD");
    let store = Arc::clone(&scene.store);
    let task = ferrobase_spawn::spawn(async move { store.probe().await });
    guard(hold.reached()).await;
    scene.clock.advance(Duration::from_secs(30));
    assert_eq!(guard(task).await.expect("the task"), Err(S3Error::Timeout));
    hold.release();
}

#[tokio::test]
async fn a_missing_key_is_deleted() {
    let scene = scene().await;
    scene.server.fail_next("DELETE", 404, 1, "no such key");
    assert!(!guard(scene.store.delete(HELLO)).await.expect("a 404 of a delete is a blob that is gone"));
    // The twin: another refusal is an error.
    scene.server.fail_next("DELETE", 403, 1, "x");
    assert_eq!(guard(scene.store.delete(HELLO)).await.expect_err("a refusal").to_string(), text_of(S3Error::Status(403)));
}

#[tokio::test]
async fn an_object_of_another_size_is_sent_again() {
    let scene = scene().await;
    let key = scene.object_key(HELLO);
    scene.server.insert(&key, Bytes::from_static(b"abc"));
    guard(scene.store.put(HELLO, scene.temp(b"hello world").await)).await.expect("put");
    assert_eq!(scene.server.count("PUT"), 1, "the short object was not replaced");
    assert_eq!(scene.server.object(&key), Some(Bytes::from_static(b"hello world")));
    assert_eq!(scene.tmp_entries(), 0);
}

#[tokio::test]
async fn a_complete_that_times_out_is_aborted_when_the_object_is_not_there() {
    let scene = scene().await;
    let (create, complete) = (scene.server.hold("POST"), scene.server.hold("POST"));
    let store = Arc::clone(&scene.store);
    let temp = scene.temp(&pattern(2 * PART_BYTES + 5)).await;
    let task = ferrobase_spawn::spawn(async move { store.put(LARGE, temp).await });
    guard(create.reached()).await;
    create.release();
    guard(complete.reached()).await;

    // A complete has more time than a status line: 30 s do not end it.
    scene.clock.advance(Duration::from_secs(299));
    scene.clock.advance(Duration::from_secs(1));
    let error = guard(task).await.expect("the task").expect_err("the deadline of the complete");
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    let (created, completed, aborted) = scene.server.multipart();
    assert_eq!(aborted, created, "no object at the key: the upload is aborted");
    assert!(completed.is_empty());
    assert_eq!(scene.tmp_entries(), 0);
    complete.release();
}

#[tokio::test]
async fn a_complete_that_times_out_is_not_aborted_when_the_object_is_there() {
    let scene = scene().await;
    let size = 2 * PART_BYTES + 5;
    let (create, complete) = (scene.server.hold("POST"), scene.server.hold("POST"));
    let store = Arc::clone(&scene.store);
    let temp = scene.temp(&pattern(size)).await;
    let task = ferrobase_spawn::spawn(async move { store.put(LARGE, temp).await });
    guard(create.reached()).await;
    create.release();
    guard(complete.reached()).await;

    // The service finished the complete while the client waited for its answer.
    scene.server.insert(&scene.object_key(LARGE), Bytes::from(pattern(size)));
    scene.clock.advance(Duration::from_secs(300));
    guard(task).await.expect("the task").expect("the object is stored: the put is done");
    let (_, _, aborted) = scene.server.multipart();
    assert!(aborted.is_empty(), "a finished upload is not aborted");
    assert_eq!(scene.server.count("DELETE"), 0);
    complete.release();
}

#[tokio::test]
async fn a_cancel_during_the_abort_sends_no_second_abort() {
    let scene = scene().await;
    scene.server.fail_part(2, 500);
    let (first, second) = (scene.server.hold("DELETE"), scene.server.hold("DELETE"));
    let store = Arc::clone(&scene.store);
    let temp = scene.temp(&pattern(2 * PART_BYTES + 5)).await;
    let task = ferrobase_spawn::spawn(async move { store.put(LARGE, temp).await });
    guard(first.reached()).await;
    task.abort();
    assert!(task.await.expect_err("cancelled").is_cancelled());

    // A marker request that starts after the cancel: a second abort that the drop sent would be at the server first.
    assert!(!guard(scene.store.exists(HELLO)).await.expect("a marker"));
    assert_eq!(scene.server.count("DELETE"), 1, "a second abort was sent");
    first.release();
    second.release();
}
