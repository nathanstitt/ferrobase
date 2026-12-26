//! Channels of a Rust package (plan 2d-2, Task 8, a security task; spec 2d section 9; rulings 17-20): the test package
//! `fbtest` defines `fbtest.feed` (signed-in users subscribe and publish), `fbtest.notes` (the row rule `read` on
//! `fbtest/shared`) and `fbtest.gated` (a function rule), and the hub runs their rules as the rules of a JS channel.
//!
//! The scene (`Scene::start`) is a hub and a socket with the test authenticator (a test ends a session without a message to
//! the hub), the database of `fbtest`, and the channel service of the binary with the channels of the package and no pool.
//! V3 runs the binary: `serve` installs the channels of an active package only, and a publish after a `PackageDb::write`
//! comes after the commit of the write.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. A test waits on a frame or a process line; a frame that must not
//! come is proved by a later `ping` and its `pong`. `HANG_GUARD` is a failure path only.
use crate::common;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::calls_service::PoolSource;
use ferrobase::channel_service::{HubChannels, LiveChannels, RustChannels};
use ferrobase::routes_http::RouteSettings;
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{PackageAccess, PackageName, Peers, TestClock};
use ferrobase_js::{PackageSecretError, PackageSecrets};
use ferrobase_packages::package_channels::PackageChannels;
use ferrobase_packages::rust_package::{PackageContext, RustPackage};
use ferrobase_pkg_fbtest::{DECL, FEED_MAX_BYTES, Fbtest, GATED_TITLE};
use ferrobase_sync::auth::SessionKind;
use ferrobase_sync::limits::{CHANNEL_MESSAGE_BYTES, CHANNEL_QUEUE};
use ferrobase_sync::test_support::{Client, HANG_GUARD, TestAuthenticator, TestServer, start_with_schemas, test_id};
use serde_json::{Value, json};
use zeroize::Zeroizing;

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// The served `fbtest` of the scene tests: a test server with the schema of the package, the channel service with the
/// channels of the package, and the context of the package with its publish handle.
struct Scene {
    server: TestServer,
    cx: Arc<PackageContext>,
    /// The table of the Rust channels, linked to the hub as `serve` links it.
    channels: RustChannels,
    /// The clock of the wall limit of a Rust function rule: the limit comes only when a test moves it.
    clock: TestClock,
    call_limit: Duration,
}

impl Scene {
    /// A scene with the call limit `call_limit` for a function rule.
    async fn start(call_limit: Duration) -> Scene {
        let schema = DECL.schema.expect("fbtest has a schema");
        let server = start_with_schemas(&[("fbtest", schema, Peers::default())]).await;
        let name = PackageName::parse("fbtest").unwrap();
        let scope = PackageScope {
            package: name.clone(),
            private_tables: Default::default(),
            access: Arc::new(PackageAccess::single(name.clone())),
        };
        let fbtest = Fbtest::default();
        let list = fbtest.channels();
        let publisher = Arc::new(HubChannels::new(&server.hub, CHANNEL_MESSAGE_BYTES, CHANNEL_QUEUE));
        let cx = Arc::new(
            PackageContext::new(
                name.clone(),
                PackageDb::new(server.database.clone(), scope),
                Arc::new(|| None),
                BTreeMap::new(),
                Arc::new(NoSecrets),
                BTreeMap::new(),
            )
            .with_channels(PackageChannels::new(name.clone(), publisher, &list)),
        );
        let channels = RustChannels::for_hub(&server.hub);
        channels.install(&name, &cx, list);
        let source: PoolSource = Arc::new(|| None);
        let clock = TestClock::default();
        let service = LiveChannels::new(source, server.authenticator.clone(), &RouteSettings::standard(call_limit))
            .with_rust(channels.clone())
            .with_clock(Arc::new(clock.clone()));
        server.hub.attach_channels(Arc::new(service));
        Scene { server, cx, channels, clock, call_limit }
    }

    /// Moves the test clock to the wall backstop of the call limit, after the limit of the one running rule is set.
    async fn pass_the_wall_limit(&self) {
        guard("the rule sets its wall limit", self.clock.wait_for_sleepers(1)).await;
        self.clock.advance(ferrobase_js::call_backstop(self.call_limit));
    }

    /// The usual scene: a call limit that no test reaches.
    async fn usual() -> Scene {
        Scene::start(Duration::from_secs(60)).await
    }

    async fn connect(&self, user: &str) -> Client {
        Client::connect(self.server.port, &test_id(user)).await
    }

    /// The number of rows of `fbtest_items` with the title `title`.
    fn rows(&self, title: &str) -> i64 {
        let title = title.to_string();
        self.server
            .database
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM fbtest_items WHERE title = ?1", [title], |row| row.get(0)))
            .unwrap()
    }

    /// The code of the refusal of a publish of the package to `channel` and `key` with `data`, or `None` when it passed.
    fn refused(&self, channel: &str, key: Option<&str>, data: Value) -> Option<&'static str> {
        let channels = self.cx.channels().expect("the context has the channels handle");
        channels.publish(channel, key, data).err().map(|error| error.code)
    }
}

fn alice_id() -> String {
    test_id("alice")
}

/// The answer of a `chsub` of `id`: `chready`, or the code of its `error`. Each other frame before it is skipped.
async fn chsub_answer(client: &mut Client, id: &str) -> String {
    loop {
        let frame = client.next().await;
        if frame["id"] != id {
            continue;
        }
        if frame["t"] == "chready" {
            return "chready".to_string();
        }
        assert_eq!(frame["t"], "error", "{frame}");
        return frame["code"].as_str().unwrap_or_else(|| panic!("no code in {frame}")).to_string();
    }
}

/// Sends `chsub` and gives its answer.
async fn subscribe(client: &mut Client, id: &str, channel: &str) -> String {
    client.send(json!({ "t": "chsub", "id": id, "channel": channel })).await;
    chsub_answer(client, id).await
}

/// The next `chmsg`, and the frames that came before it.
async fn next_chmsg(client: &mut Client) -> (Value, Vec<Value>) {
    let mut before = Vec::new();
    loop {
        let frame = client.next().await;
        if frame["t"] == "chmsg" {
            return (frame, before);
        }
        before.push(frame);
    }
}

/// The code of the next `chclosed` of `id`. Each other frame before it is skipped.
async fn closed_code(client: &mut Client, id: &str) -> String {
    loop {
        let frame = client.next().await;
        if frame["t"] == "chclosed" && frame["id"] == id {
            return frame["code"].as_str().unwrap_or_else(|| panic!("no code in {frame}")).to_string();
        }
    }
}

/// The group `g1` with the row `r1` of `fbtest/shared`, and alice as its one member (`m1`).
fn seed_group(scene: &Scene) {
    scene
        .server
        .write_full(json!([
            { "op": "insert", "collection": "user_groups", "row": { "id": test_id("g1"), "name": "g1" } },
            { "op": "insert", "collection": "fbtest/shared", "row": { "id": test_id("r1"), "group_id": test_id("g1"), "title": "r1" } },
            { "op": "insert", "collection": "group_members", "row": { "id": test_id("m1"), "group_id": test_id("g1"), "user": alice_id() } },
        ]))
        .unwrap();
}

/// V1: a Rust row rule refuses a user who may not read the row, and the recheck after a commit closes a subscription whose
/// right the commit took away. Alice, a member of the group of `r1`, subscribes to `fbtest.notes:<r1>`; bob, who is not, is
/// `not_allowed`; a key that is no row id is `invalid_channel_key`. The delete of alice's membership gives her `chclosed`
/// `not_allowed`, and her `signedIn` subscription of the same connection stays and gets a publish.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rust_row_rule_refuses_and_closes() {
    let scene = Scene::usual().await;
    seed_group(&scene);
    let channel = format!("fbtest.notes:{}", test_id("r1"));
    let mut alice = scene.connect("alice").await;
    assert_eq!(subscribe(&mut alice, "h1", &channel).await, "chready");
    assert_eq!(subscribe(&mut alice, "h2", "fbtest.feed").await, "chready");
    let mut bob = scene.connect("bob").await;
    assert_eq!(subscribe(&mut bob, "h1", &channel).await, "not_allowed", "bob is not a member of the group of the row");
    assert_eq!(subscribe(&mut bob, "h2", "fbtest.notes:not-a-row").await, "invalid_channel_key");

    scene.server.write_full(json!([{ "op": "delete", "collection": "group_members", "id": test_id("m1") }])).unwrap();
    assert_eq!(closed_code(&mut alice, "h1").await, "not_allowed", "the commit took alice's read right away");
    assert_eq!(scene.refused("fbtest.feed", None, json!("still")), None);
    let (message, _) = next_chmsg(&mut alice).await;
    assert_eq!((&message["id"], &message["data"]), (&json!("h2"), &json!("still")), "{message}");
}

/// V2: a Rust function rule decides. `open` gets `chready`; `shut`, `boom` (a panic) and `fail` (an `Err`) get
/// `not_allowed`, and the server keeps serving after the panic (a `ping` gets its `pong`, and a later `open` passes).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rust_function_rule_decides() {
    let scene = Scene::usual().await;
    let mut alice = scene.connect("alice").await;
    assert_eq!(subscribe(&mut alice, "h1", "fbtest.gated:open").await, "chready");
    assert_eq!(subscribe(&mut alice, "h2", "fbtest.gated:shut").await, "not_allowed");
    assert_eq!(subscribe(&mut alice, "h3", "fbtest.gated:boom").await, "not_allowed", "a panic refuses");
    alice.expect_nothing_before_pong().await;
    assert_eq!(subscribe(&mut alice, "h4", "fbtest.gated:fail").await, "not_allowed", "an Err refuses");
    assert_eq!(subscribe(&mut alice, "h5", "fbtest.gated:open").await, "chready", "the server serves after the panic");
}

/// V2b: a function rule that does not end in the call limit refuses. The limit is on the test clock: the test moves it
/// when the rule is set, and measures no time. The twin: `open` passes in the same scene.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rust_function_rule_past_the_limit_refuses() {
    let scene = Scene::start(Duration::from_secs(1)).await;
    let mut alice = scene.connect("alice").await;
    alice.send(json!({ "t": "chsub", "id": "h1", "channel": "fbtest.gated:hang" })).await;
    scene.pass_the_wall_limit().await;
    assert_eq!(chsub_answer(&mut alice, "h1").await, "not_allowed");
    assert_eq!(subscribe(&mut alice, "h2", "fbtest.gated:open").await, "chready");
}

/// V2c: the `db` of a Rust function rule acts for the user, and a user whom the recheck before its write found gone
/// refuses, though the rule ignores the refusal of the write and returns `true`. The session of alice ends before the
/// `chsub` (the hub does not know it yet): the rule's write is refused, so no row, and the answer is `not_allowed`. The
/// twin: a session that stays gets `chready`, and the rule's write made the row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_that_swallows_the_refusal_still_refuses_a_user_who_is_gone() {
    let scene = Scene::usual().await;
    let leaves = TestAuthenticator::token_with(&alice_id(), SessionKind::User, false, "leaves");
    let mut gone = Client::connect_with_token(scene.server.port, &leaves).await.0;
    scene.server.authenticator.end_session(&leaves);
    assert_eq!(subscribe(&mut gone, "h1", &format!("fbtest.gated:{}", test_id("w1"))).await, "not_allowed");
    assert_eq!(scene.rows(GATED_TITLE), 0, "the recheck refused the write of the rule");

    let stays = TestAuthenticator::token_with(&alice_id(), SessionKind::User, false, "stays");
    let mut kept = Client::connect_with_token(scene.server.port, &stays).await.0;
    assert_eq!(subscribe(&mut kept, "h1", &format!("fbtest.gated:{}", test_id("w2"))).await, "chready");
    assert_eq!(scene.rows(GATED_TITLE), 1, "the rule wrote for a user who stays");
}

/// Proves that no `chmsg` waits for the connection of `client`: it subscribes `probe` to `fbtest.feed:<probe>` (a key that
/// only this call uses), the package publishes one message there, and the next frame must be that message. A wrong
/// message in the queue of the connection comes before it: the queue keeps its order. A `ping` cannot prove this, as the
/// socket arm of the connection answers it before the queue arm runs.
async fn no_chmsg_before_probe(scene: &Scene, client: &mut Client, probe: &str) {
    client.send(json!({ "t": "chsub", "id": probe, "channel": format!("fbtest.feed:{probe}") })).await;
    assert_eq!(client.next().await, json!({ "t": "chready", "id": probe }), "a frame came before the chready of the probe");
    assert_eq!(scene.refused("fbtest.feed", Some(probe), json!("probe")), None);
    let frame = client.next().await;
    assert_eq!((&frame["t"], &frame["id"], &frame["data"]), (&json!("chmsg"), &json!(probe), &json!("probe")), "{frame}");
}

/// V4: a client publishes to a Rust channel. Alice and bob subscribe to `fbtest.feed`; alice's `chpub` reaches bob with
/// `from` alice's id, and alice gets no echo (a probe message is her next frame).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_publishes_to_a_rust_channel() {
    let scene = Scene::usual().await;
    let mut alice = scene.connect("alice").await;
    let mut bob = scene.connect("bob").await;
    assert_eq!(subscribe(&mut alice, "h1", "fbtest.feed").await, "chready");
    assert_eq!(subscribe(&mut bob, "b1", "fbtest.feed").await, "chready");
    alice.send(json!({ "t": "chpub", "id": "h1", "data": { "n": 1 } })).await;
    let (message, _) = next_chmsg(&mut bob).await;
    assert_eq!((&message["id"], &message["data"], &message["from"]), (&json!("b1"), &json!({ "n": 1 }), &json!(alice_id())), "{message}");
    no_chmsg_before_probe(&scene, &mut alice, "p1").await;
}

/// V6 (plan 2d-2, ruling AF): the stop of a package (`RustChannels::remove`, as `RustRunning::stop_one` calls it) ends each
/// open subscription of its channels with `chclosed` and `channel_changed`, and a new `chsub` is `unknown_channel`. The
/// twin: the stop of another package changes no channel of `fbtest`, so the subscription stays and gets a publish.
///
/// The recheck comes before the socket in the connection's `select!`, so its frames come before the `pong` of a `ping`
/// that the test sends after the stop. The test runs on one thread: the connection's task does not run between the stop and
/// the `ping`, so at its next turn both are ready and the arm order alone decides.
#[tokio::test]
async fn a_package_stop_closes_its_channel_subscriptions() {
    let scene = Scene::usual().await;
    let mut alice = scene.connect("alice").await;
    assert_eq!(subscribe(&mut alice, "h1", "fbtest.feed").await, "chready");
    scene.channels.remove("other");
    alice.expect_nothing_before_pong().await;
    assert_eq!(scene.refused("fbtest.feed", None, json!("kept")), None);
    let message = alice.next().await;
    assert_eq!((&message["t"], &message["id"], &message["data"]), (&json!("chmsg"), &json!("h1"), &json!("kept")), "{message}");

    scene.channels.remove("fbtest");
    alice.send(json!({ "t": "ping" })).await;
    let closed = alice.next().await;
    assert_eq!((&closed["t"], &closed["id"], &closed["code"]), (&json!("chclosed"), &json!("h1"), &json!("channel_changed")), "{closed}");
    assert_eq!(alice.next().await, json!({ "t": "pong" }));
    assert_eq!(subscribe(&mut alice, "h2", "fbtest.feed").await, "unknown_channel");
}

/// V5: the refusals of `PackageChannels::publish` (ruling 18), with the codes of `channels.publish` of JS: an unknown
/// channel, a name with no package, a channel of another package, a key of 129 bytes, a key with U+2028, U+2029 or a
/// control character, an empty key, a key of a row channel that is no row id, data above the `max_bytes` of the channel,
/// and data above `channels.maxMessageBytes` for a channel with no `max_bytes`. The twins: a key of 128 bytes, data of
/// exactly the bound, and a row channel with a row id pass, and a valid publish reaches the subscriber.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rust_publish_refusals() {
    let scene = Scene::usual().await;
    assert_eq!(scene.refused("fbtest.none", None, json!(1)), Some("unknown_channel"));
    assert_eq!(scene.refused("feed", None, json!(1)), Some("unknown_channel"), "a name with no package");
    assert_eq!(scene.refused("other.feed", None, json!(1)), Some("channel_name_package"));
    assert_eq!(scene.refused("fbtest.feed", Some(&"k".repeat(129)), json!(1)), Some("invalid_channel_key"));
    assert_eq!(scene.refused("fbtest.feed", Some(&"k".repeat(128)), json!(1)), None, "a key of 128 bytes");
    assert_eq!(scene.refused("fbtest.feed", Some("a\u{2028}b"), json!(1)), Some("invalid_channel_key"));
    assert_eq!(scene.refused("fbtest.feed", Some("a\u{2029}b"), json!(1)), Some("invalid_channel_key"));
    assert_eq!(scene.refused("fbtest.feed", Some("a\nb"), json!(1)), Some("invalid_channel_key"));
    assert_eq!(scene.refused("fbtest.feed", Some(""), json!(1)), Some("invalid_channel_key"));
    assert_eq!(scene.refused("fbtest.notes", Some("not-a-row"), json!(1)), Some("invalid_channel_key"));
    assert_eq!(scene.refused("fbtest.notes", None, json!(1)), Some("invalid_channel_key"), "a row channel takes a key");
    assert_eq!(scene.refused("fbtest.notes", Some(&test_id("r1")), json!(1)), None, "a row id");

    // A JSON text of `"` + n characters + `"` has n + 2 bytes.
    let text = |bytes: usize| json!("x".repeat(bytes - 2));
    assert_eq!(scene.refused("fbtest.feed", None, text(FEED_MAX_BYTES + 1)), Some("message_too_large"));
    assert_eq!(scene.refused("fbtest.feed", None, text(FEED_MAX_BYTES)), None, "data of exactly max_bytes");
    let row = test_id("r1");
    assert_eq!(scene.refused("fbtest.notes", Some(&row), text(CHANNEL_MESSAGE_BYTES + 1)), Some("message_too_large"));
    assert_eq!(scene.refused("fbtest.notes", Some(&row), text(CHANNEL_MESSAGE_BYTES)), None, "the setting bounds a channel with none");

    let mut alice = scene.connect("alice").await;
    assert_eq!(subscribe(&mut alice, "h1", "fbtest.feed:k1").await, "chready");
    assert_eq!(scene.refused("fbtest.feed", Some(&"k".repeat(129)), json!("no")), Some("invalid_channel_key"));
    assert_eq!(scene.refused("fbtest.feed", Some("k1"), json!("yes")), None);
    let (message, _) = next_chmsg(&mut alice).await;
    assert_eq!((&message["id"], &message["data"], &message["from"]), (&json!("h1"), &json!("yes"), &Value::Null), "{message}");
    alice.expect_nothing_before_pong().await;
}

// ---------------------------------------------------------------------------------------------------------------------
// The binary.
// ---------------------------------------------------------------------------------------------------------------------

/// The names of the app of a process test.
fn app_naming(names: &[&str]) -> tempfile::TempDir {
    let app = common::example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["packages"] = json!(names);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

/// `ferrobase-test serve` of `app` on `data` with the env `env`, at its ready line.
fn start_binary(app: &Path, data: &Path, env: &[(&str, &str)]) -> common::Server {
    let mut command = common::ferrobase_test(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        common::PUBLIC_URL,
    ]);
    for (name, value) in env {
        command.env(name, value);
    }
    common::start_command(&mut command)
}

/// A POST of `POST /api/fbtest/feed` of the binary at `url` with the id `id`: the answer.
async fn post_feed(url: &str, id: &str) -> Value {
    let builder = ferrobase_client_tls::builder().unwrap_or_else(|error| panic!("no client builder: {error}"));
    let client = builder.no_proxy().build().unwrap_or_else(|error| panic!("no client: {error}"));
    let request = client.post(format!("{url}/api/fbtest/feed")).json(&json!({ "id": id }));
    let response = guard("a POST of /api/fbtest/feed", request.send()).await.unwrap_or_else(|error| panic!("the POST failed: {error}"));
    assert_eq!(response.status(), 200);
    guard("the body of /api/fbtest/feed", response.json()).await.unwrap_or_else(|error| panic!("the body is not JSON: {error}"))
}

/// V3 (fact B6): a Rust publish after a `PackageDb::write` comes after the commit of the write. On the binary, alice
/// subscribes to `fbtest.feed` and to `fbtest/items`; the route `POST /api/fbtest/feed` writes a row and then publishes its
/// id; alice reads the `change` of the row and its `commit` before the `chmsg`, which has `from: null`. The twin: with no
/// value for the secret `token` the package is inactive, and its channel does not exist (`unknown_channel`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rust_publish_after_a_write() {
    let app = app_naming(&["fbtest"]);

    let data = ferrobase_testlog::private_tempdir();
    let inactive = start_binary(app.path(), data.path(), &[]);
    let (mut client, _) = common::connect_as(inactive.port(), data.path(), "alice", None).await;
    assert_eq!(subscribe(&mut client, "h1", "fbtest.feed").await, "unknown_channel", "an inactive package has no channel");
    drop(client);
    drop(inactive);

    let data = ferrobase_testlog::private_tempdir();
    let active = start_binary(app.path(), data.path(), &[("FERROBASE_PKG_FBTEST_TOKEN", "t1")]);
    let (mut alice, _) = common::connect_as(active.port(), data.path(), "alice", None).await;
    alice.send(json!({ "t": "sub", "id": "s1", "collection": "fbtest/items", "where": null })).await;
    assert_eq!(alice.answer_of("s1").await["t"], "snapshot");
    assert_eq!(subscribe(&mut alice, "h1", "fbtest.feed").await, "chready");
    let id = test_id("f1");
    assert_eq!(post_feed(&active.url, &id).await, json!({ "id": id }));
    let (message, before) = next_chmsg(&mut alice).await;
    assert_eq!((&message["id"], &message["data"], &message["from"]), (&json!("h1"), &json!({ "id": id }), &Value::Null), "{message}");
    // The commit before the message is the commit of the write: it carries the seq of the change of the row, and comes
    // after that change.
    let change = before.iter().position(|frame| frame["t"] == "change" && frame.to_string().contains(&id));
    let seq = change.map(|at| before[at]["seq"].clone());
    let commit = before.iter().position(|frame| frame["t"] == "commit" && seq.as_ref().is_some_and(|seq| &frame["seq"] == seq));
    assert!(change.is_some() && commit.is_some(), "the change and the commit of the write came before the message: {before:?}");
    assert!(change < commit, "the change of the row comes before its commit: {before:?}");
}
