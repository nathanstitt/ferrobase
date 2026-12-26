//! Change signals (protocol 9): `watch`, `watching`, `changed` and `unwatch`. A signal says that a watched collection had
//! a commit in a window of the connection; it has no row data. No test waits on time: a window of zero ends at the next
//! turn of the connection's loop, and a window of one hour ends only when the test ends it (`Hub::end_signal_windows`).
//! A test that proves that no signal came for a name watches a second collection, writes to it, and checks that the next
//! `changed` is of that write.
use std::time::Duration;

use ferrobase_data::{CollectionName, NextGeneration, Schema};
use ferrobase_js::PoolSettings;
use ferrobase_sync::{
    auth::SessionKind,
    channels::{ChannelDef, ChannelRule},
    limits::{HubConfig, Limits},
    protocol::ClientPlatform,
    test_support::{
        Client, FakeChannels, TestAuthenticator, TestServer, start_with_channels, start_with_config, start_with_pool,
        start_with_signal_window, test_id,
    },
};
use serde_json::{Value, json};

/// `notes`: a user reads only the notes that they own. `marks`: everyone reads. `secret` has no read rule.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true }, "owner": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": null,
                "delete": null
            }
        },
        "marks": {
            "fields": { "title": { "type": "text", "required": true }, "owner": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "secret": {
            "fields": { "title": { "type": "text", "required": true }, "owner": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": null, "create": {}, "update": null, "delete": null }
        },
        "pins": {
            "fields": { "title": { "type": "text", "required": true }, "owner": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "staff": {
            "fields": { "title": { "type": "text", "required": true }, "owner": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "_user": { "role": { "_eq": "admin" } } }, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

const STAFF: &str = "notes/staff";
const PINS: &str = "notes/pins";

const NOTES: &str = "notes/notes";
const MARKS: &str = "notes/marks";
const SECRET: &str = "notes/secret";

async fn serve() -> TestServer {
    start_with_signal_window(SCHEMA, Duration::ZERO).await
}

fn op(collection: &str, id: &str, title: &str, owner: &str) -> Value {
    json!({"op": "insert", "collection": collection, "row": {"id": test_id(id), "title": title, "owner": test_id(owner)}})
}

fn insert(collection: &str, id: &str, owner: &str) -> Value {
    json!([op(collection, id, "t", owner)])
}

async fn connect(server: &TestServer, user: &str) -> Client {
    Client::connect(server.port, &test_id(user)).await
}

/// Sends `watch` and returns the answer.
async fn watch(client: &mut Client, id: &str, collections: &[&str]) -> Value {
    client.send(json!({"t": "watch", "id": id, "collections": collections})).await;
    client.next().await
}

/// Sends `watch` and checks that every name is watched.
async fn watched(client: &mut Client, id: &str, collections: &[&str]) {
    assert_eq!(watch(client, id, collections).await, json!({"t": "watching", "id": id, "refused": []}));
}

/// The next frame that is not a `commit`.
async fn after_commits(client: &mut Client) -> Value {
    loop {
        let frame = client.next().await;
        if frame["t"] != "commit" {
            return frame;
        }
    }
}

fn changed(id: &str, collections: &[&str]) -> Value {
    json!({"t": "changed", "id": id, "collections": collections})
}

/// The code of an `error` of `id`.
fn refusal(answer: &Value, id: &str) -> String {
    assert_eq!((answer["t"].as_str(), answer["id"].as_str()), (Some("error"), Some(id)), "{answer}");
    answer["code"].as_str().unwrap_or_default().to_string()
}

async fn assert_pong(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    assert_eq!(after_commits(client).await, json!({"t": "pong"}));
}

#[tokio::test]
async fn a_commit_gives_one_changed_frame_with_no_data() {
    let server = serve().await;
    let mut alice = connect(&server, "alice").await;
    let mut bob = connect(&server, "bob").await;
    watched(&mut alice, "w1", &[NOTES]).await;
    assert_eq!(bob.write("x1", insert(NOTES, "n1", "bob")).await["ok"], true);
    let signal = after_commits(&mut alice).await;
    // The whole object: no row, id of a row, count, sequence number or user.
    assert_eq!(signal, changed("w1", &[NOTES]));
    assert_pong(&mut alice).await;
}

#[tokio::test]
async fn writes_in_one_window_give_one_frame() {
    let server = start_with_signal_window(SCHEMA, Duration::from_secs(3600)).await;
    let mut alice = connect(&server, "alice").await;
    watched(&mut alice, "w1", &[NOTES, MARKS]).await;
    for (id, collection) in [("n1", NOTES), ("n2", NOTES), ("n3", MARKS)] {
        server.write_full(insert(collection, id, "bob")).unwrap();
    }
    for _ in 0..3 {
        assert_eq!(alice.next().await["t"], "commit");
    }
    server.hub.end_signal_windows();
    // The names are sorted.
    assert_eq!(alice.next().await, changed("w1", &[MARKS, NOTES]));
    assert_pong(&mut alice).await;
    // The window is closed: the next commit opens a new one.
    server.write_full(insert(NOTES, "n4", "bob")).unwrap();
    assert_eq!(alice.next().await["t"], "commit");
    server.hub.end_signal_windows();
    assert_eq!(alice.next().await, changed("w1", &[NOTES]));
}

#[tokio::test]
async fn a_rolled_back_write_gives_no_signal() {
    // The `before` hook throws after the first row of the batch is in the transaction.
    let bundle = r"
        import { hooks } from 'ferrobase:server'
        hooks.before('notes/notes', 'create', ({ record }) => { if (record.title === 'boom') throw new Error('roll back') })
    ";
    let (server, _pool) = start_with_pool(SCHEMA, bundle, PoolSettings::default()).await;
    let mut alice = connect(&server, "alice").await;
    watched(&mut alice, "w1", &[NOTES, MARKS]).await;
    let refused = alice.write("x1", insert(NOTES, "n1", "bob")).await;
    assert_eq!(refused["ok"], false, "the create rule refuses: {refused}");
    let thrown = alice.write("x2", json!([op(NOTES, "n2", "t", "alice"), op(NOTES, "n3", "boom", "alice")])).await;
    assert_eq!(thrown["error"]["code"], "server_error", "{thrown}");
    assert_pong(&mut alice).await;
    server.write_full(insert(MARKS, "m1", "alice")).unwrap();
    assert_eq!(after_commits(&mut alice).await, changed("w1", &[MARKS]));
}

#[tokio::test]
async fn a_write_to_a_row_the_user_cannot_read_still_signals() {
    let server = serve().await;
    let mut alice = connect(&server, "alice").await;
    let mut bob = connect(&server, "bob").await;
    // The twin: alice's rows of bob's note are none.
    alice.send(json!({"t": "sub", "id": "s1", "collection": NOTES, "where": null})).await;
    assert_eq!(alice.next().await["t"], "snapshot");
    watched(&mut alice, "w1", &[NOTES]).await;
    assert_eq!(bob.write("x1", insert(NOTES, "n1", "bob")).await["ok"], true);
    assert_eq!(alice.next().await["t"], "commit", "no change frame for a row that alice cannot read");
    assert_eq!(alice.next().await, changed("w1", &[NOTES]));
}

#[tokio::test]
async fn a_name_with_no_read_rule_is_refused_and_the_others_stay() {
    let server = serve().await;
    let mut alice = connect(&server, "alice").await;
    let answer = watch(&mut alice, "w1", &[NOTES, SECRET]).await;
    let refused = json!([{"collection": SECRET, "code": "not_allowed", "message": "the collection has no read rule"}]);
    assert_eq!(answer, json!({"t": "watching", "id": "w1", "refused": refused}));
    server.write_full(insert(SECRET, "x1", "alice")).unwrap();
    server.write_full(insert(NOTES, "n1", "alice")).unwrap();
    assert_eq!(after_commits(&mut alice).await, changed("w1", &[NOTES]));
    // Every name refused: one answer of the same shape, and the watch holds its id until `unwatch`.
    let answer = watch(&mut alice, "w2", &[SECRET]).await;
    assert_eq!((answer["t"].as_str(), answer["refused"].as_array().map(Vec::len)), (Some("watching"), Some(1)), "{answer}");
    assert_eq!(refusal(&watch(&mut alice, "w2", &[NOTES]).await, "w2"), "invalid_message");
    alice.send(json!({"t": "unwatch", "id": "w2"})).await;
    watched(&mut alice, "w2", &[NOTES]).await;
}

#[tokio::test]
async fn an_unknown_name_is_refused_alone() {
    let server = serve().await;
    let mut alice = connect(&server, "alice").await;
    let answer = watch(&mut alice, "w1", &["notes/nothing", "no address", NOTES]).await;
    let unknown = |name: &str| json!({"collection": name, "code": "unknown_collection", "message": "the schema has no such collection"});
    assert_eq!(answer, json!({"t": "watching", "id": "w1", "refused": [unknown("notes/nothing"), unknown("no address")]}));
    server.write_full(insert(NOTES, "n1", "alice")).unwrap();
    assert_eq!(after_commits(&mut alice).await, changed("w1", &[NOTES]));
}

/// A read rule that reads no row field is evaluated for the user at `watch`: no row can pass a rule that is not true.
#[tokio::test]
async fn a_read_rule_that_refuses_the_user_is_forbidden() {
    let server = serve().await;
    server.add_user_with_role(&test_id("boss"), "admin");
    let mut alice = connect(&server, "alice").await;
    let answer = watch(&mut alice, "w1", &[STAFF, NOTES]).await;
    let refused = json!([{"collection": STAFF, "code": "forbidden", "message": "the read rule of the collection refuses this user"}]);
    assert_eq!(answer, json!({"t": "watching", "id": "w1", "refused": refused}));
    // The twin: an admin passes the rule.
    let mut boss = connect(&server, "boss").await;
    watched(&mut boss, "w1", &[STAFF]).await;
    server.write_full(insert(STAFF, "s1", "boss")).unwrap();
    server.write_full(insert(NOTES, "n1", "alice")).unwrap();
    assert_eq!(after_commits(&mut boss).await, changed("w1", &[STAFF]));
    assert_eq!(after_commits(&mut alice).await, changed("w1", &[NOTES]));
}

/// An operation that changes rules and releases no native bundle leaves the native socket open: its watches follow the
/// rules of each commit.
#[tokio::test]
async fn a_spared_socket_gets_no_signal_after_an_operation_removes_its_read_rule() {
    let server = serve().await;
    let mut alice = connect_ios(&server).await;
    watched(&mut alice, "w1", &[NOTES, MARKS, PINS]).await;
    server.write_full(insert(NOTES, "n1", "alice")).unwrap();
    assert_eq!(after_commits(&mut alice).await, changed("w1", &[NOTES]));

    // `notes` loses its read rule, and `marks` gets one that refuses alice.
    let mut schema = (*server.database.schema()).clone();
    let admins = schema.collections[&CollectionName::parse(STAFF).unwrap()].rules.read.clone();
    schema.collections.get_mut(&CollectionName::parse(NOTES).unwrap()).unwrap().rules.read = None;
    schema.collections.get_mut(&CollectionName::parse(MARKS).unwrap()).unwrap().rules.read = admins;
    change_schema(&server, schema).await;

    server.write_full(insert(NOTES, "n2", "alice")).unwrap();
    server.write_full(insert(MARKS, "m1", "alice")).unwrap();
    server.write_full(insert(PINS, "p1", "alice")).unwrap();
    assert_eq!(after_commits(&mut alice).await, changed("w1", &[PINS]));
}

/// A socket of alice that says that it is an iOS app: an operation with no iOS release spares it.
async fn connect_ios(server: &TestServer) -> Client {
    let mut alice = Client::connect_raw(server.port).await;
    alice.send(json!({"t": "hello", "protocol": 9, "token": TestAuthenticator::token(&test_id("alice")), "platform": "ios"})).await;
    assert_eq!(alice.next().await["t"], "ready");
    alice
}

/// An operation that gives `schema` and spares the iOS sockets.
async fn change_schema(server: &TestServer, schema: Schema) {
    let (database, hub) = (server.database.clone(), server.hub.clone());
    let operation = ferrobase_spawn::spawn_blocking(move || {
        database.operation(
            |_| Ok(()),
            NextGeneration { schema, access: None },
            move || hub.close_generation_sparing(&[ClientPlatform::Ios]),
        )
    });
    operation.await.unwrap().unwrap();
}

/// A name that a commit marked before a rule change does not go out at the end of the window.
#[tokio::test]
async fn a_marked_name_that_the_rules_refuse_at_the_end_of_the_window_does_not_go_out() {
    let server = start_with_signal_window(SCHEMA, Duration::from_secs(3600)).await;
    let mut alice = connect_ios(&server).await;
    watched(&mut alice, "w1", &[NOTES, PINS]).await;
    watched(&mut alice, "w2", &[NOTES]).await;
    server.write_full(insert(NOTES, "n1", "alice")).unwrap();
    server.write_full(insert(PINS, "p1", "alice")).unwrap();
    for _ in 0..2 {
        assert_eq!(alice.next().await["t"], "commit");
    }

    let mut schema = (*server.database.schema()).clone();
    schema.collections.get_mut(&CollectionName::parse(NOTES).unwrap()).unwrap().rules.read = None;
    change_schema(&server, schema).await;

    server.hub.end_signal_windows();
    assert_eq!(alice.next().await, changed("w1", &[PINS]));
    // `w2` has no name left, so it gets no frame.
    assert_pong(&mut alice).await;
}

#[tokio::test]
async fn watch_refuses_as_each_frame_does() {
    let channels = FakeChannels::new();
    channels.define(ChannelDef {
        name: "notes.feed".to_string(),
        subscribe: ChannelRule::SignedIn,
        publish: None,
        max_bytes: None,
        publish_per_second: None,
    });
    let server = start_with_channels(SCHEMA, channels).await;
    let mut silent = Client::connect_raw(server.port).await;
    assert_eq!(refusal(&watch(&mut silent, "w1", &[NOTES]).await, "w1"), "not_ready");

    let mut alice = connect(&server, "alice").await;
    alice.send(json!({"t": "agg", "id": "a1", "collection": NOTES, "where": null, "measures": [{"fn": "count", "as": "n"}]})).await;
    assert_eq!(alice.next().await["t"], "aggSnapshot");
    assert_eq!(refusal(&watch(&mut alice, "a1", &[NOTES]).await, "a1"), "invalid_message");
    alice.send(json!({"t": "chsub", "id": "h1", "channel": "notes.feed"})).await;
    assert_eq!(alice.next().await, json!({"t": "chready", "id": "h1"}));
    assert_eq!(refusal(&watch(&mut alice, "h1", &[NOTES]).await, "h1"), "invalid_message");

    for id in ["w".repeat(129), "w\u{1}".to_string()] {
        let answer = watch(&mut alice, &id, &[NOTES]).await;
        assert_eq!(
            (answer["t"].as_str(), answer["code"].as_str(), answer.get("id")),
            (Some("error"), Some("invalid_message"), None),
            "{answer}"
        );
    }
    // An unknown id of an `unwatch` is ignored.
    alice.send(json!({"t": "unwatch", "id": "nothing"})).await;
    assert_pong(&mut alice).await;
}

#[tokio::test]
async fn an_impersonation_watch_whose_actor_ended_is_refused() {
    let server = serve().await;
    let alice = test_id("alice");
    let token = |session: &str| TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, session);
    let (good, gone) = (token("good"), token("gone"));
    for marked in [&good, &gone] {
        server.authenticator.mark_session(marked);
    }
    let (mut twin, _) = Client::connect_with_token(server.port, &good).await;
    let (mut client, _) = Client::connect_with_token(server.port, &gone).await;
    server.authenticator.end_actor(&gone);
    assert_eq!(refusal(&watch(&mut client, "w1", &[NOTES]).await, "w1"), "session_ended");
    assert_eq!(client.next_or_close().await.err(), Some(Some(4003)), "the connection closes");
    watched(&mut twin, "w1", &[NOTES]).await;
}

#[tokio::test]
async fn watch_limits() {
    let server = serve().await;
    let mut alice = connect(&server, "alice").await;
    let names: Vec<String> = (0..65).map(|n| format!("notes/c{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(refusal(&watch(&mut alice, "w1", &names).await, "w1"), "invalid_message");
    assert_eq!(refusal(&watch(&mut alice, "w1", &[]).await, "w1"), "invalid_message");
    // The twin: 64 names, one of them twice, pass.
    let mut most = names[..64].to_vec();
    most.push(names[0]);
    let answer = watch(&mut alice, "w1", &most).await;
    assert_eq!((answer["t"].as_str(), answer["refused"].as_array().map(Vec::len)), (Some("watching"), Some(64)), "{answer}");

    // `w1` holds one of the 100 places; 98 subscriptions and a second watch take the rest.
    for n in 0..98 {
        alice.send(json!({"t": "sub", "id": format!("s{n}"), "collection": NOTES, "where": null})).await;
        assert_eq!(alice.next().await["t"], "snapshot");
    }
    assert_eq!(refusal(&watch(&mut alice, "s0", &[NOTES]).await, "s0"), "invalid_message");
    watched(&mut alice, "w2", &[NOTES]).await;
    assert_eq!(refusal(&watch(&mut alice, "w3", &[NOTES]).await, "w3"), "too_many_subscriptions");
    alice.send(json!({"t": "sub", "id": "w1", "collection": NOTES, "where": null})).await;
    assert_eq!(refusal(&alice.next().await, "w1"), "invalid_message", "a watch id is not free for a sub");
    alice.send(json!({"t": "sub", "id": "s98", "collection": NOTES, "where": null})).await;
    assert_eq!(refusal(&alice.next().await, "s98"), "too_many_subscriptions");
}

#[tokio::test]
async fn an_api_token_with_no_read_scope_cannot_watch() {
    let server = serve().await;
    let alice = test_id("alice");
    let (mut write_only, _) = Client::connect_with_token(server.port, &TestAuthenticator::write_only_api_token(&alice, "w1")).await;
    assert_eq!(refusal(&watch(&mut write_only, "w1", &[NOTES]).await, "w1"), "insufficient_scope");
    let (mut read_only, _) = Client::connect_with_token(server.port, &TestAuthenticator::read_only_api_token(&alice, "r1")).await;
    watched(&mut read_only, "w1", &[NOTES]).await;
}

#[tokio::test]
async fn unwatch_ends_the_signals() {
    // The burst is 3: the hello and two watches. `unwatch` takes no token.
    let limits = Limits { rate_per_second: 0, rate_burst: 3, signal_window: Duration::ZERO, ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    let mut alice = connect(&server, "alice").await;
    watched(&mut alice, "w1", &[NOTES]).await;
    watched(&mut alice, "w2", &[MARKS]).await;
    alice.send(json!({"t": "unwatch", "id": "w1"})).await;
    assert_pong(&mut alice).await;
    server.write_full(insert(NOTES, "n1", "alice")).unwrap();
    server.write_full(insert(MARKS, "m1", "alice")).unwrap();
    assert_eq!(after_commits(&mut alice).await, changed("w2", &[MARKS]));
}
