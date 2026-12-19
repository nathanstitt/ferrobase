//! Channels on the served app (plan 2d-2, Task 7, a security task; spec 2d section 9): the channel service of the binary
//! over the pool of the live generation (`LiveChannels`), the delivery of a server publish to the hub (`HubChannels`), and
//! the settings `channels.*`.
//!
//! Two kinds of test. The binary tests (E1, E2, E3) start `serve` on the fixture app `tests/fixtures/channels`, so they
//! test the wiring of the start. The scene tests (`Scene::start`) put the pool of the same fixture, a hub with a socket,
//! the call service, `LiveChannels` and `HubChannels` together in the process, with the test authenticator: a test ends a
//! session without a message to the hub, holds a place of the pool at a gate, and swaps the generation.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. A test waits on a frame, on a request of the pool or on a
//! process line; a frame that must not come is proved by a later `ping` and its `pong`. `HANG_GUARD` is a failure path
//! only.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod common;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::calls_service::{LiveCalls, PoolSource};
use ferrobase::channel_service::{HubChannels, LiveChannels};
use ferrobase::routes_http::RouteSettings;
use ferrobase_js::{JobSettings, PoolSettings};
use ferrobase_sync::auth::SessionKind;
use ferrobase_sync::test_support::{Client, HANG_GUARD, TestAuthenticator, test_id};
use serde_json::{Value, json};

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

fn chsub(id: &str, channel: &str) -> Value {
    json!({ "t": "chsub", "id": id, "channel": channel })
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
    client.send(chsub(id, channel)).await;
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

fn alice_id() -> String {
    test_id("alice")
}

fn bob_id() -> String {
    test_id("bob")
}

// ---------------------------------------------------------------------------------------------------------------------
// The binary.
// ---------------------------------------------------------------------------------------------------------------------

/// A POST of the public route `/publish` of the binary at `url`: the answer of `channels.publish` (`{ ok }` or
/// `{ ok: false, code }`).
async fn route_publish(url: &str, channel: &str, data: &Value) -> Value {
    let builder = ferrobase_client_tls::builder().unwrap_or_else(|error| panic!("no client builder: {error}"));
    let client = builder.no_proxy().build().unwrap_or_else(|error| panic!("no client: {error}"));
    let request = client.post(format!("{url}/api/notes/publish")).json(&json!({ "channel": channel, "data": data }));
    let response = guard("a POST of /publish", request.send()).await.unwrap_or_else(|error| panic!("the POST failed: {error}"));
    assert_eq!(response.status(), 200);
    guard("the body of /publish", response.json()).await.unwrap_or_else(|error| panic!("the body is not JSON: {error}"))
}

/// E1: a route calls `channels.publish`; a subscriber of the channel and key gets `chmsg` with the data and `from: null`
/// (server code). The twin: a subscriber of another key gets nothing (a ping after the message gets its pong first). The
/// `ready` of a server with no flag tells the defaults 64 and 16,384.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_publishes_to_subscribers() {
    let app = server_code::fixture_copy("channels");
    let data = common::private_dir();
    let server = common::start_app(app.path(), data.path());
    let (mut alice, ready) = common::connect_as(server.port(), data.path(), "alice", None).await;
    assert_eq!((&ready["limits"]["maxChannels"], &ready["limits"]["maxChannelBytes"]), (&json!(64), &json!(16_384)), "{ready}");
    let (mut bob, _) = common::connect_as(server.port(), data.path(), "bob", None).await;
    assert_eq!(subscribe(&mut alice, "h1", "notes.news:k1").await, "chready");
    assert_eq!(subscribe(&mut bob, "h1", "notes.news:k2").await, "chready");

    let answer = route_publish(&server.url, "notes.news:k1", &json!({ "n": 1 })).await;
    assert_eq!(answer, json!({ "ok": true }));
    let (message, _) = next_chmsg(&mut alice).await;
    assert_eq!((&message["id"], &message["data"], &message["from"]), (&json!("h1"), &json!({ "n": 1 }), &Value::Null), "{message}");
    bob.expect_nothing_before_pong().await;
}

/// E2: a function rule of the app decides at `chsub`, on the binary: alice passes for the key of her own id, and is
/// refused (`not_allowed`) for the key of bob's id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_function_rule_from_the_app() {
    let app = server_code::fixture_copy("channels");
    let data = common::private_dir();
    let server = common::start_app(app.path(), data.path());
    let (mut alice, _) = common::connect_as(server.port(), data.path(), "alice", None).await;
    assert_eq!(subscribe(&mut alice, "h1", &format!("notes.mine:{}", alice_id())).await, "chready");
    assert_eq!(subscribe(&mut alice, "h2", &format!("notes.mine:{}", bob_id())).await, "not_allowed");
}

/// E3: the settings `channels.*` reach the hub and the pool. With `--channels-max-subscriptions 2` and
/// `--channels-max-message-bytes 100`, `ready.limits` says 2 and 100, the third `chsub` is `too_many_channels`, and a
/// server publish of 101 bytes of JSON is `message_too_large` while one of 100 bytes passes. `ferrobase config show` lists
/// the four keys with their defaults.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_settings_reach_ready_and_the_bounds() {
    let app = server_code::fixture_copy("channels");
    let data = common::private_dir();
    let flags = ["--channels-max-subscriptions", "2", "--channels-max-message-bytes", "100"];
    let server = common::start_app_with(app.path(), data.path(), &flags);
    let (mut alice, ready) = common::connect_as(server.port(), data.path(), "alice", None).await;
    assert_eq!((&ready["limits"]["maxChannels"], &ready["limits"]["maxChannelBytes"]), (&json!(2), &json!(100)), "{ready}");
    assert_eq!(subscribe(&mut alice, "h1", "notes.news:a").await, "chready");
    assert_eq!(subscribe(&mut alice, "h2", "notes.news:b").await, "chready");
    assert_eq!(subscribe(&mut alice, "h3", "notes.news:c").await, "too_many_channels");

    // The JSON text of a string of n letters is n + 2 bytes.
    let over = route_publish(&server.url, "notes.news:a", &json!("x".repeat(99))).await;
    assert_eq!(over, json!({ "ok": false, "code": "message_too_large" }));
    let at = route_publish(&server.url, "notes.news:a", &json!("x".repeat(98))).await;
    assert_eq!(at, json!({ "ok": true }));
    let (message, _) = next_chmsg(&mut alice).await;
    assert_eq!(message["data"], json!("x".repeat(98)), "only the message at the bound came");
    drop(alice);
    drop(server);

    let mut command = common::ferrobase(&["config", "show", "--data"]);
    command.arg(data.path()).args(["--public-url", "https://a.example"]);
    let shown = common::guarded_output(&mut command);
    assert!(shown.status.success(), "{}", String::from_utf8_lossy(&shown.stderr));
    let shown = String::from_utf8(shown.stdout).unwrap_or_else(|error| panic!("{error}"));
    for line in [
        "channels.maxSubscriptions = 64  # the default",
        "channels.maxMessageBytes = 16384  # the default",
        "channels.publishPerSecond = 10  # the default",
        "channels.queueMessages = 256  # the default",
    ] {
        assert!(shown.lines().any(|shown| shown == line), "{line}: {shown}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The scene.
// ---------------------------------------------------------------------------------------------------------------------

/// The text of `server/channels.ts` of the fixture without `notes.old`: the generation of E4 after the swap.
const CHANNELS_WITHOUT_OLD: &str = "import { channels } from 'ferrobase:server'
channels.define('notes.news', { subscribe: 'signedIn' })
channels.define('notes.mine', { subscribe: ({ user, key }) => key === user.id })
";

fn pool_settings(route_calls: usize) -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 2, route_calls, after_calls: 4, ..PoolSettings::default() }
}

/// The fixture `channels` on a pool, a hub with a socket, and on that hub the call service and the channel service of
/// the binary; the pool delivers its publishes to the hub.
struct Scene {
    built: server_code::Built,
}

impl Scene {
    /// A scene with `route_calls` places and no wait for a place.
    async fn start(route_calls: usize) -> Scene {
        let pool = pool_settings(route_calls);
        let jobs = JobSettings::for_pool(&pool);
        let built = server_code::start_built("channels", pool, jobs).await;
        let mut settings = RouteSettings::standard(Duration::from_secs(60));
        settings.limits.wait = Duration::ZERO;
        let current = built.pool.clone();
        let source: PoolSource = Arc::new(move || Some(current.clone()));
        let authenticator = built.server.authenticator.clone();
        let hub = &built.server.hub;
        hub.attach_channels(Arc::new(LiveChannels::new(source.clone(), authenticator.clone(), &settings)));
        hub.attach_calls(Arc::new(LiveCalls::new(source, authenticator, &settings)));
        built.pool.attach_channels(Arc::new(HubChannels::new(hub, ferrobase_sync::limits::CHANNEL_MESSAGE_BYTES)));
        Scene { built }
    }

    async fn usual() -> Scene {
        Scene::start(4).await
    }

    async fn connect_with(&self, token: &str) -> Client {
        Client::connect_with_token(self.built.server.port, token).await.0
    }

    async fn alice(&self) -> Client {
        Client::connect(self.built.server.port, &alice_id()).await
    }

    /// Waits until a call has reached `__test.wait(name)`.
    async fn at_gate(&self, name: &str) {
        let pool = self.built.pool.clone();
        let text = format!("wait:{name}");
        let waited = guard("a call at its gate", tokio::task::spawn_blocking(move || pool.wait_for_requests_for_tests(&text, 1))).await;
        waited.unwrap_or_else(|error| panic!("the wait for a request failed: {error}"));
    }

    fn open(&self, gate: &str) {
        self.built.pool.open_for_tests(gate);
    }

    /// The generation of the pool changes to one whose `server/channels.ts` is `text`.
    async fn swap_channels_to(&self, text: &str) {
        server_code::package_server::write_server(self.built.app.path(), "notes", "channels.ts", text);
        let bundle = server_code::built_bundle(self.built.app.path()).await;
        let pool = self.built.pool.clone();
        let swapped = guard("the swap", tokio::task::spawn_blocking(move || pool.swap(bundle))).await;
        swapped.unwrap_or_else(|error| panic!("the swap task failed: {error}")).unwrap_or_else(|error| panic!("the swap failed: {error}"));
    }

    /// The number of rows of `notes_notes` with the title `title`.
    fn rows(&self, title: &str) -> i64 {
        let title = title.to_string();
        let counted = self
            .built
            .server
            .database
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM notes_notes WHERE title = ?1", [title], |row| row.get(0)));
        counted.unwrap_or_else(|error| panic!("the count failed: {error}"))
    }
}

/// The `callResult` of `id`, and the frames before it.
async fn call_result(client: &mut Client, id: &str) -> (Value, Vec<Value>) {
    let mut before = Vec::new();
    loop {
        let frame = client.next().await;
        if frame["t"] == "callResult" && frame["id"] == id {
            return (frame, before);
        }
        before.push(frame);
    }
}

/// A call of `name` with `args` that must give a value; it gives the value and the frames before the answer.
async fn call_value(client: &mut Client, id: &str, name: &str, args: &Value) -> (Value, Vec<Value>) {
    client.send(json!({ "t": "call", "id": id, "name": name, "args": args })).await;
    let (answer, before) = call_result(client, id).await;
    assert_eq!(answer["ok"], true, "{answer}");
    (answer["value"].clone(), before)
}

/// E4: a swap that keeps a channel keeps its live subscriptions: a subscription of `notes.news` made before the swap
/// gets a message that the new generation publishes. A `chsub` of `notes.old`, which the new generation does not have, is
/// `unknown_channel`; the twin, a `chsub` of `notes.news` after the swap, passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swap_keeps_live_subscriptions() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    assert_eq!(subscribe(&mut alice, "h1", "notes.news:k").await, "chready");
    assert_eq!(subscribe(&mut alice, "h2", "notes.old:k").await, "chready", "the old generation has notes.old");
    scene.swap_channels_to(CHANNELS_WITHOUT_OLD).await;

    // The publish goes out before the function answers, so the `chmsg` comes before the `callResult`.
    let (sent, before) = call_value(&mut alice, "c1", "notes.publish", &json!({ "channel": "notes.news:k", "data": { "n": 2 } })).await;
    assert_eq!(sent, json!({ "ok": true }));
    let message = before.iter().find(|frame| frame["t"] == "chmsg").unwrap_or_else(|| panic!("no chmsg in {before:?}"));
    assert_eq!((&message["id"], &message["data"]), (&json!("h1"), &json!({ "n": 2 })), "{message}");

    assert_eq!(subscribe(&mut alice, "h3", "notes.old:k2").await, "unknown_channel");
    assert_eq!(subscribe(&mut alice, "h4", "notes.news:k2").await, "chready");
}

/// A function rule that cannot run (no place of the route class in the wait: `server_busy`) refuses: `not_allowed`, never
/// a pass. The twin: when the place is free again, the same `chsub` passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_that_cannot_run_refuses() {
    let scene = Scene::start(1).await;
    let mut holder = scene.alice().await;
    holder.send(json!({ "t": "call", "id": "c1", "name": "notes.hold", "args": { "gate": "busy" } })).await;
    scene.at_gate("busy").await;
    let mut alice = scene.alice().await;
    let mine = format!("notes.mine:{}", alice_id());
    assert_eq!(subscribe(&mut alice, "h1", &mine).await, "not_allowed");
    scene.open("busy");
    let (answer, _) = call_result(&mut holder, "c1").await;
    assert_eq!(answer["value"], "held", "{answer}");
    scene.built.pool.wait_for_counts(|counts| counts.shared_calls == 0);
    assert_eq!(subscribe(&mut alice, "h2", &mine).await, "chready");
}

/// The `db` of a function rule acts for the connection, with its real scopes: a token with only `read` subscribes to
/// `notes.writes`, whose rule writes, and is refused (`not_allowed`, nothing written). The twin: a session writes and
/// passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_has_the_scopes_of_its_connection() {
    let scene = Scene::usual().await;
    let mut reader = scene.connect_with(&TestAuthenticator::read_only_api_token(&alice_id(), "r1")).await;
    assert_eq!(subscribe(&mut reader, "h1", "notes.writes:by-token").await, "not_allowed");
    assert_eq!(scene.rows("by-token"), 0, "a read token cannot write through a rule");

    let mut session = scene.alice().await;
    assert_eq!(subscribe(&mut session, "h1", "notes.writes:by-session").await, "chready");
    assert_eq!(scene.rows("by-session"), 1);
}

/// The `db` of a function rule rechecks its user before a write: a session that ends while the rule waits at a gate
/// cannot write, and the rule refuses (`not_allowed`). The twin: a session that stays writes and passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_rechecks_its_user() {
    let scene = Scene::usual().await;
    let stays = TestAuthenticator::token_with(&alice_id(), SessionKind::User, false, "stays");
    let mut twin = scene.connect_with(&stays).await;
    twin.send(chsub("h1", "notes.writes:gate-stays")).await;
    scene.at_gate("gate-stays").await;
    scene.open("gate-stays");
    assert_eq!(chsub_answer(&mut twin, "h1").await, "chready");
    assert_eq!(scene.rows("gate-stays"), 1);

    let leaves = TestAuthenticator::token_with(&alice_id(), SessionKind::User, false, "leaves");
    let mut client = scene.connect_with(&leaves).await;
    client.send(chsub("h1", "notes.writes:gate-leaves")).await;
    scene.at_gate("gate-leaves").await;
    scene.built.server.authenticator.end_session(&leaves);
    scene.open("gate-leaves");
    assert_eq!(chsub_answer(&mut client, "h1").await, "not_allowed");
    assert_eq!(scene.rows("gate-leaves"), 0, "a user who is gone cannot write through a rule");
}

/// A server publish after a write of the same call comes behind the commit: the subscriber gets the `change` of the row
/// before the `chmsg` that names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_publish_after_a_write_comes_after_its_commit() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    alice.send(json!({ "t": "sub", "id": "s1", "collection": "notes/notes", "where": null })).await;
    loop {
        let frame = alice.next().await;
        if frame["id"] == "s1" || frame["sub"] == "s1" {
            break;
        }
    }
    assert_eq!(subscribe(&mut alice, "h1", "notes.news:order").await, "chready");
    alice
        .send(json!({ "t": "call", "id": "c1", "name": "notes.addThenPublish", "args": { "channel": "notes.news:order", "title": "o" } }))
        .await;
    let (message, before) = next_chmsg(&mut alice).await;
    let id = message["data"]["id"].as_str().unwrap_or_else(|| panic!("no id in {message}")).to_string();
    assert!(
        before.iter().any(|frame| frame["t"] == "change" && frame.to_string().contains(&id)),
        "the change of the row came before the message: {before:?}"
    );
}
