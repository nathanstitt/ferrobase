//! Channel subscriptions (protocol 8, spec 9.2 step 1): the name, the key and the count checks, the id space that `chsub`
//! shares with `sub` and `agg`, and the `subscribe` rules (`signedIn`, a row rule, a function rule) with a `FakeChannels`
//! for the server code. Then the delivery (spec 9.2 steps 2-3, 9.3): server and client publishes, no echo to the publishing
//! subscription, the checks of `chpub` (the size, the rate, the `publish` rule, the `from` stamp), and the bounded queue
//! with `chgap`. Then the recheck of the row rules after a commit (spec 9.2 step 5, plan ruling 10): `chclosed` with
//! `not_allowed` or `not_found` after the frames of the commit, only for a commit that can change the rule. Each refusal
//! has a twin that passes. No test waits on time: a test waits on a frame, on a gate or on an
//! event of the hub, and the time of `at` and of the publish buckets is the hub's `TestClock`.
//!
//! Q1, Q2 and `a_refused_publish_rule_holds` need two properties for their exact frame order: the `current_thread`
//! runtime of `#[tokio::test]` (a burst of `Hub::publish` calls from the test ends before a connection task runs), and the
//! `biased` arm order of `serve` (the commits and the rule decisions before the channel queue, plan ruling 9). A test here
//! that changes to `flavor = "multi_thread"`, or a change of that arm order, must change these tests too. The ping arm
//! comes before the channel queue arm too (`the_ping_goes_before_a_ready_channel_queue`).
//!
//! A `ping` cannot prove that no `chmsg` came: the socket arm of `serve` answers the `ping` before the channel queue arm
//! runs, so a wrong message in the queue can go out after the `pong`. A test that proves that no `chmsg` came uses
//! `no_chmsg_before_probe`: a probe message through the same queue, which keeps its order. `expect_nothing_before_pong`
//! stays for the frames that the socket arm sends (the answers of `chsub` and `chpub`).
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_data::{CollectionName, UserId, test_user};
use ferrobase_sync::{
    auth::{CLOSE_SESSION_ENDED, SessionKind, Sockets},
    calls::{CallAnswer, FunctionScope},
    channels::{ChannelDef, ChannelRule, RowCan, RuleUse},
    limits::{HubConfig, Limits},
    protocol::ErrorBody,
    test_support::{
        Client, FakeCalls, FakeChannels, FakeDecision, FakePanic, HANG_GUARD, TestAuthenticator, TestClock, TestServer, fresh_key,
        start_with_channels, start_with_clock, start_with_config, test_id,
    },
};
use serde_json::{Value, json};

/// `notes`: a user reads only the notes that they own.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": {},
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": null
            }
        }
    }
}"#;

fn channel(name: &str, subscribe: ChannelRule) -> ChannelDef {
    ChannelDef { name: name.to_string(), subscribe, publish: None, max_bytes: None, publish_per_second: None }
}

/// A function rule of the fake's code (the build `b1`).
fn function_rule() -> ChannelRule {
    ChannelRule::Function { build: "b1".to_string() }
}

fn row_rule(operation: RowCan) -> ChannelRule {
    ChannelRule::Row { collection: CollectionName::parse("notes/notes").unwrap(), operation }
}

/// A service with `notes.feed` (`signedIn`), `notes.rows` (a row rule of `read`) and `notes.edit` (a row rule of
/// `update`).
fn channels() -> Arc<FakeChannels> {
    let channels = FakeChannels::new();
    channels.define(channel("notes.feed", ChannelRule::SignedIn));
    channels.define(channel("notes.rows", row_rule(RowCan::Read)));
    channels.define(channel("notes.edit", row_rule(RowCan::Update)));
    channels
}

async fn serve(channels: &Arc<FakeChannels>) -> TestServer {
    start_with_channels(SCHEMA, channels.clone()).await
}

fn chsub(id: &str, channel: &str) -> Value {
    json!({"t": "chsub", "id": id, "channel": channel})
}

fn ready(id: &str) -> Value {
    json!({"t": "chready", "id": id})
}

/// The code of a refused `chsub`, after a check that the frame is an `error` of `id`.
fn refusal(answer: &Value, id: &str) -> String {
    assert_eq!((answer["t"].as_str(), answer["id"].as_str()), (Some("error"), Some(id)), "{answer}");
    answer["code"].as_str().unwrap_or_default().to_string()
}

/// Sends `chsub` and returns the answer.
async fn subscribe(client: &mut Client, id: &str, channel: &str) -> Value {
    client.send(chsub(id, channel)).await;
    client.next().await
}

fn insert(id: &str, owner: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(id), "title": "t", "owner": test_id(owner)}}])
}

#[tokio::test]
async fn signed_in_subscribe_gets_chready() {
    let channels = channels();
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(subscribe(&mut client, "h1", "notes.feed").await, ready("h1"));
    assert_eq!(subscribe(&mut client, "h2", "notes.feed:any key").await, ready("h2"));
    assert!(channels.decisions().is_empty(), "a signedIn rule runs no server code");
    assert_eq!(server.hub.channel_links("notes.feed", None), 1);
    assert_eq!(server.hub.channel_links("notes.feed", Some("any key")), 1);
}

#[tokio::test]
async fn an_unknown_channel_is_refused() {
    let channels = channels();
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for (id, name) in [("h1", "notes.other"), ("h2", "notes.other:k"), ("h3", "notes"), ("h4", ":notes.feed")] {
        assert_eq!(refusal(&subscribe(&mut client, id, name).await, id), "unknown_channel", "{name}");
    }
    assert_eq!(server.hub.channel_links("notes.other", None), 0);
    // The twin: a channel that exists passes on the same connection, and the refused ids are free.
    assert_eq!(subscribe(&mut client, "h1", "notes.feed").await, ready("h1"));
}

#[tokio::test]
async fn the_key_rules() {
    let channels = channels();
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let long = "k".repeat(129);
    for (id, name) in [
        ("h1", "notes.feed:".to_string()),
        ("h2", format!("notes.feed:{long}")),
        ("h3", "notes.feed:a\u{1}b".to_string()),
        ("h4", "notes.feed:a\u{2028}b".to_string()),
        ("h5", "notes.feed:a\u{2029}b".to_string()),
    ] {
        assert_eq!(refusal(&subscribe(&mut client, id, &name).await, id), "invalid_channel_key", "{name:?}");
    }
    // The twins: 128 bytes pass, and a key with a `:` in it is a key (the split is at the first `:`).
    let longest = "k".repeat(128);
    assert_eq!(subscribe(&mut client, "h1", &format!("notes.feed:{longest}")).await, ready("h1"));
    assert_eq!(subscribe(&mut client, "h2", "notes.feed:a:b").await, ready("h2"));
    assert_eq!(server.hub.channel_links("notes.feed", Some("a:b")), 1);
    // Other text that is not ASCII passes.
    assert_eq!(subscribe(&mut client, "h3", "notes.feed:caf\u{e9}\u{2027}").await, ready("h3"));
}

#[tokio::test]
async fn a_row_rule_needs_a_row_id() {
    let channels = channels();
    let server = serve(&channels).await;
    server.write_full(insert("n1", "alice")).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for (id, name) in [("h1", "notes.rows".to_string()), ("h2", "notes.rows:abc".to_string())] {
        assert_eq!(refusal(&subscribe(&mut client, id, &name).await, id), "invalid_channel_key", "{name}");
    }
    // The twin: a row id passes.
    assert_eq!(subscribe(&mut client, "h1", &format!("notes.rows:{}", test_id("n1"))).await, ready("h1"));
}

#[tokio::test]
async fn a_row_rule_checks_the_row() {
    let channels = channels();
    let server = serve(&channels).await;
    server.write_full(insert("n1", "alice")).unwrap();
    server.write_full(insert("n2", "bob")).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let (own, other, missing) = (test_id("n1"), test_id("n2"), test_id("n3"));
    assert_eq!(subscribe(&mut client, "h1", &format!("notes.rows:{own}")).await, ready("h1"));
    assert_eq!(refusal(&subscribe(&mut client, "h2", &format!("notes.rows:{other}")).await, "h2"), "not_allowed");
    assert_eq!(refusal(&subscribe(&mut client, "h3", &format!("notes.rows:{missing}")).await, "h3"), "not_allowed");
    // The rule of `update` decides for `can: 'update'`.
    assert_eq!(subscribe(&mut client, "h4", &format!("notes.edit:{own}")).await, ready("h4"));
    assert_eq!(refusal(&subscribe(&mut client, "h5", &format!("notes.edit:{other}")).await, "h5"), "not_allowed");
    assert_eq!(server.hub.channel_links("notes.rows", Some(&other)), 0, "a refused chsub is not in the table");
    // The twin of bob's note: bob passes.
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(subscribe(&mut bob, "h2", &format!("notes.rows:{other}")).await, ready("h2"));
}

#[tokio::test]
async fn the_sixty_fifth_is_refused() {
    let channels = channels();
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for n in 0..64 {
        let id = format!("h{n}");
        assert_eq!(subscribe(&mut client, &id, &format!("notes.feed:{n}")).await, ready(&id));
    }
    assert_eq!(refusal(&subscribe(&mut client, "h64", "notes.feed:64").await, "h64"), "too_many_channels");
    assert_eq!(server.hub.channel_links("notes.feed", Some("64")), 0);
    // The twin: a `chunsub` frees one place. It has no answer.
    client.send(json!({"t": "chunsub", "id": "h0"})).await;
    client.expect_nothing_before_pong().await;
    assert_eq!(server.hub.channel_links("notes.feed", Some("0")), 0, "chunsub removes the subscription from the table");
    assert_eq!(subscribe(&mut client, "h64", "notes.feed:64").await, ready("h64"));
}

#[tokio::test]
async fn a_chsub_id_meets_a_sub_id() {
    let channels = channels();
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(json!({"t": "sub", "id": "x", "collection": "notes/notes", "where": null})).await;
    assert_eq!(client.answer_of("x").await["t"], "snapshot");
    assert_eq!(refusal(&subscribe(&mut client, "x", "notes.feed").await, "x"), "id_in_use");
    assert_eq!(server.hub.channel_links("notes.feed", None), 0);
    // A live chsub id is in use for a chsub, and for a sub.
    assert_eq!(subscribe(&mut client, "y", "notes.feed").await, ready("y"));
    assert_eq!(refusal(&subscribe(&mut client, "y", "notes.feed:k").await, "y"), "id_in_use");
    client.send(json!({"t": "sub", "id": "y", "collection": "notes/notes", "where": null})).await;
    let answer = client.answer_of("y").await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{answer}");
    // The twin: after `unsub` of x the id passes for a chsub.
    client.send(json!({"t": "unsub", "id": "x"})).await;
    assert_eq!(subscribe(&mut client, "x", "notes.feed").await, ready("x"));
}

#[tokio::test]
async fn a_function_rule_decides() {
    let channels = channels();
    for name in ["notes.yes", "notes.no", "notes.fails"] {
        channels.define(channel(name, function_rule()));
    }
    channels.answer("notes.yes", Ok(true));
    channels.answer("notes.no", Ok(false));
    channels.answer("notes.fails", Err(ErrorBody::new("rejected", "the rule threw".into())));
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(subscribe(&mut client, "h1", "notes.yes:k1").await, ready("h1"));
    assert_eq!(refusal(&subscribe(&mut client, "h2", "notes.no:k2").await, "h2"), "not_allowed");
    assert_eq!(refusal(&subscribe(&mut client, "h3", "notes.fails").await, "h3"), "not_allowed");
    assert_eq!(server.hub.channel_links("notes.yes", Some("k1")), 1);
    assert_eq!(server.hub.channel_links("notes.no", Some("k2")), 0);
    let alice = test_id("alice");
    let seen = |channel: &str, key: Option<&str>| FakeDecision {
        channel: channel.to_string(),
        key: key.map(str::to_string),
        rule: RuleUse::Subscribe,
        user: alice.clone(),
    };
    assert_eq!(channels.decisions(), vec![seen("notes.yes", Some("k1")), seen("notes.no", Some("k2")), seen("notes.fails", None)]);
}

#[tokio::test]
async fn chunsub_before_a_decision_ends_it() {
    let channels = channels();
    channels.define(channel("notes.slow", function_rule()));
    channels.define(channel("notes.quick", function_rule()));
    channels.answer("notes.slow", Ok(true));
    channels.answer("notes.quick", Ok(true));
    let gate = channels.gate("notes.slow");
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(chsub("g1", "notes.slow")).await;
    gate.wait_reached(1).await;
    // While the rule runs the id is live, and the connection serves other frames.
    assert_eq!(refusal(&subscribe(&mut client, "g1", "notes.feed").await, "g1"), "id_in_use");
    client.send(json!({"t": "chunsub", "id": "g1"})).await;
    client.expect_nothing_before_pong().await;
    gate.open();
    channels.wait_settled(1).await;
    assert_eq!(channels.completed(), 0, "the chunsub cancelled the run");
    // A later decision comes through the same way; no chready of g1 comes before it or before the pong.
    assert_eq!(subscribe(&mut client, "g2", "notes.quick").await, ready("g2"));
    client.expect_nothing_before_pong().await;
    assert_eq!(server.hub.channel_links("notes.slow", None), 0);
    // The twin: the id is free again, and with no chunsub the decision ends in chready.
    gate.release();
    assert_eq!(subscribe(&mut client, "g1", "notes.slow").await, ready("g1"));
}

/// The actor check of an impersonation connection runs before a `chsub` and a `chpub` as before a `sub`: an actor that may
/// no longer act gets `session_ended`, the frame does not run, and the connection closes with 4003. The twin has a marked
/// session whose actor is still valid.
#[tokio::test]
async fn an_impersonation_chsub_whose_actor_ended_is_refused() {
    let channels = channels();
    let server = serve(&channels).await;
    let alice = test_id("alice");
    let token = |session: &str| TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, session);
    let (good, gone, gone_pub) = (token("good"), token("gone"), token("gonepub"));
    for marked in [&good, &gone, &gone_pub] {
        server.authenticator.mark_session(marked);
    }
    let (mut twin, _) = Client::connect_with_token(server.port, &good).await;
    let (mut client, _) = Client::connect_with_token(server.port, &gone).await;
    let (mut publisher, _) = Client::connect_with_token(server.port, &gone_pub).await;
    server.authenticator.end_actor(&gone);
    server.authenticator.end_actor(&gone_pub);

    assert_eq!(refusal(&subscribe(&mut client, "h1", "notes.feed").await, "h1"), "session_ended");
    assert_eq!(client.next_or_close().await.err(), Some(Some(4003)), "the connection closes");
    assert_eq!(server.hub.channel_links("notes.feed", None), 0, "the refused chsub did not run");

    publisher.send(json!({"t": "chpub", "id": "h1", "data": 1})).await;
    assert_eq!(refusal(&publisher.next().await, "h1"), "session_ended");
    assert_eq!(publisher.next_or_close().await.err(), Some(Some(4003)), "the connection closes");

    assert_eq!(subscribe(&mut twin, "h1", "notes.feed").await, ready("h1"));
}

/// Plan ruling 16: the subscriptions of a connection end with its socket, also with no `chunsub`.
#[tokio::test]
async fn a_dropped_connection_leaves_the_table() {
    let channels = channels();
    let server = serve(&channels).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(subscribe(&mut alice, "h1", "notes.feed:k").await, ready("h1"));
    assert_eq!(subscribe(&mut bob, "h1", "notes.feed:k").await, ready("h1"));
    assert_eq!(server.hub.channel_links("notes.feed", Some("k")), 2);
    drop(alice);
    server.hub.until("the end of alice's task", |hub| hub.live_tasks() == 1).await;
    assert_eq!(server.hub.channel_links("notes.feed", Some("k")), 1, "bob's subscription stays");
}

/// Plan ruling K: an API token needs the scope `read` for a `chsub` and the scope `write` for a `chpub`; `chunsub` is
/// free. The twins: a token with the scope passes the scope check.
#[tokio::test]
async fn the_scopes_of_an_api_token_apply_to_channels() {
    let channels = channels();
    let server = serve(&channels).await;
    let alice = test_id("alice");
    let (mut write_only, _) = Client::connect_with_token(server.port, &TestAuthenticator::write_only_api_token(&alice, "w1")).await;
    let (mut read_only, _) = Client::connect_with_token(server.port, &TestAuthenticator::read_only_api_token(&alice, "r1")).await;

    assert_eq!(refusal(&subscribe(&mut write_only, "h1", "notes.feed").await, "h1"), "insufficient_scope");
    assert_eq!(server.hub.channel_links("notes.feed", None), 0, "the refused chsub did not run");
    write_only.send(json!({"t": "chunsub", "id": "h1"})).await;
    write_only.expect_nothing_before_pong().await;
    // The twin of chsub: a token with `read` subscribes.
    assert_eq!(subscribe(&mut read_only, "h1", "notes.feed").await, ready("h1"));
    assert_eq!(server.hub.channel_links("notes.feed", None), 1);

    read_only.send(json!({"t": "chpub", "id": "h1", "data": 1})).await;
    assert_eq!(refusal(&read_only.next().await, "h1"), "insufficient_scope");
    // The twin of chpub: a token with `write` passes the scope check (and meets the next check: it has no subscription).
    write_only.send(json!({"t": "chpub", "id": "h1", "data": 1})).await;
    assert_eq!(refusal(&write_only.next().await, "h1"), "not_subscribed");
}

/// A function rule that panics, in the call of `decide` or in its run, refuses with `not_allowed`, and the connection
/// lives. The twin: a rule that answers `true` on the same connection passes.
#[tokio::test]
async fn a_rule_that_panics_refuses() {
    let channels = channels();
    for name in ["notes.boom", "notes.later", "notes.quick"] {
        channels.define(channel(name, function_rule()));
    }
    channels.panic("notes.boom", FakePanic::AtCall);
    channels.panic("notes.later", FakePanic::InRun);
    channels.answer("notes.later", Ok(true));
    channels.answer("notes.quick", Ok(true));
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;

    client.send(chsub("h1", "notes.boom")).await;
    let answer = client.next_or_close().await;
    assert_eq!(answer.as_ref().map(|answer| refusal(answer, "h1")), Ok("not_allowed".to_string()), "{answer:?}");
    client.expect_nothing_before_pong().await;

    client.send(chsub("h2", "notes.later")).await;
    channels.wait_settled(1).await;
    // A decision that comes after the panicked run: the refusal of h2 comes first.
    client.send(chsub("h3", "notes.quick")).await;
    assert_eq!(refusal(&client.next().await, "h2"), "not_allowed");
    assert_eq!(client.next().await, ready("h3"));
    assert_eq!(server.hub.channel_links("notes.later", None), 0);
    assert_eq!(channels.decisions().len(), 3);
}

/// Plan ruling J: a `chsub` whose function rule runs counts toward `maxChannels`, so a client cannot start more rule runs
/// than the bound. The twin: a `chunsub` of a pending one frees its place.
#[tokio::test]
async fn pending_rules_count_toward_the_bound() {
    let channels = channels();
    channels.define(channel("notes.slow", function_rule()));
    channels.answer("notes.slow", Ok(true));
    let gate = channels.gate("notes.slow");
    let server = serve(&channels).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for n in 0..64 {
        client.send(chsub(&format!("g{n}"), &format!("notes.slow:{n}"))).await;
    }
    gate.wait_reached(64).await;
    assert_eq!(refusal(&subscribe(&mut client, "h1", "notes.feed").await, "h1"), "too_many_channels");
    assert_eq!(channels.decisions().len(), 64);
    client.send(json!({"t": "chunsub", "id": "g0"})).await;
    assert_eq!(subscribe(&mut client, "h1", "notes.feed").await, ready("h1"));
}

/// The time of the hub's clock in the delivery tests.
const AT: i64 = 1_797_465_600_000;

/// A channel that each signed-in user may subscribe to, with the `publish` rule `publish`.
fn talk(name: &str, publish: Option<ChannelRule>) -> ChannelDef {
    ChannelDef { publish, ..channel(name, ChannelRule::SignedIn) }
}

/// A test server whose hub reads `clock`, with `channels` as its channel service.
async fn serve_at(channels: &Arc<FakeChannels>, clock: &TestClock) -> TestServer {
    let server = start_with_clock(SCHEMA, clock.clone(), ferrobase_data::DEFAULT_TOMBSTONE_RETENTION).await;
    server.hub.attach_channels(channels.clone());
    server
}

fn chpub(id: &str, data: Value) -> Value {
    json!({"t": "chpub", "id": id, "data": data})
}

fn chmsg(id: &str, data: Value, from: Option<&str>, at: i64) -> Value {
    json!({"t": "chmsg", "id": id, "data": data, "from": from, "at": at})
}

/// Sends a `ping` and returns the frame before its `pong`: the answer of a frame that the server handled before the
/// `ping`. With no answer it returns the `pong`, so the caller's assertion fails at once and does not wait.
async fn answer_before_pong(client: &mut Client) -> Value {
    client.send(json!({"t": "ping"})).await;
    let answer = client.next().await;
    if answer != json!({"t": "pong"}) {
        assert_eq!(client.next().await, json!({"t": "pong"}), "one answer came before the pong");
    }
    answer
}

/// Connects `user` and subscribes `id` to `name`.
async fn subscriber(server: &TestServer, user: &str, id: &str, name: &str) -> Client {
    let mut client = Client::connect(server.port, &test_id(user)).await;
    assert_eq!(subscribe(&mut client, id, name).await, ready(id));
    client
}

/// Proves that no `chmsg` waits for the connection of `client` (final review, Important 3). It subscribes `probe` to
/// `notes.feed:<probe>` (a key that only this call uses), publishes one message there, and asserts that the next frame is
/// that message. A wrong message that the hub put in the queue of the connection before the probe comes first: the queue
/// keeps its order. The hub must have the `signedIn` channel `notes.feed`.
async fn no_chmsg_before_probe(server: &TestServer, client: &mut Client, probe: &str) {
    let answer = subscribe(client, probe, &format!("notes.feed:{probe}")).await;
    assert_eq!(answer, ready(probe), "a frame came before the chready of the probe");
    server.hub.publish("notes.feed", Some(probe), json!({ "probe": probe }), None, None);
    let frame = client.next().await;
    let seen = (frame["t"].as_str(), frame["id"].as_str(), &frame["data"]);
    assert_eq!(seen, (Some("chmsg"), Some(probe), &json!({ "probe": probe })), "a frame came before the probe: {frame}");
}

/// D1: a publish of server code reaches each subscription of the channel on each connection, with `from: null` and the
/// `at` of the hub's clock.
#[tokio::test]
async fn a_server_publish_reaches_each_subscriber() {
    let channels = channels();
    let clock = TestClock::at(AT);
    let server = serve_at(&channels, &clock).await;
    let mut clients = vec![
        subscriber(&server, "alice", "h1", "notes.feed").await,
        subscriber(&server, "alice", "h1", "notes.feed").await,
        subscriber(&server, "bob", "h1", "notes.feed").await,
    ];
    server.hub.publish("notes.feed", None, json!({"kind": "reset"}), None, None);
    for client in &mut clients {
        assert_eq!(client.next().await, chmsg("h1", json!({"kind": "reset"}), None, AT));
    }
    clock.advance(Duration::from_millis(5));
    server.hub.publish("notes.feed", None, json!(2), None, None);
    for (n, client) in clients.iter_mut().enumerate() {
        assert_eq!(client.next().await, chmsg("h1", json!(2), None, AT + 5));
        no_chmsg_before_probe(&server, client, &format!("p{n}")).await;
    }
}

/// D2 (spec 9.2 step 2): the subscription that published does not get its message; the other connections of the same
/// user do, and so does another subscription of the same connection to the same channel.
#[tokio::test]
async fn no_echo_to_the_publishing_subscription() {
    let channels = channels();
    channels.define(talk("notes.talk", Some(ChannelRule::SignedIn)));
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let alice = test_id("alice");
    let mut one = subscriber(&server, "alice", "h1", "notes.talk").await;
    let mut two = subscriber(&server, "alice", "h1", "notes.talk").await;
    let mut bob = subscriber(&server, "bob", "h1", "notes.talk").await;
    one.send(chpub("h1", json!("hi"))).await;
    assert_eq!(two.next().await, chmsg("h1", json!("hi"), Some(&alice), AT));
    assert_eq!(bob.next().await, chmsg("h1", json!("hi"), Some(&alice), AT));
    no_chmsg_before_probe(&server, &mut one, "p1").await;
    // The twin: a second subscription of connection one gets the next message of h1.
    assert_eq!(subscribe(&mut one, "h2", "notes.talk").await, ready("h2"));
    one.send(chpub("h1", json!("again"))).await;
    assert_eq!(one.next().await, chmsg("h2", json!("again"), Some(&alice), AT));
    assert_eq!(two.next().await, chmsg("h1", json!("again"), Some(&alice), AT));
    assert_eq!(bob.next().await, chmsg("h1", json!("again"), Some(&alice), AT));
    no_chmsg_before_probe(&server, &mut one, "p2").await;
}

/// D3: a message goes only to the subscriptions of its channel and key.
#[tokio::test]
async fn keys_do_not_mix() {
    let channels = channels();
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut a = subscriber(&server, "alice", "h1", "notes.feed:a").await;
    let mut none = subscriber(&server, "alice", "h1", "notes.feed").await;
    let mut b = subscriber(&server, "bob", "h1", "notes.feed:b").await;
    server.hub.publish("notes.feed", Some("b"), json!(1), None, None);
    assert_eq!(b.next().await, chmsg("h1", json!(1), None, AT));
    no_chmsg_before_probe(&server, &mut a, "pa").await;
    no_chmsg_before_probe(&server, &mut none, "pn").await;
    // The twin: a message of the key a reaches a.
    server.hub.publish("notes.feed", Some("a"), json!(2), None, None);
    assert_eq!(a.next().await, chmsg("h1", json!(2), None, AT));
    no_chmsg_before_probe(&server, &mut b, "pb").await;
}

/// A message in the queue of a subscription that ends before the connection sends it is dropped, also when a new
/// subscription of another key takes the same id in between: the message of the key a never reaches the key b.
///
/// The order is made by events: while a `sub` waits for a held permit, the connection is busy and queues the three
/// frames (the `pong` of a `ping` shows that it read them). When the permit comes, the connection handles the queued
/// frames one after the other with no turn of its `select!`, so its channel queue is taken only after the `chsub`.
#[tokio::test]
async fn an_ended_subscription_gets_no_queued_message() {
    let channels = channels();
    channels.define(talk("notes.talk", Some(ChannelRule::SignedIn)));
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut client = subscriber(&server, "alice", "h1", "notes.talk:a").await;
    assert_eq!(subscribe(&mut client, "h2", "notes.talk:a").await, ready("h2"));
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    for frame in [chpub("h2", json!("for a")), json!({"t": "chunsub", "id": "h1"}), chsub("h1", "notes.talk:b")] {
        client.send(frame).await;
    }
    // A busy connection answers a `ping` at once: the frames before it are in its queue.
    client.expect_nothing_before_pong().await;
    drop(permits);
    assert_eq!(client.next().await["t"], "snapshot");
    assert_eq!(client.next().await, ready("h1"));
    no_chmsg_before_probe(&server, &mut client, "p1").await;
    // The twin: a message of the key b reaches the new subscription.
    server.hub.publish("notes.talk", Some("b"), json!("for b"), None, None);
    assert_eq!(client.next().await, chmsg("h1", json!("for b"), None, AT));
}

/// Ends the sessions of `user` at the hub, as the auth service does at a revoke: the hub closes its connections.
fn revoke(server: &TestServer, user: &str) {
    Sockets::end_user(server.hub.as_ref(), &UserId::from(test_id(user)));
}

/// The turn close check (review of the CI fix for `hello_races_revoke`): a channel subscription stays in the hub's table
/// until the connection releases it, so a message can be in a turn when the user ends. Held step: the turn of a first
/// message waits at its close check; the user ends and a second message is published. The client gets no `chmsg`, only
/// the close 4003.
#[tokio::test]
async fn a_revoked_client_gets_no_channel_message() {
    let server = serve_at(&channels(), &TestClock::at(AT)).await;
    let mut client = subscriber(&server, "alice", "h1", "notes.feed").await;
    let gate = server.hub.hold_turn_sends().await;
    server.hub.publish("notes.feed", None, json!("before the end"), None, None);
    server.hub.until("the channel turn at the close check", |hub| hub.turns_at_send() == 1).await;
    revoke(&server, "alice");
    server.hub.publish("notes.feed", None, json!("after the end"), None, None);
    drop(gate);
    assert_eq!(client.close_code().await, Some(CLOSE_SESSION_ENDED));
}

/// The turn drains the channel queue before its close check, so a message published after the check cannot join the
/// frames of a turn that is checked already. Held step: the turn of a `callResult` waits at its close check; a message
/// is published and the user ends. The client gets no `callResult` and no `chmsg`, only the close 4003 (fail closed).
#[tokio::test]
async fn a_call_turn_after_a_revoke_sends_no_result_and_no_channel_message() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, CallAnswer::of(Ok(json!(1)), None));
    let call_gate = calls.gate("notes.add");
    let server = serve_at(&channels(), &TestClock::at(AT)).await;
    server.hub.attach_calls(calls.clone());
    let mut client = subscriber(&server, "alice", "h1", "notes.feed").await;
    client.send(json!({"t": "call", "id": "c1", "name": "notes.add", "args": {}})).await;
    call_gate.wait_reached(1).await;
    // The turn of the `call` frame is over: the `ping` after it gets its `pong`.
    client.expect_nothing_before_pong().await;
    let gate = server.hub.hold_turn_sends().await;
    call_gate.open();
    server.hub.until("the call turn at the close check", |hub| hub.turns_at_send() == 1).await;
    server.hub.publish("notes.feed", None, json!("after the drain"), None, None);
    revoke(&server, "alice");
    drop(gate);
    assert_eq!(client.close_code().await, Some(CLOSE_SESSION_ENDED));
}

/// A commit that reaches a connection whose user then ends: its `change` and `commit` frames do not go out (fail closed).
/// Held step: the turn of the commit waits at its close check while the user ends.
#[tokio::test]
async fn a_commit_turn_after_a_revoke_sends_no_commit_frame() {
    let server = serve_at(&channels(), &TestClock::at(AT)).await;
    let mut client = subscriber(&server, "alice", "h1", "notes.feed").await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(client.next().await["t"], "snapshot");
    let gate = server.hub.hold_turn_sends().await;
    server.write_as(&test_user(test_id("alice"), "member"), insert("n1", "alice")).expect("the write");
    server.hub.until("the commit turn at the close check", |hub| hub.turns_at_send() == 1).await;
    revoke(&server, "alice");
    drop(gate);
    assert_eq!(client.close_code().await, Some(CLOSE_SESSION_ENDED));
}

/// The queued-item close check: a client frame that waited in the queue of a busy connection is not handled after a
/// revoke. Held step: the `sub` that keeps the connection busy ends and its `snapshot` goes out; the task takes the
/// queued `write` and waits at its close check; the user ends. The client gets the close 4003, and the write never ran:
/// the table has no row.
#[tokio::test]
async fn a_queued_frame_is_not_handled_after_a_revoke() {
    let server = serve_at(&channels(), &TestClock::at(AT)).await;
    let mut client = subscriber(&server, "alice", "h1", "notes.feed").await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    client.send(json!({"t": "write", "id": "w1", "key": fresh_key(), "ops": insert("n1", "alice")})).await;
    // A busy connection answers a `ping` at once: the `write` is in its queue.
    client.expect_nothing_before_pong().await;
    let gate = server.hub.hold_frame_handles().await;
    drop(permits);
    server.hub.until("the queued frame at the gate", |hub| hub.frames_at_handle() == 1).await;
    revoke(&server, "alice");
    drop(gate);
    assert_eq!(client.next().await["t"], "snapshot");
    assert_eq!(client.close_code().await, Some(CLOSE_SESSION_ENDED));
    let rows = server.rows_of(&test_user(test_id("alice"), "member"), "notes/notes", &Value::Null).expect("the rows");
    assert!(rows.is_empty(), "the queued write ran after the revoke: {rows:?}");
}

/// P1: a channel with no `publish` rule refuses each `chpub`. The twin: a channel with one passes.
#[tokio::test]
async fn no_publish_rule_is_not_allowed() {
    let channels = channels();
    channels.define(talk("notes.talk", Some(ChannelRule::SignedIn)));
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = subscriber(&server, "alice", "h1", "notes.feed").await;
    assert_eq!(subscribe(&mut alice, "h2", "notes.talk").await, ready("h2"));
    let mut bob = subscriber(&server, "bob", "h1", "notes.feed").await;
    assert_eq!(subscribe(&mut bob, "h2", "notes.talk").await, ready("h2"));
    alice.send(chpub("h1", json!("no"))).await;
    alice.send(chpub("h2", json!("yes"))).await;
    // No message of h1 came before the twin's.
    assert_eq!(bob.next().await, chmsg("h2", json!("yes"), Some(&test_id("alice")), AT));
    assert_eq!(refusal(&alice.next().await, "h1"), "not_allowed");
    alice.expect_nothing_before_pong().await;
    bob.expect_nothing_before_pong().await;
}

/// P2 (spec 9.1, B5): `publishPerSecond` 2 gives a burst of 4; the fifth is `rate_limited`; one second of the hub's clock
/// gives two more.
#[tokio::test]
async fn the_publish_rate() {
    let channels = channels();
    channels.define(ChannelDef { publish_per_second: Some(2), ..talk("notes.talk", Some(ChannelRule::SignedIn)) });
    let clock = TestClock::at(AT);
    let server = serve_at(&channels, &clock).await;
    let alice_id = test_id("alice");
    let mut alice = subscriber(&server, "alice", "h1", "notes.talk").await;
    let mut bob = subscriber(&server, "bob", "h1", "notes.talk").await;
    for n in 1..=5 {
        alice.send(chpub("h1", json!(n))).await;
    }
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h1"), "rate_limited");
    for n in 1..=4 {
        assert_eq!(bob.next().await, chmsg("h1", json!(n), Some(&alice_id), AT));
    }
    no_chmsg_before_probe(&server, &mut bob, "p1").await;
    clock.advance(Duration::from_secs(1));
    for n in 6..=8 {
        alice.send(chpub("h1", json!(n))).await;
    }
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h1"), "rate_limited");
    for n in 6..=7 {
        assert_eq!(bob.next().await, chmsg("h1", json!(n), Some(&alice_id), AT + 1000));
    }
    no_chmsg_before_probe(&server, &mut bob, "p2").await;
}

/// P3: `maxBytes` bounds the JSON text of `data`: 101 bytes are refused, 100 pass.
#[tokio::test]
async fn message_too_large() {
    let channels = channels();
    channels.define(ChannelDef { max_bytes: Some(100), ..talk("notes.talk", Some(ChannelRule::SignedIn)) });
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = subscriber(&server, "alice", "h1", "notes.talk").await;
    let mut bob = subscriber(&server, "bob", "h1", "notes.talk").await;
    let (large, largest) = (json!("x".repeat(99)), json!("x".repeat(98)));
    assert_eq!((large.to_string().len(), largest.to_string().len()), (101, 100));
    alice.send(chpub("h1", large)).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h1"), "message_too_large");
    alice.send(chpub("h1", largest.clone())).await;
    assert_eq!(bob.next().await, chmsg("h1", largest, Some(&test_id("alice")), AT));
    alice.expect_nothing_before_pong().await;
}

/// P4 (spec 9.2 step 3): the server stamps `from` with the user of the connection; a `from` in `data` is only data.
#[tokio::test]
async fn from_is_stamped() {
    let channels = channels();
    channels.define(talk("notes.talk", Some(ChannelRule::SignedIn)));
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = subscriber(&server, "alice", "h1", "notes.talk").await;
    let mut bob = subscriber(&server, "bob", "h1", "notes.talk").await;
    alice.send(chpub("h1", json!({"from": test_id("bob")}))).await;
    let message = bob.next().await;
    assert_eq!(message, chmsg("h1", json!({"from": test_id("bob")}), Some(&test_id("alice")), AT));
    assert_eq!(message["data"]["from"], test_id("bob"));
}

/// P5: a `chpub` needs a live channel subscription of its id: not an unknown id, not one that a `chunsub` ended, not one
/// whose `subscribe` rule runs, and not the id of a `sub`. The twin: a live one passes.
#[tokio::test]
async fn not_subscribed() {
    let channels = channels();
    channels.define(talk("notes.talk", Some(ChannelRule::SignedIn)));
    channels.define(ChannelDef { publish: Some(ChannelRule::SignedIn), ..channel("notes.slow", function_rule()) });
    channels.answer("notes.slow", Ok(true));
    let gate = channels.gate("notes.slow");
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = subscriber(&server, "bob", "h9", "notes.talk").await;
    alice.send(chpub("h1", json!(1))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h1"), "not_subscribed");
    assert_eq!(subscribe(&mut alice, "h1", "notes.talk").await, ready("h1"));
    alice.send(json!({"t": "chunsub", "id": "h1"})).await;
    alice.send(chpub("h1", json!(2))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h1"), "not_subscribed");
    alice.send(chsub("g1", "notes.slow")).await;
    gate.wait_reached(1).await;
    alice.send(chpub("g1", json!(3))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "g1"), "not_subscribed");
    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(alice.answer_of("s1").await["t"], "snapshot");
    alice.send(chpub("s1", json!(4))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "s1"), "not_subscribed");
    no_chmsg_before_probe(&server, &mut bob, "p1").await;
    // The twin.
    assert_eq!(subscribe(&mut alice, "h2", "notes.talk").await, ready("h2"));
    alice.send(chpub("h2", json!(5))).await;
    assert_eq!(bob.next().await, chmsg("h9", json!(5), Some(&test_id("alice")), AT));
    gate.open();
}

/// P6 (plan ruling 13): a `publish` function rule runs once, at the first `chpub`; the later `chpub` frames wait behind it
/// in order, and go out in order when it passes. Later frames need no new decision.
#[tokio::test]
async fn a_publish_function_rule_keeps_order() {
    let channels = channels();
    channels.define(talk("notes.ask", Some(function_rule())));
    channels.answer("notes.ask", Ok(true));
    let gate = channels.gate("notes.ask");
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let alice_id = test_id("alice");
    let mut alice = subscriber(&server, "alice", "h1", "notes.ask").await;
    let mut bob = subscriber(&server, "bob", "h1", "notes.ask").await;
    for n in 1..=3 {
        alice.send(chpub("h1", json!(n))).await;
    }
    gate.wait_reached(1).await;
    alice.expect_nothing_before_pong().await;
    no_chmsg_before_probe(&server, &mut bob, "p1").await;
    gate.open();
    for n in 1..=3 {
        assert_eq!(bob.next().await, chmsg("h1", json!(n), Some(&alice_id), AT));
    }
    alice.send(chpub("h1", json!(4))).await;
    assert_eq!(bob.next().await, chmsg("h1", json!(4), Some(&alice_id), AT));
    let decision = FakeDecision { channel: "notes.ask".into(), key: None, rule: RuleUse::Publish, user: alice_id.clone() };
    assert_eq!(channels.decisions(), vec![decision]);
}

/// A revoke that returns while the decision of a `publish` function rule waits to be handled: the `chpub` that waited for
/// the decision is discarded (no `chmsg` reaches another subscriber), and the connection closes with the hub's 4003. The
/// twin is `a_publish_function_rule_keeps_order`.
#[tokio::test]
async fn a_revoke_discards_the_publishes_that_wait_for_a_rule() {
    let channels = channels();
    channels.define(talk("notes.ask", Some(function_rule())));
    channels.answer("notes.ask", Ok(true));
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = subscriber(&server, "alice", "h1", "notes.ask").await;
    let mut bob = subscriber(&server, "bob", "h1", "notes.ask").await;
    let decisions = server.hub.hold_rule_decisions().await;
    alice.send(chpub("h1", json!(1))).await;
    server.hub.until("the decision at the gate", |hub| hub.rule_decisions_at_handle() == 1).await;
    Sockets::end_user(server.hub.as_ref(), &UserId::from(test_id("alice")));
    drop(decisions);
    assert_eq!(alice.read_close().await.map(|(code, _)| code), Some(CLOSE_SESSION_ENDED), "the close of alice");
    no_chmsg_before_probe(&server, &mut bob, "p1").await;
}

/// The wait list of a `publish` function rule holds at most two times the publish rate, also when the bucket fills again
/// while the rule runs: then the `chpub` is `rate_limited`. The twin: a frame that fits waits and goes out.
#[tokio::test]
async fn the_wait_list_of_a_publish_rule_is_bounded() {
    let channels = channels();
    channels.define(ChannelDef { publish_per_second: Some(2), ..talk("notes.ask", Some(function_rule())) });
    channels.answer("notes.ask", Ok(true));
    let gate = channels.gate("notes.ask");
    let clock = TestClock::at(AT);
    let server = serve_at(&channels, &clock).await;
    let alice_id = test_id("alice");
    let mut alice = subscriber(&server, "alice", "h1", "notes.ask").await;
    let mut bob = subscriber(&server, "bob", "h1", "notes.ask").await;
    for n in 1..=3 {
        alice.send(chpub("h1", json!(n))).await;
    }
    gate.wait_reached(1).await;
    // One second gives the bucket two tokens: the fourth fits the list (4 = 2 x 2), the fifth does not.
    clock.advance(Duration::from_secs(1));
    alice.send(chpub("h1", json!(4))).await;
    alice.expect_nothing_before_pong().await;
    alice.send(chpub("h1", json!(5))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h1"), "rate_limited");
    gate.open();
    // They go out at the decision, after the second of the clock.
    for n in 1..=4 {
        assert_eq!(bob.next().await, chmsg("h1", json!(n), Some(&alice_id), AT + 1000));
    }
    no_chmsg_before_probe(&server, &mut bob, "p1").await;
}

/// A `publish` function rule that refuses (`false` or an error) refuses the `chpub` frames that waited for it and each
/// later one, with no new decision; no message goes out. The twin of P6.
#[tokio::test]
async fn a_refused_publish_rule_holds() {
    let channels = channels();
    channels.define(talk("notes.no", Some(function_rule())));
    channels.define(talk("notes.fails", Some(function_rule())));
    channels.answer("notes.no", Ok(false));
    channels.answer("notes.fails", Err(ErrorBody::new("rejected", "the rule threw".into())));
    let gate = channels.gate("notes.no");
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = subscriber(&server, "alice", "h1", "notes.no").await;
    assert_eq!(subscribe(&mut alice, "h2", "notes.fails").await, ready("h2"));
    let mut bob = subscriber(&server, "bob", "h1", "notes.no").await;
    assert_eq!(subscribe(&mut bob, "h2", "notes.fails").await, ready("h2"));
    alice.send(chpub("h1", json!(1))).await;
    alice.send(chpub("h1", json!(2))).await;
    gate.wait_reached(1).await;
    gate.open();
    channels.wait_settled(1).await;
    // A server message after the decision: the connection takes the decision before its queue (plan ruling 9 puts the
    // queue last), so the refusals come before this message, also when they do not come at all.
    server.hub.publish("notes.no", None, json!("marker"), None, None);
    assert_eq!(refusal(&alice.next().await, "h1"), "not_allowed");
    assert_eq!(refusal(&alice.next().await, "h1"), "not_allowed");
    assert_eq!(alice.next().await, chmsg("h1", json!("marker"), None, AT));
    assert_eq!(bob.next().await, chmsg("h1", json!("marker"), None, AT), "no message of alice came before it");
    // After the decision, a refusal needs no run: it comes before the pong.
    alice.send(chpub("h1", json!(3))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h1"), "not_allowed");
    alice.send(chpub("h2", json!(4))).await;
    assert_eq!(refusal(&alice.next().await, "h2"), "not_allowed");
    alice.send(chpub("h2", json!(5))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h2"), "not_allowed");
    no_chmsg_before_probe(&server, &mut bob, "p1").await;
    assert_eq!(channels.decisions().len(), 2, "one decision for each subscription");
}

/// A `publish` row rule checks the row of the subscription's key at each `chpub`; a key that is not a row id refuses.
#[tokio::test]
async fn a_publish_row_rule_checks_the_row() {
    let channels = channels();
    channels.define(talk("notes.mark", Some(row_rule(RowCan::Update))));
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    server.write_full(insert("n1", "alice")).unwrap();
    server.write_full(insert("n2", "bob")).unwrap();
    let (own, other) = (format!("notes.mark:{}", test_id("n1")), format!("notes.mark:{}", test_id("n2")));
    let mut alice = subscriber(&server, "alice", "h1", &own).await;
    assert_eq!(subscribe(&mut alice, "h2", &other).await, ready("h2"));
    assert_eq!(subscribe(&mut alice, "h3", "notes.mark:abc").await, ready("h3"));
    let mut bob = subscriber(&server, "bob", "h1", &own).await;
    assert_eq!(subscribe(&mut bob, "h2", &other).await, ready("h2"));
    alice.send(chpub("h2", json!("no"))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h2"), "not_allowed");
    alice.send(chpub("h3", json!("no"))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h3"), "not_allowed");
    // The twin: her own note passes, and no message of h2 came before it.
    alice.send(chpub("h1", json!("yes"))).await;
    assert_eq!(bob.next().await, chmsg("h1", json!("yes"), Some(&test_id("alice")), AT));
}

/// Q1 (plan ruling 8, spec 9.3): a full queue drops its oldest messages; one `chgap` with the count comes before the next
/// `chmsg`. Then the count is 0.
#[tokio::test]
async fn a_full_queue_drops_the_oldest_and_sends_chgap() {
    let channels = channels();
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut reader = subscriber(&server, "alice", "h1", "notes.feed").await;
    // The test runs on one thread: the connection takes no message from its queue until the test waits.
    for n in 0..300 {
        server.hub.publish("notes.feed", None, json!(n), None, None);
    }
    assert_eq!(reader.next().await, json!({"t": "chgap", "id": "h1", "dropped": 44}));
    for n in 44..300 {
        assert_eq!(reader.next().await, chmsg("h1", json!(n), None, AT));
    }
    reader.expect_nothing_before_pong().await;
    server.hub.publish("notes.feed", None, json!("next"), None, None);
    assert_eq!(reader.next().await, chmsg("h1", json!("next"), None, AT));
}

/// Q2 (plan ruling 9, spec 9.3): the channel queue does not slow the commit feed: the `commit` of a write during 300
/// publishes comes before the channel frames, and the socket stays open.
#[tokio::test]
async fn the_commit_feed_is_not_slowed() {
    let channels = channels();
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut reader = Client::connect(server.port, &test_id("alice")).await;
    reader.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(reader.answer_of("s1").await["t"], "snapshot");
    assert_eq!(subscribe(&mut reader, "h1", "notes.feed").await, ready("h1"));
    for n in 0..150 {
        server.hub.publish("notes.feed", None, json!(n), None, None);
    }
    let seq = server.write_full(insert("n1", "alice")).unwrap();
    for n in 150..300 {
        server.hub.publish("notes.feed", None, json!(n), None, None);
    }
    let mut frames: Vec<Value> = Vec::new();
    while frames.iter().filter(|frame| frame["t"] == "chmsg").count() < 256 {
        frames.push(reader.next().await);
    }
    let commit = frames.iter().position(|frame| *frame == json!({"t": "commit", "seq": seq}));
    let gap = frames.iter().position(|frame| *frame == json!({"t": "chgap", "id": "h1", "dropped": 44}));
    assert!(commit.is_some() && gap.is_some(), "{frames:?}");
    assert!(commit < gap, "the commit comes first");
    let messages: Vec<Value> = frames.iter().filter(|frame| frame["t"] == "chmsg").map(|frame| frame["data"].clone()).collect();
    assert_eq!(messages, (44..300).map(|n| json!(n)).collect::<Vec<_>>());
    reader.expect_nothing_before_pong().await;
}

/// `boards`: a user reads a board when a `members` row gives it to them, and updates it when an `editors` row does.
/// `logs` is read by no rule of `boards`.
const BOARDS: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "boards": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "board": { "_field": "id" }, "user": { "_user": "id" } } } },
                "create": {},
                "update": { "_exists": { "_collection": "editors", "_on": { "board": { "_field": "id" }, "user": { "_user": "id" } } } },
                "delete": null
            }
        },
        "members": {
            "fields": { "board": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "editors": {
            "fields": { "board": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "logs": {
            "fields": { "text": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

/// A service with the channels of `channels()` and `boards.live` (a row rule of `read` on `boards`) and `boards.edit` (a
/// row rule of `update` on `boards`).
fn board_channels() -> Arc<FakeChannels> {
    let channels = channels();
    let boards = CollectionName::parse("notes/boards").unwrap();
    channels.define(channel("boards.live", ChannelRule::Row { collection: boards.clone(), operation: RowCan::Read }));
    channels.define(channel("boards.edit", ChannelRule::Row { collection: boards, operation: RowCan::Update }));
    channels
}

/// A test server of the schema `BOARDS` whose hub reads `clock`, with `channels` as its channel service.
async fn serve_boards(channels: &Arc<FakeChannels>, clock: &TestClock) -> TestServer {
    let server = start_with_clock(BOARDS, clock.clone(), ferrobase_data::DEFAULT_TOMBSTONE_RETENTION).await;
    server.hub.attach_channels(channels.clone());
    server
}

/// The insert of the row `name` of `collection` (of `BOARDS`) that gives the board `board` to the user `user`.
fn grant(collection: &str, name: &str, board: &str, user: &str) -> Value {
    json!({"op": "insert", "collection": collection, "row": {"id": test_id(name), "board": test_id(board), "user": test_id(user)}})
}

fn board(name: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/boards", "row": {"id": test_id(name), "title": name}}])
}

fn give_to_bob(note: &str) -> Value {
    json!([{"op": "update", "collection": "notes/notes", "id": note, "set": {"owner": test_id("bob")}}])
}

/// Reads the frames up to the `commit` frame of `seq` and returns them (the `commit` frame is the last one). No channel
/// frame comes before it.
async fn through_commit(client: &mut Client, seq: u64) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = client.next().await;
        let done = frame == json!({"t": "commit", "seq": seq});
        let channel_frame = matches!(frame["t"].as_str(), Some("chready" | "chmsg" | "chgap" | "chclosed"));
        assert!(!channel_frame, "a channel frame came before the commit: {frame}");
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

/// The code of the `chclosed` of `id` that came with the frames of a commit that the client read, after a check of the
/// frame: it is the frame before the `pong` of a `ping` (so a missing `chclosed` fails on the assertion at once).
async fn closed_before_pong(client: &mut Client, id: &str) -> String {
    closed(&answer_before_pong(client).await, id)
}

/// The code of a `chclosed` of `id`, after a check of the frame.
fn closed(frame: &Value, id: &str) -> String {
    assert_eq!((frame["t"].as_str(), frame["id"].as_str()), (Some("chclosed"), Some(id)), "{frame}");
    assert!(frame["message"].as_str().is_some_and(|message| !message.is_empty()), "{frame}");
    frame["code"].as_str().unwrap_or_default().to_string()
}

/// W1 (plan ruling 10, spec 9.2 step 5): a write that takes the note from alice closes her row-rule subscription with
/// `not_allowed`, after the frames of the commit. A later publish does not reach her; a new subscription of bob gets it.
/// A `signedIn` subscription of the same connection stays.
#[tokio::test]
async fn a_lost_right_closes_the_subscription() {
    let channels = channels();
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    server.write_full(insert("n1", "alice")).unwrap();
    let note = test_id("n1");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(alice.answer_of("s1").await["t"], "snapshot");
    assert_eq!(subscribe(&mut alice, "h1", &format!("notes.rows:{note}")).await, ready("h1"));
    assert_eq!(subscribe(&mut alice, "h2", "notes.feed").await, ready("h2"));
    let seq = server.write_full(give_to_bob(&note)).unwrap();
    let frames = through_commit(&mut alice, seq).await;
    assert!(frames.iter().any(|frame| frame["t"] == "change" && frame["sub"] == "s1"), "{frames:?}");
    assert_eq!(closed_before_pong(&mut alice, "h1").await, "not_allowed");
    assert_eq!(server.hub.channel_links("notes.rows", Some(&note)), 0, "the closed subscription left the table");
    let mut bob = subscriber(&server, "bob", "h1", &format!("notes.rows:{note}")).await;
    server.hub.publish("notes.rows", Some(&note), json!("after"), None, None);
    assert_eq!(bob.next().await, chmsg("h1", json!("after"), None, AT));
    // The twin, which is also the probe: the `signedIn` subscription of alice is not closed and gets its messages, and its
    // message is her next frame, so the message of `notes.rows` did not come before it through the same queue.
    server.hub.publish("notes.feed", None, json!("feed"), None, None);
    assert_eq!(alice.next().await, chmsg("h2", json!("feed"), None, AT));
}

/// W2: a deleted row closes the subscription with `not_found`; a row that is still there but that the user cannot read is
/// `not_allowed` (W1).
#[tokio::test]
async fn a_deleted_row_is_not_found() {
    let channels = channels();
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    server.write_full(insert("n1", "alice")).unwrap();
    server.write_full(insert("n2", "alice")).unwrap();
    let (gone, kept) = (test_id("n1"), test_id("n2"));
    let mut alice = subscriber(&server, "alice", "h1", &format!("notes.rows:{gone}")).await;
    assert_eq!(subscribe(&mut alice, "h2", &format!("notes.rows:{kept}")).await, ready("h2"));
    let seq = server.write_full(json!([{"op": "delete", "collection": "notes/notes", "id": gone}])).unwrap();
    through_commit(&mut alice, seq).await;
    assert_eq!(closed_before_pong(&mut alice, "h1").await, "not_found");
    // The twin: the note that is still there was checked again and passed.
    server.hub.publish("notes.rows", Some(&kept), json!("kept"), None, None);
    assert_eq!(alice.next().await, chmsg("h2", json!("kept"), None, AT));
}

/// W3: a commit of a collection that the rule does not read closes nothing, and the subscription still gets a publish.
#[tokio::test]
async fn an_unrelated_commit_does_not_close() {
    let channels = board_channels();
    let server = serve_boards(&channels, &TestClock::at(AT)).await;
    let id = test_id("b1");
    server.write_full(board("b1")).unwrap();
    server.write_full(json!([grant("notes/members", "m1", "b1", "alice")])).unwrap();
    let mut alice = subscriber(&server, "alice", "h1", &format!("boards.live:{id}")).await;
    let seq = server.write_full(json!([{"op": "insert", "collection": "notes/logs", "row": {"id": test_id("l1"), "text": "x"}}])).unwrap();
    through_commit(&mut alice, seq).await;
    alice.expect_nothing_before_pong().await;
    server.hub.publish("boards.live", Some(&id), json!("still"), None, None);
    assert_eq!(alice.next().await, chmsg("h1", json!("still"), None, AT));
}

/// W4 (fact B2): a connection with no query subscription gets each commit, so a write that takes the right closes its
/// channel subscription.
#[tokio::test]
async fn a_channel_only_connection_sees_a_rule_change() {
    let channels = channels();
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    server.write_full(insert("n1", "alice")).unwrap();
    let note = test_id("n1");
    let mut alice = subscriber(&server, "alice", "h1", &format!("notes.rows:{note}")).await;
    let seq = server.write_full(give_to_bob(&note)).unwrap();
    assert_eq!(through_commit(&mut alice, seq).await, vec![json!({"t": "commit", "seq": seq})]);
    assert_eq!(closed_before_pong(&mut alice, "h1").await, "not_allowed");
}

/// W5: the read rule of `boards` reads `members`; a change of `members` alone checks the rule again. The first change
/// (a member row of bob) keeps alice's right; the second (her own row is deleted) takes it.
#[tokio::test]
async fn an_affected_collection_rechecks() {
    let channels = board_channels();
    let server = serve_boards(&channels, &TestClock::at(AT)).await;
    let id = test_id("b1");
    server.write_full(board("b1")).unwrap();
    server.write_full(json!([grant("notes/members", "m1", "b1", "alice")])).unwrap();
    let mut alice = subscriber(&server, "alice", "h1", &format!("boards.live:{id}")).await;
    let seq = server.write_full(json!([grant("notes/members", "m2", "b1", "bob")])).unwrap();
    through_commit(&mut alice, seq).await;
    alice.expect_nothing_before_pong().await;
    let seq = server.write_full(json!([{"op": "delete", "collection": "notes/members", "id": test_id("m1")}])).unwrap();
    through_commit(&mut alice, seq).await;
    assert_eq!(closed_before_pong(&mut alice, "h1").await, "not_allowed");
    server.hub.publish("boards.live", Some(&id), json!("after"), None, None);
    no_chmsg_before_probe(&server, &mut alice, "p1").await;
}

/// The update rule of `boards` reads `editors`, which its read rule does not read: a change of `editors` checks a rule of
/// `can: 'update'` again, and the rule of `can: 'read'` of the same board stays.
#[tokio::test]
async fn an_update_rule_rechecks_the_collections_that_it_reads() {
    let channels = board_channels();
    let server = serve_boards(&channels, &TestClock::at(AT)).await;
    let id = test_id("b1");
    server.write_full(board("b1")).unwrap();
    server.write_full(json!([grant("notes/members", "m1", "b1", "alice"), grant("notes/editors", "e1", "b1", "alice")])).unwrap();
    let mut alice = subscriber(&server, "alice", "h1", &format!("boards.edit:{id}")).await;
    assert_eq!(subscribe(&mut alice, "h2", &format!("boards.live:{id}")).await, ready("h2"));
    let seq = server.write_full(json!([{"op": "delete", "collection": "notes/editors", "id": test_id("e1")}])).unwrap();
    through_commit(&mut alice, seq).await;
    assert_eq!(closed_before_pong(&mut alice, "h1").await, "not_allowed");
    server.hub.publish("boards.live", Some(&id), json!("read"), None, None);
    assert_eq!(alice.next().await, chmsg("h2", json!("read"), None, AT));
}

/// A message that a publish put in the queue after a commit that takes the right never reaches the client: it waits while
/// the commit waits, and the recheck of the commit ends its subscription before the queue is taken.
///
/// The order is made by events: a held sub permit keeps the connection busy, so the commit waits in its queue (the commit
/// arm of `serve` comes before the channel arm), and the publish after it waits in the channel queue. When the permit
/// comes, the connection sends the snapshot, then handles the queued commit.
#[tokio::test]
async fn a_message_after_a_lost_right_waits_for_the_recheck() {
    let channels = channels();
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    server.write_full(insert("n1", "alice")).unwrap();
    server.write_full(insert("n2", "alice")).unwrap();
    let (note, kept) = (test_id("n1"), test_id("n2"));
    let mut alice = subscriber(&server, "alice", "h1", &format!("notes.rows:{note}")).await;
    assert_eq!(subscribe(&mut alice, "h2", &format!("notes.rows:{kept}")).await, ready("h2"));
    let permits = server.hub.hold_sub_permits().await;
    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    // A busy connection answers a `ping` at once: the `sub` waits for its permit.
    alice.expect_nothing_before_pong().await;
    let seq = server.write_full(give_to_bob(&note)).unwrap();
    server.hub.publish("notes.rows", Some(&note), json!("after the commit"), None, None);
    // The twin: a subscription that keeps its right gets the message published while the commit waits.
    server.hub.publish("notes.rows", Some(&kept), json!("kept"), None, None);
    drop(permits);
    let frames = through_commit(&mut alice, seq).await;
    assert_eq!(frames[0]["t"], "snapshot", "{frames:?}");
    assert_eq!(closed(&alice.next().await, "h1"), "not_allowed");
    assert_eq!(alice.next().await, chmsg("h2", json!("kept"), None, AT));
    alice.expect_nothing_before_pong().await;
}

/// The twin of the test above for a commit that waits for a feed permit: alice's queried subscription of `boards` (its
/// read rule reads `members`) needs a feed query for a change of `members`, and the test holds every feed permit. A
/// message published after the commit waits while the commit waits, and the recheck of the commit ends the subscription
/// of the board that alice lost before the queue is taken.
///
/// The order is made by events: the commit arm of `serve` comes before the channel arm, so the connection takes the
/// commit (and waits for its permit) before it sees the queue; the `pong` shows that nothing went out meanwhile.
#[tokio::test]
async fn a_message_after_a_lost_right_waits_for_a_feed_permit() {
    let channels = board_channels();
    let server = serve_boards(&channels, &TestClock::at(AT)).await;
    let (lost, kept) = (test_id("b1"), test_id("b2"));
    server.write_full(board("b1")).unwrap();
    server.write_full(board("b2")).unwrap();
    server.write_full(json!([grant("notes/members", "m1", "b1", "alice"), grant("notes/members", "m2", "b2", "alice")])).unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/boards", "where": null})).await;
    assert_eq!(alice.answer_of("s1").await["t"], "snapshot");
    assert_eq!(subscribe(&mut alice, "h1", &format!("boards.live:{lost}")).await, ready("h1"));
    assert_eq!(subscribe(&mut alice, "h2", &format!("boards.live:{kept}")).await, ready("h2"));
    let permits = server.hub.hold_feed_permits().await;
    let seq = server.write_full(json!([{"op": "delete", "collection": "notes/members", "id": test_id("m1")}])).unwrap();
    server.hub.publish("boards.live", Some(&lost), json!("after the commit"), None, None);
    server.hub.publish("boards.live", Some(&kept), json!("kept"), None, None);
    alice.expect_nothing_before_pong().await;
    drop(permits);
    let frames = through_commit(&mut alice, seq).await;
    assert!(frames.iter().any(|frame| frame["t"] == "change" && frame["sub"] == "s1"), "{frames:?}");
    assert_eq!(closed(&alice.next().await, "h1"), "not_allowed");
    assert_eq!(alice.next().await, chmsg("h2", json!("kept"), None, AT));
    alice.expect_nothing_before_pong().await;
}

/// Server code whose guard holds each write: it tells `reached`, then waits for `release`. The guard runs in the write of
/// the connection, so the connection's task does not turn its `select!` while the guard waits.
struct HeldGuard {
    reached: tokio::sync::mpsc::UnboundedSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

/// The session of a `HeldGuard` write: no hook.
struct EmptySession(ferrobase_data::HookTable);

impl ferrobase_data::HookSession for EmptySession {
    fn table(&self) -> &ferrobase_data::HookTable {
        &self.0
    }

    fn call(
        &mut self,
        _call: ferrobase_data::HookCall,
        _tx: &mut dyn ferrobase_data::TxServer,
        _deadline: ferrobase_data::HookDeadline,
    ) -> ferrobase_data::HookOutcome {
        ferrobase_data::HookOutcome { reply: Ok(ferrobase_data::HookReply::Done), cpu: std::time::Duration::ZERO }
    }
}

impl ferrobase_data::ServerCode for HeldGuard {
    fn session(&self, _ops: &[ferrobase_data::Op]) -> Result<Option<Box<dyn ferrobase_data::HookSession>>, ferrobase_data::Busy> {
        Ok(Some(Box::new(EmptySession(ferrobase_data::HookTable::default()))))
    }

    fn guard(
        &self,
        _session: &mut dyn ferrobase_data::HookSession,
        _user: &ferrobase_data::User,
        _origin: &ferrobase_data::Origin,
        _ops: &[ferrobase_data::Op],
        _old: &[Option<ferrobase_data::Row>],
    ) -> Result<(), ferrobase_data::WriteError> {
        let _ = self.reached.send(());
        // A dropped sender (the end of the test) releases the write too.
        let _ = self.release.lock().unwrap_or_else(std::sync::PoisonError::into_inner).recv();
        Ok(())
    }
}

/// The ping goes before the channel queue (final review, Important 2): on a busy channel the queue can be ready at each
/// turn of `serve`, and a silent client that gets no ping sends no pong, so the idle time closes it. Here both are ready
/// at the same turn, and the ping comes first. With the queue arm before the ping arm, the `chmsg` comes first.
///
/// The order is made by events. The guard of alice's write holds her connection's task. While it waits, the hub puts a
/// message in her queue, and bob connects and reads his first ping. Bob's socket opened after the hold began, so his first
/// ping is due after the next ping of alice: alice's ping is due when the guard lets the write go.
#[tokio::test]
async fn the_ping_goes_before_a_ready_channel_queue() {
    let (reached, mut held) = tokio::sync::mpsc::unbounded_channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let code = Arc::new(HeldGuard { reached, release: Mutex::new(waiting) });
    let limits = Limits { ping_interval: Duration::from_millis(200), ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    server.hub.attach_server_code(code);
    server.hub.attach_channels(channels());
    let mut alice = subscriber(&server, "alice", "h1", "notes.feed").await;
    alice.send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef0123456789abcdef", "ops": insert("n1", "alice")})).await;
    let reached = tokio::time::timeout(HANG_GUARD, held.recv()).await;
    assert_eq!(reached, Ok(Some(())), "the guard did not run");
    server.hub.publish("notes.feed", None, json!("queued"), None, None);
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(bob.next_or_server_ping().await, None, "the first frame of bob after his ready is a ping");
    assert!(release.send(()).is_ok(), "the guard is gone");
    // The answer of the write and the frames of its commit come first; then the ping, then the message.
    let mut frames = Vec::new();
    loop {
        let frame = alice.next_or_server_ping().await;
        let is_message = frame.as_ref().is_some_and(|frame| frame["t"] == "chmsg");
        frames.push(frame);
        if is_message {
            break;
        }
    }
    // A ping of alice that went out before the hold is read first; the last ping is the one of the turn after the release.
    let ping = frames.iter().rposition(Option::is_none);
    assert_eq!(ping, Some(frames.len() - 2), "the ping comes just before the message: {frames:?}");
    let message = frames.last().cloned().flatten().unwrap_or_default();
    assert_eq!((&message["id"], &message["data"]), (&json!("h1"), &json!("queued")), "{message}");
}

/// R1 (plan 2d-2, ruling AF): the `close_stale` of a swap checks each channel subscription against the service now.
/// `notes.talk` loses its `publish` rule and `notes.old` is gone: their subscriptions end with `chclosed` and
/// `channel_changed`, and leave the hub's table. A `chsub` of `notes.slow` that waits for its function rule, whose rule
/// changed, gets an `error` with that code. The twin: `notes.feed` has the same definition, so its subscription stays and
/// gets the next message (published after one of the old `notes.talk`, which must not come); a new `chsub` of
/// `notes.talk` passes and has the new rule.
#[tokio::test]
async fn a_changed_channel_closes_its_subscriptions() {
    let channels = channels();
    channels.define(talk("notes.talk", Some(ChannelRule::SignedIn)));
    channels.define(channel("notes.old", ChannelRule::SignedIn));
    channels.define(channel("notes.slow", function_rule()));
    channels.answer("notes.slow", Ok(true));
    let gate = channels.gate("notes.slow");
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = subscriber(&server, "alice", "h1", "notes.feed").await;
    assert_eq!(subscribe(&mut alice, "h2", "notes.talk").await, ready("h2"));
    assert_eq!(subscribe(&mut alice, "h3", "notes.old").await, ready("h3"));
    alice.send(chsub("h4", "notes.slow")).await;
    gate.wait_reached(1).await;
    channels.define(talk("notes.talk", None));
    channels.remove("notes.old");
    channels.define(channel("notes.slow", ChannelRule::SignedIn));
    server.hub.close_stale();
    // The recheck comes before the socket in `serve`, so its frames come before the `pong` (a missing one fails at once).
    alice.send(json!({"t": "ping"})).await;
    assert_eq!(closed(&alice.next().await, "h2"), "channel_changed");
    assert_eq!(closed(&alice.next().await, "h3"), "channel_changed");
    assert_eq!(refusal(&alice.next().await, "h4"), "channel_changed");
    assert_eq!(alice.next().await, json!({"t": "pong"}));
    assert_eq!((server.hub.channel_links("notes.talk", None), server.hub.channel_links("notes.old", None)), (0, 0));
    gate.open();
    server.hub.publish("notes.talk", None, json!("old rule"), None, None);
    server.hub.publish("notes.feed", None, json!("kept"), None, None);
    assert_eq!(alice.next().await, chmsg("h1", json!("kept"), None, AT));
    assert_eq!(subscribe(&mut alice, "h5", "notes.talk").await, ready("h5"));
    alice.send(chpub("h5", json!("no"))).await;
    assert_eq!(refusal(&answer_before_pong(&mut alice).await, "h5"), "not_allowed");
}

/// R2 (plan 2d-2, ruling AI): a function rule carries the build of its code. A swap that keeps the build keeps the
/// subscription (nothing comes before the `pong`; the recheck comes before the socket in `serve`); a swap to another build
/// ends it with `channel_changed`, also when the kind of the rule is the same.
#[tokio::test]
async fn a_new_build_closes_a_function_rule_subscription() {
    let channels = channels();
    channels.define(channel("notes.ask", function_rule()));
    channels.answer("notes.ask", Ok(true));
    let server = serve_at(&channels, &TestClock::at(AT)).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(subscribe(&mut alice, "h1", "notes.ask").await, ready("h1"));
    server.hub.close_stale();
    alice.expect_nothing_before_pong().await;
    channels.define(channel("notes.ask", ChannelRule::Function { build: "b2".to_string() }));
    server.hub.close_stale();
    alice.send(json!({"t": "ping"})).await;
    assert_eq!(closed(&alice.next().await, "h1"), "channel_changed");
    assert_eq!(alice.next().await, json!({"t": "pong"}));
}
