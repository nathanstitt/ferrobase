//! Channel subscriptions (protocol 8, spec 9.2 step 1): the name, the key and the count checks, the id space that `chsub`
//! shares with `sub` and `agg`, and the `subscribe` rules (`signedIn`, a row rule, a function rule) with a `FakeChannels`
//! for the server code. Each refusal has a twin that passes. No test waits on time: a test waits on a frame, on a gate
//! or on an event of the hub.
use std::sync::Arc;

use ferrobase_data::CollectionName;
use ferrobase_sync::{
    auth::SessionKind,
    channels::{ChannelDef, ChannelRule, RowCan, RuleUse},
    protocol::ErrorBody,
    test_support::{Client, FakeChannels, FakeDecision, FakePanic, TestAuthenticator, TestServer, start_with_channels, test_id},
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
        channels.define(channel(name, ChannelRule::Function));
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
    channels.define(channel("notes.slow", ChannelRule::Function));
    channels.define(channel("notes.quick", ChannelRule::Function));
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
        channels.define(channel(name, ChannelRule::Function));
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
    channels.define(channel("notes.slow", ChannelRule::Function));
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
