//! Named objects and the list of the S3 store (part 1e-6, task 4) against the test S3 server: put, open, exists and
//! delete of an object by a name below the prefix, and ListObjectsV2 in pages. A name cannot leave the prefix, and a
//! list answer that holds a key out of it is refused.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a wait that only a failure
//! reaches); no random input; the clock of the store and of the server is one `TestClock`; a stalled request is a hold
//! of the server and a `TestClock::advance` after `Hold::reached`; each test has its own 0700 tempdir.

use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::TestClock;
use ferrobase_data::files::{BlobStream, LocalBlobs, TempBlob};
use ferrobase_s3::test_server::S3Server;
use ferrobase_s3::{ObjectName, PART_BYTES, S3Blobs, S3Config, S3Error, S3Limits, S3Secret};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;
use rusty_s3::actions::ListObjectsV2;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use tokio::io::AsyncWriteExt;
use zeroize::Zeroizing;

const KEY: &str = "AKIATESTNAMED";
const SECRET: &str = "secret-of-the-named-test";
const REGION: &str = "eu-test-1";
const BUCKET: &str = "test-bucket";
const PREFIX: &str = "bk";
/// 2026-12-14T00:00:00Z.
const START_MS: i64 = 1_797_206_400_000;

async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the wait of the test passed HANG_GUARD")
}

struct FixedSecret(String);

impl S3Secret for FixedSecret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(Some(Zeroizing::new(self.0.clone())))
    }
}

struct Scene {
    server: S3Server,
    clock: TestClock,
    store: Arc<S3Blobs>,
    local: LocalBlobs,
    _dir: tempfile::TempDir,
}

impl Scene {
    async fn build(key: &str, secret: &str) -> Scene {
        let clock = TestClock::at(START_MS);
        let server = S3Server::start(Arc::new(clock.clone()), BUCKET, REGION, key, secret).await;
        let config = S3Config::new(&server.endpoint(), REGION, BUCKET, PREFIX, true, key).expect("a config");
        let dynamic: Arc<dyn S3Secret> = Arc::new(FixedSecret(secret.to_string()));
        let store = S3Blobs::new(config, dynamic, Arc::new(clock.clone())).expect("a store").with_limits(S3Limits::default());
        let dir = tempfile::tempdir().expect("a tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode 0700");
        let local = LocalBlobs::at(&dir.path().join("files")).expect("a local store for the temp files");
        Scene { server, clock, store: Arc::new(store), local, _dir: dir }
    }

    async fn temp(&self, bytes: &[u8]) -> TempBlob {
        let (temp, mut file) = self.local.temp().await.expect("a temp file");
        file.write_all(bytes).await.expect("write");
        file.flush().await.expect("flush");
        temp
    }

    /// Stores an object below the prefix with no request.
    fn fixture(&self, name: &str) {
        self.server.insert(&format!("{PREFIX}/{name}"), Bytes::from_static(b"xyz"));
    }
}

async fn scene() -> Scene {
    Scene::build(KEY, SECRET).await
}

fn name(text: &str) -> ObjectName {
    ObjectName::new(text).expect("a valid name")
}

async fn read_all(mut stream: BlobStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = guard(stream.next_chunk()).await.expect("a chunk") {
        out.extend_from_slice(&chunk);
    }
    out
}

fn names(page: &[(ObjectName, u64)]) -> Vec<&str> {
    page.iter().map(|(name, _)| name.as_str()).collect()
}

/// Fact B6: the parser of `rusty-s3` reads the XML of the test server, and a key with a space or a `%` comes back as it
/// was put (the server writes no `EncodingType`).
#[tokio::test]
async fn b6_the_list_answer_parses() {
    let scene = scene().await;
    scene.server.insert("odd/a b", Bytes::from_static(b"1"));
    scene.server.insert("odd/100%", Bytes::from_static(b"22"));
    scene.server.insert("odd/a+b", Bytes::from_static(b"333"));
    let bucket = Bucket::new(scene.server.endpoint().parse().expect("a URL"), UrlStyle::Path, BUCKET, REGION).expect("bucket");
    let credentials = Credentials::new(KEY, SECRET);
    let now = jiff::Timestamp::from_millisecond(START_MS).expect("a time");
    let mut action = bucket.list_objects_v2(Some(&credentials));
    action.with_prefix("odd/");
    action.with_max_keys(2);
    let url = action.sign_with_time(Duration::from_secs(300), &now);
    let client = ferrobase_s3::http_client().expect("client");
    let answer = guard(client.get(url).send()).await.expect("a list");
    assert_eq!(answer.status().as_u16(), 200);
    let text = guard(answer.text()).await.expect("a body");
    let parsed = ListObjectsV2::parse_response(&text).expect("the XML parses");
    let keys: Vec<(&str, Option<u64>)> = parsed.contents.iter().map(|one| (one.key.as_str(), one.size)).collect();
    // Byte order: `1` (0x31) before `a` (0x61); the third key (`a+b`) is on the next page.
    assert_eq!(keys, vec![("odd/100%", Some(2)), ("odd/a b", Some(1))]);
    assert!(parsed.next_continuation_token.is_some(), "the page is truncated, so it has a token");
    assert_eq!(scene.server.count("LIST"), 1);
}

#[tokio::test]
async fn named_objects() {
    let scene = scene().await;
    let store = &scene.store;
    let object = name("sets/a/db.sqlite");
    guard(store.put_named(&object, scene.temp(b"abc").await)).await.expect("put");
    assert_eq!(scene.server.object("bk/sets/a/db.sqlite"), Some(Bytes::from_static(b"abc")));
    assert_eq!(read_all(guard(store.open_named(&object)).await.expect("open")).await, b"abc");
    assert!(guard(store.exists_named(&object)).await.expect("exists"));
    guard(store.delete_named(&object)).await.expect("delete");
    assert!(!guard(store.exists_named(&object)).await.expect("exists"));
    assert!(scene.server.object("bk/sets/a/db.sqlite").is_none());
    assert_eq!(guard(store.open_named(&object)).await.expect_err("a missing object"), S3Error::NotFound);
    // A delete of a missing object is done.
    guard(store.delete_named(&object)).await.expect("a second delete");

    let large = name("sets/b/big");
    let bytes: Vec<u8> = (0..PART_BYTES + 1024 * 1024).map(|index| u8::try_from(index % 251).expect("under 251")).collect();
    guard(store.put_named(&large, scene.temp(&bytes).await)).await.expect("a large put");
    let (created, completed, aborted) = scene.server.multipart();
    assert_eq!((created.len(), completed.len(), aborted.len()), (1, 1, 0));
    let parts = scene.server.seen().iter().filter(|one| one.method == "PUT" && one.query.iter().any(|query| query == "partNumber")).count();
    assert_eq!(parts, 2, "17 MiB is two parts");
    assert_eq!(scene.server.object("bk/sets/b/big"), Some(Bytes::from(bytes)));
}

/// A put with a stop flag that is set stores nothing: the body ends before its first chunk, and a multipart upload is
/// aborted before its first part. With the flag clear the put stores the object (the twin).
#[tokio::test]
async fn a_put_until_a_set_flag_stores_nothing() {
    let scene = scene().await;
    let store = &scene.store;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let small = name("sets/c/small");
    // The body fails at its first chunk; the client names that fault as it sees it (the caller reads its own flag).
    guard(store.put_named_until(&small, scene.temp(b"abc").await, stop.clone())).await.expect_err("a stopped put");
    assert!(scene.server.object("bk/sets/c/small").is_none());
    let large = name("sets/c/big");
    let bytes = vec![3_u8; usize::try_from(PART_BYTES).expect("a size") + 1024];
    guard(store.put_named_until(&large, scene.temp(&bytes).await, stop)).await.expect_err("a stopped multipart put");
    assert!(scene.server.object("bk/sets/c/big").is_none());
    let (_, completed, _) = scene.server.multipart();
    assert!(completed.is_empty());
    let clear = Arc::new(std::sync::atomic::AtomicBool::new(false));
    guard(store.put_named_until(&small, scene.temp(b"abc").await, clear)).await.expect("a put");
    assert_eq!(scene.server.object("bk/sets/c/small"), Some(Bytes::from_static(b"abc")));
}

/// A create-only put stores an object that is not there, and leaves an object that is there as it is (a 412). The header
/// is one of the signed headers. A plain put still replaces.
#[tokio::test]
async fn a_create_only_put_does_not_replace() {
    let scene = scene().await;
    let store = &scene.store;
    let object = name("owner");
    guard(store.put_named_new(&object, scene.temp(b"first").await)).await.expect("a put of a new object");
    assert_eq!(scene.server.object("bk/owner"), Some(Bytes::from_static(b"first")));
    let query = scene.server.last_query().expect("a query");
    assert!(query.to_ascii_lowercase().contains("if-none-match"), "the header is signed: {query}");

    let error = guard(store.put_named_new(&object, scene.temp(b"second").await)).await.expect_err("an object that exists");
    assert_eq!(error, S3Error::AlreadyExists);
    assert_eq!(error.into_io().kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(scene.server.object("bk/owner"), Some(Bytes::from_static(b"first")));

    // The twin: the plain put replaces the object.
    guard(store.put_named(&object, scene.temp(b"third").await)).await.expect("a plain put");
    assert_eq!(scene.server.object("bk/owner"), Some(Bytes::from_static(b"third")));

    // One request only: a file over a part is refused before any request.
    let before = scene.server.seen().len();
    let large = vec![0_u8; usize::try_from(PART_BYTES).expect("a size") + 1];
    let error = guard(store.put_named_new(&name("big"), scene.temp(&large).await)).await.expect_err("a large file");
    assert_eq!(error, S3Error::BadArgument);
    assert_eq!(scene.server.seen().len(), before);
}

#[test]
fn names_are_checked() {
    let long = "a".repeat(513);
    for bad in ["../x", "a//b", "a/./b", "/a", "a/", "a b", "a%2f", "", ".", "..", "a/..", "a\\b", "é", long.as_str()] {
        assert_eq!(ObjectName::new(bad), None, "{bad:?} must be refused");
    }
    for good in ["sets/20261214T030000Z-manual-0a0b0c0d/seal", "a", "...", "a.b_c-d/e", "A/B", "a".repeat(512).as_str()] {
        assert!(ObjectName::new(good).is_some(), "{good:?} must pass");
    }
    let checked = name("sets/a");
    assert_eq!(checked.as_str(), "sets/a");
}

#[tokio::test]
async fn names_below_a_prefix_and_below_none() {
    let scene = scene().await;
    let object = name("sets/a");
    assert_eq!(scene.store.config().named_key(&object), "bk/sets/a");
    let config = S3Config::new("http://127.0.0.1:9", REGION, BUCKET, "", true, KEY).expect("a config");
    assert_eq!(config.named_key(&object), "sets/a");
}

#[tokio::test]
async fn a_list_in_pages() {
    let scene = scene().await;
    for one in ["sets/e", "sets/b", "sets/d", "sets/a", "sets/c", "blobs/x", "blobs/y"] {
        scene.fixture(one);
    }
    // An object below no prefix of ours, and one of a prefix that only starts with ours.
    scene.server.insert("bk2/sets/z", Bytes::from_static(b"z"));
    scene.server.insert("other/sets/z", Bytes::from_static(b"z"));

    let (first, more) = guard(scene.store.list("sets/", None, 2)).await.expect("first page");
    assert_eq!(names(&first), ["sets/a", "sets/b"]);
    assert!(more);
    assert!(first.iter().all(|(_, size)| *size == 3), "the sizes are those of the objects");
    let (second, more) = guard(scene.store.list("sets/", Some("sets/b"), 2)).await.expect("second page");
    assert_eq!(names(&second), ["sets/c", "sets/d"]);
    assert!(more);
    let (third, more) = guard(scene.store.list("sets/", Some("sets/d"), 2)).await.expect("third page");
    assert_eq!(names(&third), ["sets/e"]);
    assert!(!more);

    let (all, more) = guard(scene.store.list("", None, 1000)).await.expect("the whole prefix");
    assert_eq!(names(&all), ["blobs/x", "blobs/y", "sets/a", "sets/b", "sets/c", "sets/d", "sets/e"]);
    assert!(!more);
    assert_eq!(scene.server.count("LIST"), 4);
}

#[tokio::test]
async fn a_list_asks_only_what_is_checked() {
    let scene = scene().await;
    scene.fixture("sets/a");
    for (under, after, max) in [
        ("sets", None, 10),
        ("../", None, 10),
        ("sets/../", None, 10),
        ("/sets/", None, 10),
        ("sets//", None, 10),
        ("sets/", Some("blobs/x"), 10),
        ("sets/", Some("sets/../x"), 10),
        ("sets/", Some("sets/"), 10),
        ("sets/", None, 0),
        ("sets/", None, 1001),
    ] {
        let error = guard(scene.store.list(under, after, max)).await.expect_err("a bad argument");
        assert_eq!(error, S3Error::BadArgument, "{under:?} {after:?} {max}");
    }
    assert_eq!(scene.server.count("LIST"), 0, "no request was sent");
    // The twin: the same call with good arguments is a request.
    assert_eq!(guard(scene.store.list("sets/", Some("sets/0"), 1000)).await.expect("a page").0.len(), 1);
    assert_eq!(scene.server.count("LIST"), 1);
}

#[tokio::test]
async fn a_list_out_of_the_prefix_is_refused() {
    let scene = scene().await;
    scene.fixture("sets/a");
    // The twin: with no switch the page is good.
    assert_eq!(guard(scene.store.list("sets/", None, 10)).await.expect("a good page").0.len(), 1);

    for hostile in [
        "other/x",
        "bk2/sets/x",
        "bk/blobs/x",
        "bk/sets/../../etc/passwd",
        "bk/sets/../x",
        "bk/sets/a//b",
        "bk/sets/b c",
        "bk/sets/%2e%2e/x",
        "bk/sets/",
        "bk/sets/a",
        "",
    ] {
        scene.server.answer_list_with_key(hostile);
        let error = guard(scene.store.list("sets/", None, 10)).await.expect_err("a hostile answer");
        assert_eq!(error, S3Error::BadAnswer, "{hostile:?}");
    }
    // The switch is for one answer only.
    assert_eq!(guard(scene.store.list("sets/", None, 10)).await.expect("a good page again").0.len(), 1);
}

#[tokio::test]
async fn a_list_answer_is_bounded() {
    let scene = scene().await;
    scene.fixture("sets/a");
    // More keys than were asked for.
    scene.server.answer_list_with_key("bk/sets/b");
    assert_eq!(guard(scene.store.list("sets/", None, 1)).await.expect_err("a page over max"), S3Error::BadAnswer);
    // The twin: room for both.
    scene.server.answer_list_with_key("bk/sets/b");
    assert_eq!(guard(scene.store.list("sets/", None, 2)).await.expect("two keys").0.len(), 2);
    // A key that is not after the start.
    scene.server.answer_list_with_key("bk/sets/a");
    assert_eq!(guard(scene.store.list("sets/", Some("sets/a"), 10)).await.expect_err("a key at the start"), S3Error::BadAnswer);
    // A body over 1 MiB.
    scene.server.answer_list_with_key(&format!("bk/sets/{}", "a".repeat(2 * 1024 * 1024)));
    assert_eq!(guard(scene.store.list("sets/", None, 10)).await.expect_err("a body over the cap"), S3Error::BadAnswer);
}

#[tokio::test]
async fn the_deadlines_hold() {
    let scene = scene().await;
    scene.fixture("sets/a");
    let hold = scene.server.hold("LIST");
    let store = Arc::clone(&scene.store);
    let task = ferrobase_spawn::spawn(async move { store.list("sets/", None, 10).await });
    guard(hold.reached()).await;
    scene.clock.advance(Duration::from_secs(30));
    assert_eq!(guard(task).await.expect("the task").expect_err("the deadline"), S3Error::Timeout);
    hold.release();

    let hold = scene.server.hold("PUT");
    let store = Arc::clone(&scene.store);
    let temp = scene.temp(b"abc").await;
    let task = ferrobase_spawn::spawn(async move { store.put_named(&name("sets/p"), temp).await });
    guard(hold.reached()).await;
    scene.clock.advance(Duration::from_secs(120));
    assert_eq!(guard(task).await.expect("the task").expect_err("the deadline"), S3Error::Timeout);
    assert!(scene.server.object("bk/sets/p").is_none(), "the held request stored nothing");
    hold.release();

    let hold = scene.server.hold("DELETE");
    let store = Arc::clone(&scene.store);
    let task = ferrobase_spawn::spawn(async move { store.delete_named(&name("sets/a")).await });
    guard(hold.reached()).await;
    scene.clock.advance(Duration::from_secs(30));
    assert_eq!(guard(task).await.expect("the task").expect_err("the deadline"), S3Error::Timeout);
    hold.release();
}

#[tokio::test]
async fn a_list_request_is_verified() {
    let scene = scene().await;
    scene.fixture("sets/a");
    let client = ferrobase_s3::http_client().expect("client");
    let now = jiff::Timestamp::from_millisecond(START_MS).expect("a time");
    let bucket = Bucket::new(scene.server.endpoint().parse().expect("a URL"), UrlStyle::Path, BUCKET, REGION).expect("bucket");
    let signed = |secret: &str| {
        let credentials = Credentials::new(KEY, secret);
        let mut action = bucket.list_objects_v2(Some(&credentials));
        action.with_prefix("bk/sets/");
        action.sign_with_time(Duration::from_secs(300), &now)
    };
    let good = guard(client.get(signed(SECRET)).send()).await.expect("a list");
    assert_eq!(good.status().as_u16(), 200);
    let wrong_secret = guard(client.get(signed("not-the-secret")).send()).await.expect("a list");
    assert_eq!(wrong_secret.status().as_u16(), 403);
    // A query that was changed after the signature.
    let original = signed(SECRET);
    let changed = original.as_str().replace("prefix=bk%2Fsets%2F", "prefix=bk%2F");
    assert_ne!(changed, original.as_str(), "the prefix was changed");
    let tampered = guard(client.get(changed).send()).await.expect("a list");
    assert_eq!(tampered.status().as_u16(), 403);
    // An expired URL.
    let url = signed(SECRET);
    scene.clock.advance(Duration::from_secs(301));
    let late = guard(client.get(url).send()).await.expect("a list");
    assert_eq!(late.status().as_u16(), 403);
}

const FORBIDDEN: [&str; 5] = ["mk-o6", "X-Amz-", "mk-secret-o6", "mk-key-o6", "Signature"];

fn assert_clean(what: &str, text: &str) {
    for marker in FORBIDDEN {
        assert!(!text.contains(marker), "{what} holds {marker}: {text}");
    }
}

#[tokio::test]
async fn no_secret_in_errors() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let scene = Scene::build("mk-key-o6", "mk-secret-o6").await;
    scene.fixture("sets/a");
    scene.server.fail_next("LIST", 403, 1, "mk-o6");
    let error = guard(scene.store.list("sets/", None, 10)).await.expect_err("a refused list");
    assert_eq!(error, S3Error::Status(403));
    assert_clean("the text", &error.to_string());
    assert_clean("the debug text", &format!("{error:?}"));
    // The twin: the credential is on the wire, so only the texts of the store are clean.
    assert!(scene.server.last_query().expect("a query").contains("mk-key-o6"));

    scene.server.answer_list_with_key("other/mk-o6");
    let error = guard(scene.store.list("sets/", None, 10)).await.expect_err("a hostile answer");
    assert_eq!(error, S3Error::BadAnswer);
    assert_clean("the text", &error.to_string());
    assert_clean("the debug text", &format!("{error:?}"));

    scene.server.fail_next("PUT", 500, 1, "mk-o6");
    let error = guard(scene.store.put_named(&name("sets/q"), scene.temp(b"abc").await)).await.expect_err("a refused put");
    assert_eq!(error, S3Error::Status(500));
    assert_clean("the text", &error.to_string());

    let events = log.all();
    for event in &events {
        assert_clean("a log line", &format!("{event:?}"));
    }
}
