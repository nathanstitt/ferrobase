//! The sync protocol over a real WebSocket, against a test server.
use std::time::Duration;

use ferrobase_sync::{
    auth::CLOSE_AUTH,
    test_support::{Client, TestAuthenticator, TestServer, start, start_with_commit_buffer, start_with_pool, test_id},
};
use serde_json::{Value, json};

/// The token of the test user `name` ([`TestAuthenticator::token`]).
fn token(name: &str) -> String {
    TestAuthenticator::token(&test_id(name))
}

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "docs": {
            "fields": { "data": { "type": "json", "required": false } },
            "indexes": [],
            "rules": { "read": { "id": { "_eq": { "_field": "id" } } }, "create": {}, "update": null, "delete": null }
        },
        "secrets": {
            "fields": { "text": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "_user": { "role": { "_eq": "admin" } } }, "create": {}, "update": null, "delete": null }
        },
        "numbers": {
            "fields": { "a": { "type": "int", "required": false }, "b": { "type": "int", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

async fn serve() -> TestServer {
    start(SCHEMA).await
}

/// The number of a new test server before its first commit: the users of its start are raw SQL, which moves the number
/// with no commit.
fn base(server: &TestServer) -> u64 {
    server.database.seq().unwrap()
}

fn insert(id: &str, title: &str, owner: &str, private: bool) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": id, "title": title, "private": private, "owner": owner}}])
}

async fn subscribe(client: &mut Client, id: &str, filter: Value) -> Value {
    client.send(json!({"t": "sub", "id": id, "collection": "notes/notes", "where": filter})).await;
    client.next().await
}

#[tokio::test]
async fn a_message_before_hello_gets_not_ready() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    let error = client.next().await;
    assert_eq!((error["t"].as_str(), error["code"].as_str()), (Some("error"), Some("not_ready")), "{error}");
    client.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(client.next().await["t"], "ready");
}

#[tokio::test]
async fn subscribe_gives_a_snapshot_with_the_sequence_number() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let result = alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), false)).await;
    assert_eq!(result["ok"], true, "{result}");
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let snapshot = subscribe(&mut bob, "s1", Value::Null).await;
    assert_eq!(snapshot["t"], "snapshot");
    assert_eq!(snapshot["sub"], "s1");
    assert_eq!(snapshot["seq"], base + 1);
    assert_eq!(snapshot["rows"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_write_reaches_another_subscriber_then_a_commit() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let snapshot = subscribe(&mut bob, "s1", Value::Null).await;
    assert_eq!(snapshot["seq"], base);
    let result = alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), false)).await;
    assert_eq!((result["ok"].clone(), result["seq"].clone()), (json!(true), json!(base + 1)), "{result}");
    let change = bob.next().await;
    assert_eq!(change["t"], "change");
    assert_eq!((change["event"].clone(), change["seq"].clone(), change["sub"].clone()), (json!("insert"), json!(base + 1), json!("s1")));
    assert_eq!(change["row"]["id"], test_id("n1"));
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 1}));
}

#[tokio::test]
async fn a_connection_with_no_matching_subscription_still_gets_the_commit() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), false)).await;
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));
    bob.expect_nothing_before_pong().await;
}

#[tokio::test]
async fn a_private_note_is_hidden_then_shown_then_hidden() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    subscribe(&mut bob, "s1", Value::Null).await;
    alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), true)).await;
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));
    let update = |private: bool| json!([{"op": "update", "collection": "notes/notes", "id": test_id("n1"), "set": {"private": private}}]);
    alice.write("w2", update(false)).await;
    let shown = bob.next().await;
    assert_eq!(
        (shown["t"].clone(), shown["event"].clone(), shown["seq"].clone()),
        (json!("change"), json!("insert"), json!(base + 2)),
        "{shown}"
    );
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 2}));
    alice.write("w3", update(true)).await;
    let hidden = bob.next().await;
    assert_eq!((hidden["event"].clone(), hidden["id"].clone()), (json!("delete"), json!(test_id("n1"))), "{hidden}");
    assert!(hidden.get("row").is_none());
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 3}));
}

#[tokio::test]
async fn a_filter_limits_a_subscription() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    subscribe(&mut bob, "s1", json!({"title": {"_eq": "a"}})).await;
    alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), false)).await;
    alice.write("w2", insert(&test_id("n2"), "b", &test_id("alice"), false)).await;
    let change = bob.next().await;
    assert_eq!((change["event"].clone(), change["row"]["id"].clone()), (json!("insert"), json!(test_id("n1"))), "{change}");
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 2}));
    bob.expect_nothing_before_pong().await;
}

#[tokio::test]
async fn a_rejected_write_gives_a_code_and_sends_no_change() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    subscribe(&mut bob, "s1", Value::Null).await;
    let result = alice.write("w1", insert(&test_id("n1"), "a", &test_id("bob"), false)).await;
    assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("rule_denied")), "{result}");
    // A marker commit after it: the first frames that bob gets are those of the marker.
    let marker = alice.write("w2", insert(&test_id("n2"), "b", &test_id("alice"), false)).await;
    assert_eq!(marker["seq"], base + 1, "the refused write made no commit: {marker}");
    let change = bob.next().await;
    assert_eq!((change["t"].clone(), change["row"]["id"].clone()), (json!("change"), json!(test_id("n2"))), "{change}");
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));
}

#[tokio::test]
async fn bad_messages_get_an_error_and_the_connection_stays_open() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send_text("this is not json".into()).await;
    assert_eq!(client.next().await["code"], "invalid_message");
    client.send(json!({"t": "nonsense"})).await;
    assert_eq!(client.next().await["code"], "invalid_message");
    client.send(json!({"t": "sub", "id": "s1", "collection": "nope", "where": null})).await;
    let unknown = client.next().await;
    assert_eq!((unknown["code"].clone(), unknown["id"].clone()), (json!("unknown_collection"), json!("s1")), "{unknown}");
    client.send(json!({"t": "sub", "id": "s1b", "collection": "Not/An/Address", "where": null})).await;
    let unparsed = client.next().await;
    assert_eq!((unparsed["code"].clone(), unparsed["id"].clone()), (json!("unknown_collection"), json!("s1b")), "{unparsed}");
    client.send(json!({"t": "sub", "id": "s2", "collection": "notes/notes", "where": {"owner": {"_eq": {"_user": "id"}}}})).await;
    let with_user = client.next().await;
    assert_eq!((with_user["code"].clone(), with_user["id"].clone()), (json!("invalid_expression"), json!("s2")), "{with_user}");
    client.send(json!({"t": "sub", "id": "s3", "collection": "notes/notes", "where": {"nope": {"_eq": 1}}})).await;
    assert_eq!(client.next().await["code"], "invalid_expression");
    client.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(client.next().await["code"], "invalid_message");
    assert_eq!(subscribe(&mut client, "s4", Value::Null).await["t"], "snapshot");
}

#[tokio::test]
async fn a_write_with_a_bad_row_value_or_a_bad_shape_gets_a_write_result_with_its_id() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    // An array parses as a row value; the write path refuses it for a text field.
    client
        .send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": [{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": ["x"], "private": false, "owner": test_id("alice")}}]}))
        .await;
    let result = client.next().await;
    assert_eq!(
        (result["t"].clone(), result["id"].clone(), result["ok"].clone(), result["error"]["code"].clone()),
        (json!("writeResult"), json!("w1"), json!(false), json!("invalid_row")),
        "{result}"
    );
    client.send(json!({"t": "write", "id": "w2", "key": "0123456789abcdef", "ops": "garbage"})).await;
    let result = client.next().await;
    assert_eq!(
        (result["t"].clone(), result["id"].clone(), result["ok"].clone(), result["error"]["code"].clone()),
        (json!("writeResult"), json!("w2"), json!(false), json!("invalid_message")),
        "{result}"
    );
    client.send(json!({"t": "sub", "id": "s9"})).await;
    let error = client.next().await;
    assert_eq!(
        (error["t"].clone(), error["code"].clone(), error["id"].clone()),
        (json!("error"), json!("invalid_message"), json!("s9")),
        "{error}"
    );
    assert_eq!(client.write("w3", insert(&test_id("n1"), "a", &test_id("alice"), false)).await["ok"], true);
}

#[tokio::test]
async fn a_frame_with_an_unknown_key_gets_invalid_message_with_its_id() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 9, "token": token("alice"), "other": "x"})).await;
    let error = client.next().await;
    assert_eq!((error["t"].as_str(), error["code"].as_str(), error.get("id")), (Some("error"), Some("invalid_message"), None), "{error}");
    client.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(client.next().await["t"], "ready");

    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null, "offset": 5})).await;
    let error = client.next().await;
    assert_eq!(
        (error["t"].as_str(), error["code"].as_str(), error["id"].as_str()),
        (Some("error"), Some("invalid_message"), Some("s1")),
        "{error}"
    );
    client.send(json!({"t": "unsub", "id": "s1", "all": true})).await;
    let error = client.next().await;
    assert_eq!((error["code"].as_str(), error["id"].as_str()), (Some("invalid_message"), Some("s1")), "{error}");

    let results = [
        json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": [], "atomic": true}),
        json!({"t": "write", "id": "w2", "key": "0123456789abcdef", "ops": [{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "a", "private": false, "owner": test_id("alice")}, "upsert": true}]}),
        json!({"t": "write", "id": "w3", "key": "0123456789abcdef", "ops": [{"op": "delete", "collection": "notes/notes", "id": test_id("n1"), "soft": true}]}),
    ];
    for (index, frame) in results.into_iter().enumerate() {
        client.send(frame).await;
        let result = client.next().await;
        let id = format!("w{}", index + 1);
        assert_eq!(
            (result["t"].as_str(), result["id"].as_str(), result["ok"].as_bool(), result["error"]["code"].as_str()),
            (Some("writeResult"), Some(id.as_str()), Some(false), Some("invalid_message")),
            "{result}"
        );
    }
    // Nothing was written, and the connection still works.
    assert_eq!(subscribe(&mut client, "s2", Value::Null).await["rows"], json!([]));
}

#[tokio::test]
async fn an_endless_hook_fails_one_write_and_the_next_one_works() {
    const BUNDLE: &str = "import { hooks } from 'ferrobase:server'
hooks.before('notes/notes', 'create', ({ record }) => { if (record.title === 'loop') { for (;;) {} } })
";
    let settings =
        ferrobase_js::PoolSettings { write_runtimes: 1, server_sessions: 0, shared_threads: 1, ..ferrobase_js::PoolSettings::default() };
    let (server, _pool) = start_with_pool(SCHEMA, BUNDLE, settings).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let stuck = alice.write("w1", insert(&test_id("n1"), "loop", &test_id("alice"), false)).await;
    // The reason is the name of the limit that ended the hook: here the CPU limit of one record.
    assert_eq!(
        (stuck["ok"].clone(), stuck["error"]["code"].clone(), stuck["error"]["reason"].clone()),
        (json!(false), json!("hook_timeout"), json!("record")),
        "{stuck}"
    );
    let fine = alice.write("w2", insert(&test_id("n2"), "fine", &test_id("alice"), false)).await;
    assert_eq!(fine["ok"], true, "{fine}");
}

#[tokio::test]
async fn unsubscribe_stops_changes() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    subscribe(&mut bob, "s1", Value::Null).await;
    bob.send(json!({"t": "unsub", "id": "s1"})).await;
    alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), false)).await;
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));
    bob.expect_nothing_before_pong().await;
}

/// The writes run while Bob subscribes. Without the sequence check on a snapshot, a change that
/// the snapshot has already read is sent a second time, and an id comes twice.
#[tokio::test]
async fn a_snapshot_and_later_changes_do_not_overlap() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let writer = ferrobase_spawn::spawn(async move {
        for n in 0..50 {
            let id = test_id(&format!("n{n:02}"));
            let result = alice.write(&format!("w{n}"), insert(&id, "x", &test_id("alice"), false)).await;
            assert_eq!(result["ok"], true, "{result}");
        }
        alice
    });
    tokio::time::sleep(Duration::from_millis(5)).await;
    // Bob has said hello, so commit markers of the running writes come before the snapshot.
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    let snapshot = loop {
        let message = bob.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
        assert_eq!(message["t"], "commit", "{message}");
    };
    let mut ids: Vec<String> = snapshot["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect();
    let mut last_commit = base;
    while last_commit < base + 50 {
        let message = bob.next().await;
        match message["t"].as_str().unwrap() {
            "change" => ids.push(message["row"]["id"].as_str().unwrap().to_string()),
            "commit" => last_commit = message["seq"].as_u64().unwrap(),
            other => panic!("unexpected {other}: {message}"),
        }
    }
    writer.await.unwrap();
    ids.sort();
    let expected: Vec<String> = (0..50).map(|n| test_id(&format!("n{n:02}"))).collect();
    assert_eq!(ids, expected);
}

/// While Bob's connection waits for the large snapshot `a`, Alice's commits wait in his channel.
/// The next subscription `b` then reads a snapshot that already holds them, and they are handled
/// after it. The sequence number of `b` must drop their changes. Which of the waiting commits and
/// the waiting `sub` message the task takes first is random, so the round repeats.
#[tokio::test]
async fn commits_that_wait_behind_a_slow_snapshot_are_not_sent_twice() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let filler: Vec<Value> = (0..3000).map(|n| json!({"op": "insert", "collection": "notes/notes", "row": {"id": test_id(&format!("f{n}")), "title": "filler", "private": false, "owner": test_id("alice")}})).collect();
    assert_eq!(alice.write("fill", Value::Array(filler)).await["ok"], true);
    assert_eq!(alice.next().await["t"], "commit");
    for round in 0..10 {
        let title = format!("r{round}");
        let writes = ferrobase_spawn::spawn({
            let title = title.clone();
            async move {
                let mut last = 0;
                for n in 0..15 {
                    let result =
                        alice.write(&format!("w{n}"), insert(&test_id(&format!("{title}-{n:02}")), &title, &test_id("alice"), false)).await;
                    assert_eq!(result["ok"], true, "{result}");
                    last = result["seq"].as_u64().unwrap();
                    while alice.next().await["seq"].as_u64() != Some(last) {}
                }
                (alice, last)
            }
        });
        bob.send(json!({"t": "sub", "id": "a", "collection": "notes/notes", "where": null})).await;
        bob.send(json!({"t": "sub", "id": "b", "collection": "notes/notes", "where": {"title": {"_eq": title}}})).await;
        let (returned, last) = writes.await.unwrap();
        alice = returned;
        let mut ids: Vec<String> = Vec::new();
        let mut seen = 0;
        let mut snapshot_b = false;
        while !snapshot_b || seen < last {
            let message = bob.next().await;
            match (message["t"].as_str().unwrap(), message["sub"].as_str()) {
                ("snapshot", Some("b")) => {
                    snapshot_b = true;
                    ids.extend(message["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()));
                }
                ("change", Some("b")) => ids.push(message["row"]["id"].as_str().unwrap().to_string()),
                ("commit", _) => seen = message["seq"].as_u64().unwrap(),
                _ => {}
            }
        }
        ids.sort();
        let expected: Vec<String> = (0..15).map(|n| test_id(&format!("{title}-{n:02}"))).collect();
        assert_eq!(ids, expected, "round {round}");
        bob.send(json!({"t": "unsub", "id": "a"})).await;
        bob.send(json!({"t": "unsub", "id": "b"})).await;
    }
}

/// The read rule of `secrets` is `user.role = 'admin'`: the snapshot (SQL) and the change feed (the
/// in-memory evaluator) both see the role that the session read at `hello`.
#[tokio::test]
async fn a_rule_on_the_role_gives_rows_to_an_admin_and_none_to_a_member() {
    let server = serve().await;
    server.add_user_with_role(&test_id("carol"), "admin");
    // After the raw SQL of the start and of the new user.
    let base = base(&server);
    let mut carol = Client::connect(server.port, &test_id("carol")).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let secret = |id: &str| json!([{"op": "insert", "collection": "notes/secrets", "row": {"id": id, "text": "x"}}]);
    let first = alice.write("w1", secret(&test_id("s1"))).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 1}));
    assert_eq!(carol.next().await, json!({"t": "commit", "seq": base + 1}));
    let snapshot = |client: &'static str| json!({"t": "sub", "id": client, "collection": "notes/secrets", "where": null});
    carol.send(snapshot("c")).await;
    let carols = carol.next().await;
    assert_eq!(carols["rows"].as_array().unwrap().len(), 1, "{carols}");
    alice.send(snapshot("a")).await;
    let alices = alice.next().await;
    assert_eq!((alices["t"].clone(), alices["rows"].clone()), (json!("snapshot"), json!([])), "{alices}");

    let second = alice.write("w2", secret(&test_id("s2"))).await;
    assert_eq!(second["ok"], true, "{second}");
    let change = carol.next().await;
    assert_eq!(
        (change["t"].clone(), change["sub"].clone(), change["row"]["id"].clone()),
        (json!("change"), json!("c"), json!(test_id("s2"))),
        "{change}"
    );
    assert_eq!(carol.next().await, json!({"t": "commit", "seq": base + 2}));
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 2}), "no change for a member");
    alice.expect_nothing_before_pong().await;
}

#[tokio::test]
async fn a_connection_that_ends_leaves_the_hub() {
    let server = serve().await;
    let users: Vec<String> = (0..50).map(|n| test_id(&format!("u{n}"))).collect();
    server.add_users(&users);
    let mut clients = Vec::new();
    for user in &users {
        clients.push(Client::connect(server.port, user).await);
    }
    assert_eq!(server.hub.connection_count(), 50);
    drop(clients);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while server.hub.connection_count() > 0 {
        assert!(std::time::Instant::now() < deadline, "{} connections are left", server.hub.connection_count());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The handshake status for a request with the given `Origin` header, or none.
async fn handshake(port: u16, origin: Option<&str>) -> Result<(), u16> {
    use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest};
    let mut request = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
    if let Some(origin) = origin {
        request.headers_mut().insert("Origin", origin.parse().unwrap());
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok(_) => Ok(()),
        Err(Error::Http(response)) => Err(response.status().as_u16()),
        Err(other) => panic!("unexpected error {other:?}"),
    }
}

#[tokio::test]
async fn a_web_page_from_another_origin_cannot_open_the_socket() {
    let server = serve().await;
    assert_eq!(handshake(server.port, Some("https://evil.example")).await, Err(403));
    assert_eq!(handshake(server.port, Some("null")).await, Err(403));
    assert_eq!(handshake(server.port, Some(&format!("http://127.0.0.1:{}", server.port))).await, Ok(()));
    assert_eq!(handshake(server.port, Some("http://localhost:4200")).await, Ok(()));
    assert_eq!(handshake(server.port, None).await, Ok(()));
}

/// Large enough that the flood fills the socket buffers of the slow client on both sides, so that the
/// server's task for that client blocks on its socket and the client's commit buffer fills.
const BIG_TITLE: usize = 256 * 1024;
const FLOOD: u64 = 128;
const COMMIT_BUFFER: usize = 4;

#[tokio::test]
async fn a_connection_that_does_not_read_is_closed_and_the_others_get_every_commit() {
    let server = start_with_commit_buffer(SCHEMA, COMMIT_BUFFER).await;
    let base = base(&server);
    let mut slow = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(subscribe(&mut slow, "s1", Value::Null).await["t"], "snapshot");
    let mut fast = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(server.hub.connection_count(), 2);

    // The slow client reads nothing while the fast one writes.
    let title = "x".repeat(BIG_TITLE);
    for i in 1..=FLOOD {
        let result = fast.write(&format!("w{i}"), insert(&test_id(&format!("n{i}")), &title, &test_id("alice"), false)).await;
        assert_eq!((result["ok"].as_bool(), result["seq"].as_u64()), (Some(true), Some(base + i)), "{result}");
    }
    for i in 1..=FLOOD {
        let commit = fast.next().await;
        assert_eq!((commit["t"].as_str(), commit["seq"].as_u64()), (Some("commit"), Some(base + i)), "{commit}");
    }

    // The hub dropped the slow connection on the writer path, and the server closed its socket.
    assert_eq!(server.hub.connection_count(), 1);
    let received = slow.read_until_closed().await;
    assert!(received < 2 * usize::try_from(FLOOD).unwrap(), "the slow client got all {received} messages");
}

#[tokio::test]
async fn a_write_to_an_address_that_does_not_parse_is_unknown_collection_and_stores_nothing() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let ops = json!([
        {"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "a", "private": false, "owner": test_id("alice")}},
        {"op": "delete", "collection": "notes/Notes", "id": test_id("n1")}
    ]);
    let result = client.write("w1", ops).await;
    assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("unknown_collection")), "{result}");
    assert!(result["error"]["message"].as_str().unwrap().contains("notes/Notes"), "{result}");
    assert_eq!(subscribe(&mut client, "s1", Value::Null).await["rows"], json!([]));
}

#[tokio::test]
async fn a_filter_that_names_a_json_field_is_an_invalid_expression() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/docs", "where": {"_not": {"data": {"_eq": 1}}}})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].clone(), refused["id"].clone()), (json!("invalid_expression"), json!("s1")), "{refused}");
    assert!(refused["message"].as_str().unwrap().contains("data"), "{refused}");
    client.send(json!({"t": "sub", "id": "s2", "collection": "notes/docs", "where": null})).await;
    assert_eq!(client.next().await["t"], "snapshot");
}

#[tokio::test]
async fn an_object_for_a_text_field_is_an_invalid_row_that_names_the_field() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for (index, bad) in [json!({"a": 1}), json!([1, 2])].into_iter().enumerate() {
        let id = format!("w{index}");
        let ops = json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": bad, "private": false, "owner": test_id("alice")}}]);
        let result = client.write(&id, ops).await;
        assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("invalid_row")), "{result}");
        assert!(result["error"]["message"].as_str().unwrap().contains("\"title\""), "{result}");
    }
    assert_eq!(subscribe(&mut client, "s1", Value::Null).await["rows"], json!([]));
}

#[tokio::test]
async fn an_object_for_a_json_field_is_stored_and_reaches_a_snapshot_and_another_connection() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/docs", "where": null})).await;
    assert_eq!(bob.next().await["rows"], json!([]));
    let data = json!({"tags": ["a", "b"], "size": 2.5, "nested": {"ok": true, "none": null}});
    let ops = json!([
        {"op": "insert", "collection": "notes/docs", "row": {"id": test_id("d1"), "data": data}},
        {"op": "insert", "collection": "notes/docs", "row": {"id": test_id("d2"), "data": [1, "two"]}},
        {"op": "insert", "collection": "notes/docs", "row": {"id": test_id("d3"), "data": "text"}},
        {"op": "insert", "collection": "notes/docs", "row": {"id": test_id("d4"), "data": null}}
    ]);
    let result = alice.write("w1", ops).await;
    assert_eq!(result["ok"], true, "{result}");
    let mut changed = Vec::new();
    for _ in 0..4 {
        let change = bob.next().await;
        assert_eq!((change["t"].clone(), change["event"].clone()), (json!("change"), json!("insert")), "{change}");
        changed.push(change["row"]["data"].clone());
    }
    let expected = vec![data.clone(), json!([1, "two"]), json!("text"), Value::Null];
    assert_eq!(changed, expected);
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));
    alice.send(json!({"t": "sub", "id": "s2", "collection": "notes/docs", "where": null})).await;
    let snapshot = loop {
        let message = alice.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    let stored: Vec<Value> = snapshot["rows"].as_array().unwrap().iter().map(|row| row["data"].clone()).collect();
    assert_eq!(stored, expected);
}

fn nested(depth: usize) -> Value {
    (0..depth).fold(json!(1), |inner, _| json!([inner]))
}

#[tokio::test]
async fn a_json_value_nested_too_deep_gets_a_write_result_and_64_deep_is_stored() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let insert_doc =
        |id: &str, depth: usize| json!([{"op": "insert", "collection": "notes/docs", "row": {"id": id, "data": nested(depth)}}]);

    // Deeper than serde_json's recursion limit: the frame does not parse, and the write still settles.
    let result = client.write("w1", insert_doc(&test_id("d1"), 130)).await;
    assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("invalid_message")), "{result}");

    let result = client.write("w2", insert_doc(&test_id("d2"), 65)).await;
    assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("invalid_row")), "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("\"data\"") && message.contains("64"), "{result}");

    let result = client.write("w3", insert_doc(&test_id("d3"), 64)).await;
    assert_eq!(result["ok"], true, "{result}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/docs", "where": null})).await;
    let snapshot = loop {
        let message = client.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    assert_eq!(snapshot["rows"][0]["id"], test_id("d3"));
    assert_eq!(snapshot["rows"][0]["data"], nested(64));
}

/// The text of `levels` objects with serde_json's `RawValue` token key, each under `inner` arrays. With the `raw_value`
/// feature on, a `Value` parse reads the string of a token key as JSON again, with a new depth limit.
fn token_nested(levels: usize, inner: usize) -> String {
    (0..levels).fold("1".to_owned(), |text, _| {
        let quoted = Value::String(text).to_string();
        format!("{}{{\"$serde_json::private::RawValue\":{quoted}}}{}", "[".repeat(inner), "]".repeat(inner))
    })
}

/// A write frame whose json value is nested about 2 000 deep through the `RawValue` token key does not parse, as a
/// frame nested deeper than 128 does not: `invalid_message`. The server runs on the test thread (2 MiB, the stack of a
/// tokio worker).
#[tokio::test]
async fn a_json_value_nested_through_the_raw_value_token_gets_invalid_message() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let data = token_nested(17, 120);
    let frame = format!(
        r#"{{"t":"write","id":"w1","key":"{}","ops":[{{"op":"insert","collection":"notes/docs","row":{{"id":"{}","data":{data}}}}}]}}"#,
        ferrobase_sync::test_support::fresh_key(),
        test_id("d1")
    );
    assert!(frame.len() <= ferrobase_sync::limits::MAX_FRAME_BYTES, "{} bytes", frame.len());
    client.send_text(frame).await;
    let result = client.next().await;
    assert_eq!((result["t"].clone(), result["error"]["code"].clone()), (json!("writeResult"), json!("invalid_message")), "{result}");
}

/// A json value that is one object with a serde_json token key (`RawValue` or `Number`) is refused with
/// `invalid_message`; the server must not store the JSON or the number of its string in its place. A key that only
/// looks like one is stored as it is.
#[tokio::test]
async fn a_json_value_with_a_serde_json_token_key_gets_invalid_message() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let insert_doc = |id: &str, data: Value| json!([{"op": "insert", "collection": "notes/docs", "row": {"id": id, "data": data}}]);
    let raw = json!({"$serde_json::private::RawValue": "{\"a\":1}"});
    let result = client.write("w1", insert_doc(&test_id("d1"), raw)).await;
    assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("invalid_message")), "{result}");
    let number = json!({"$serde_json::private::Number": "12"});
    let result = client.write("w2", insert_doc(&test_id("d2"), number)).await;
    assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("invalid_message")), "{result}");
    let similar = json!({"$serde_json::private::RawValue ": "{\"a\":1}", "b": {"$serde_json::private::number": "12"}});
    let result = client.write("w3", insert_doc(&test_id("d3"), similar.clone())).await;
    assert_eq!(result["ok"], true, "{result}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/docs", "where": null})).await;
    let snapshot = loop {
        let message = client.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    let stored: Vec<(Value, Value)> =
        snapshot["rows"].as_array().unwrap().iter().map(|row| (row["id"].clone(), row["data"].clone())).collect();
    assert_eq!(stored, vec![(json!(test_id("d3")), similar)]);
}

#[tokio::test]
async fn a_json_value_keeps_its_key_order_and_the_number_text_inside_it() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    // Sent as text, so that the frame has exactly these numbers and this key order.
    client
        .send_text(
            format!(
                r#"{{"t":"write","id":"w1","key":"0123456789abcdef","ops":[{{"op":"insert","collection":"notes/docs","row":{{"id":"{}","data":{{"b":1,"a":1.50}}}}}},{{"op":"insert","collection":"notes/docs","row":{{"id":"{}","data":1.50}}}}]}}"#,
                test_id("d1"),
                test_id("d2")
            ),
        )
        .await;
    let result = client.next().await;
    assert_eq!((result["t"].clone(), result["ok"].clone()), (json!("writeResult"), json!(true)), "{result}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/docs", "where": null})).await;
    let snapshot = loop {
        let message = client.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    // Inside an object or an array a number keeps its text; a json field's top-level number is read as a number.
    assert_eq!(snapshot["rows"][0]["data"].to_string(), r#"{"b":1,"a":1.50}"#);
    assert_eq!(snapshot["rows"][1]["data"].to_string(), "1.5");
}

// ---- Relations: cascaded deletes and set-null updates reach subscribers (data core 1a, Task 10) ----

/// `kids` hides a private kid from all but its owner. No child can be updated or deleted directly.
const RELATIONS: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "parents": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "kids": {
            "fields": {
                "parent": { "type": "relation", "target": "parents", "onDelete": "cascade", "required": true },
                "private": { "type": "bool", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": null, "delete": null
            }
        },
        "toys": {
            "fields": { "parent": { "type": "relation", "target": "parents", "onDelete": "setNull", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "flags": {
            "fields": {
                "parent": { "type": "relation", "target": "parents", "onDelete": "cascade", "required": false },
                "done": { "type": "bool", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

fn add(collection: &str, row: Value) -> Value {
    json!({"op": "insert", "collection": format!("notes/{collection}"), "row": row})
}

fn delete_parent(id: &str) -> Value {
    json!([{"op": "delete", "collection": "notes/parents", "id": id}])
}

async fn subscribe_to(client: &mut Client, id: &str, collection: &str, filter: Value) -> Value {
    client.send(json!({"t": "sub", "id": id, "collection": format!("notes/{collection}"), "where": filter})).await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    snapshot
}

/// The `change` frames up to the `commit` of `seq`, as (sub, event, row id), sorted. Every frame before it must be of that seq.
async fn changes_until_commit(client: &mut Client, seq: u64) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    loop {
        let message = client.next().await;
        if message["t"] == "commit" {
            assert_eq!(message["seq"], seq, "{message}");
            out.sort();
            return out;
        }
        assert_eq!((message["t"].as_str(), message["seq"].as_u64()), (Some("change"), Some(seq)), "{message}");
        let id = if message["event"] == "delete" { &message["id"] } else { &message["row"]["id"] };
        out.push((message["sub"].as_str().unwrap().into(), message["event"].as_str().unwrap().into(), id.as_str().unwrap().into()));
    }
}

fn frame(sub: &str, event: &str, id: &str) -> (String, String, String) {
    (sub.into(), event.into(), id.into())
}

/// Writes `ops` as Alice and returns the commit's sequence number, after Alice's own frames of earlier commits.
async fn write_ok(client: &mut Client, id: &str, ops: Value) -> u64 {
    let result = client.write(id, ops).await;
    assert_eq!(result["ok"], true, "{result}");
    result["seq"].as_u64().unwrap()
}

#[tokio::test]
async fn a_cascaded_delete_reaches_each_subscriber_of_the_child_for_the_rows_it_could_read() {
    let server = start(RELATIONS).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let kid =
        |id: &str, private: bool| add("kids", json!({"id": id, "parent": test_id("p1"), "private": private, "owner": test_id("alice")}));
    let setup = write_ok(
        &mut alice,
        "w1",
        json!([add("parents", json!({"id": test_id("p1")})), kid(&test_id("k1"), false), kid(&test_id("k2"), true)]),
    )
    .await;
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": setup}));
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": setup}));
    assert_eq!(subscribe_to(&mut bob, "b", "kids", Value::Null).await["rows"].as_array().unwrap().len(), 1);
    assert_eq!(subscribe_to(&mut alice, "a", "kids", Value::Null).await["rows"].as_array().unwrap().len(), 2);

    // The client that deletes gets its result and the same frames, all before the commit marker.
    let seq = write_ok(&mut alice, "w2", delete_parent(&test_id("p1"))).await;
    assert_eq!(
        changes_until_commit(&mut alice, seq).await,
        vec![frame("a", "delete", &test_id("k1")), frame("a", "delete", &test_id("k2"))]
    );
    assert_eq!(
        changes_until_commit(&mut bob, seq).await,
        vec![frame("b", "delete", &test_id("k1"))],
        "nothing for a kid Bob could not read"
    );
    bob.expect_nothing_before_pong().await;
}

#[tokio::test]
async fn a_set_null_child_is_an_update_with_the_raised_version_or_a_delete_where_it_leaves_the_filter() {
    let server = start(RELATIONS).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let setup = write_ok(
        &mut alice,
        "w1",
        json!([add("parents", json!({"id": test_id("p1")})), add("toys", json!({"id": test_id("y1"), "parent": test_id("p1")}))]),
    )
    .await;
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": setup}));
    subscribe_to(&mut bob, "all", "toys", Value::Null).await;
    let under_p1 = subscribe_to(&mut bob, "p1", "toys", json!({"parent": {"_eq": test_id("p1")}})).await;
    assert_eq!(under_p1["rows"][0]["id"], test_id("y1"));

    let seq = write_ok(&mut alice, "w2", delete_parent(&test_id("p1"))).await;
    let mut updated = None;
    let mut frames = Vec::new();
    loop {
        let message = bob.next().await;
        if message["t"] == "commit" {
            assert_eq!(message["seq"], seq);
            break;
        }
        assert_eq!(message["seq"], seq, "{message}");
        if message["event"] == "update" {
            updated = Some(message["row"].clone());
        }
        let id = if message["event"] == "delete" { &message["id"] } else { &message["row"]["id"] };
        frames.push(frame(message["sub"].as_str().unwrap(), message["event"].as_str().unwrap(), id.as_str().unwrap()));
    }
    frames.sort();
    assert_eq!(frames, vec![frame("all", "update", &test_id("y1")), frame("p1", "delete", &test_id("y1"))]);
    let row = updated.unwrap();
    assert_eq!((row["parent"].clone(), row["_version"].clone()), (Value::Null, json!(2)), "{row}");
}

#[tokio::test]
async fn a_cascaded_row_that_does_not_convert_is_deleted_for_every_subscriber_of_its_collection() {
    let server = start(RELATIONS).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let setup = write_ok(
        &mut alice,
        "w1",
        json!([add("parents", json!({"id": test_id("p1")})), add("flags", json!({"id": test_id("f1"), "parent": test_id("p1")}))]),
    )
    .await;
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": setup}));
    subscribe_to(&mut bob, "all", "flags", Value::Null).await;
    subscribe_to(&mut bob, "other", "flags", json!({"id": {"_eq": test_id("f2")}})).await;
    // A bool column holding 2, written past the CHECK and outside capture.
    server
        .database
        .behind_the_writer(|conn| {
            conn.execute_batch(
                "PRAGMA ignore_check_constraints = ON; UPDATE notes_flags SET done = 2; PRAGMA ignore_check_constraints = OFF;",
            )
        })
        .unwrap();

    let seq = write_ok(&mut alice, "w2", delete_parent(&test_id("p1"))).await;
    assert_eq!(
        changes_until_commit(&mut bob, seq).await,
        vec![frame("all", "delete", &test_id("f1")), frame("other", "delete", &test_id("f1"))]
    );
}

/// Sends `hello` with `token` and returns the first answer.
async fn hello_error(client: &mut Client, token: &str) -> Value {
    client.send(json!({"t": "hello", "protocol": 9, "token": token})).await;
    client.next().await
}

/// Review M2 (spec 8.10): a read of `hello` (the user, then the sequence number) that a stop round of the WAL ceiling
/// stopped gives `server_busy` with a fixed message, not `storage` with the text of the error. Mutation: the old
/// mapping → the code is `storage` and the message holds "stopped this read".
#[tokio::test]
async fn a_hello_whose_read_a_stop_round_stopped_gets_server_busy_with_a_fixed_message() {
    let server = serve().await;
    for script in [&[true][..], &[false, true]] {
        server.database.script_reads_for_tests(script);
        let mut client = Client::connect_raw(server.port).await;
        let error = hello_error(&mut client, &token("alice")).await;
        assert_eq!(
            (error["t"].as_str(), error["code"].as_str(), error["message"].as_str()),
            (Some("error"), Some("server_busy"), Some("the server is busy; connect again")),
            "{script:?}: {error}"
        );
    }
    let mut client = Client::connect_raw(server.port).await;
    assert_eq!(hello_error(&mut client, &token("alice")).await["t"], "ready");
}

#[tokio::test]
async fn a_hello_with_the_token_of_a_user_not_in_users_gets_invalid_token_and_the_socket_closes() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    let error = hello_error(&mut client, &token("mallory")).await;
    assert_eq!((error["t"].as_str(), error["code"].as_str()), (Some("error"), Some("invalid_token")), "{error}");
    assert_eq!(server.hub.connection_count(), 0);
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(CLOSE_AUTH));
    // Before a hello, the other messages are not_ready.
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    let error = client.next().await;
    assert_eq!((error["code"].as_str(), error["id"].as_str()), (Some("not_ready"), Some("s1")), "{error}");
    client
        .send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": insert(&test_id("n1"), "a", &test_id("mallory"), false)}))
        .await;
    assert_eq!(client.next().await["code"], "not_ready");
    let ready = hello_error(&mut client, &token("alice")).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(server.hub.connection_count(), 1);
}

/// A token that does not verify gets `invalid_token`: a short message, with no control characters and none of the
/// sent text (a token is a secret, and the text can hold a terminal escape), then close 4002.
#[tokio::test]
async fn an_invalid_token_gets_a_short_message_that_holds_none_of_the_sent_text() {
    let server = serve().await;
    let nobody = token("nobody");
    let lower = token("alice").to_lowercase();
    let long = format!("x\n\u{1b}[31m{}", "y".repeat(500));
    let with_escape = format!("test:{long}");
    let refused = [nobody.as_str(), lower.as_str(), long.as_str(), with_escape.as_str(), "alice", "test:", "test:a:b:c:d:e"];
    for sent in refused {
        let mut client = Client::connect_raw(server.port).await;
        let error = hello_error(&mut client, sent).await;
        assert_eq!((error["t"].as_str(), error["code"].as_str()), (Some("error"), Some("invalid_token")), "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(!message.chars().any(char::is_control), "{message:?}");
        assert!(message.chars().count() < 120, "{message:?}");
        assert!(!error.to_string().contains(sent), "the error holds the sent text: {error}");
        assert_eq!(server.hub.connection_count(), 0);
        assert_eq!(client.read_close().await.map(|(code, _)| code), Some(CLOSE_AUTH));
    }
    let mut client = Client::connect_raw(server.port).await;
    let ready = hello_error(&mut client, &token("alice")).await;
    assert_eq!(ready["t"], "ready", "{ready}");
}

#[tokio::test]
async fn a_second_hello_on_a_ready_connection_is_refused_and_keeps_the_first_user() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let error = hello_error(&mut alice, &token("bob")).await;
    assert_eq!((error["code"].as_str(), error.get("id")), (Some("invalid_message"), None), "{error}");
    // The connection still acts as alice: of the `users` rows, only hers has the private field `role`.
    alice.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let snapshot = alice.next().await;
    let with_role: Vec<&Value> =
        snapshot["rows"].as_array().unwrap().iter().filter(|row| row.get("role").is_some()).map(|row| &row["id"]).collect();
    assert_eq!(with_role, vec![&json!(test_id("alice"))], "{snapshot}");
}

/// The whole `users` row of `id` with `role`, as its own user reads it: the defaults of part 1c and the demo marker
/// `demo_package` of section 22b (null: not a demo user).
fn own_users_row(id: &str, role: &str) -> Value {
    json!({
        "id": id, "name": "", "role": role, "email": null, "username": null,
        "email_verified": false, "disabled": false, "superuser": false, "deleted": false, "demo_package": null,
        "_version": 1
    })
}

/// Another user's `users` row as a reader with no manager role reads it: `id`, `name` and `deleted` (spec 1c, 6a).
fn other_users_row(id: &Value) -> Value {
    json!({"id": id, "name": "", "deleted": false, "_version": 1})
}

/// The core `users` rules let a user read the own row and its `role` by `user.id`. A member and an admin must both
/// complete `hello` and read their own `users` row whole with the stored role, and each other row with `id`, `name` and
/// `deleted` only (the test server has no manager roles).
#[tokio::test]
async fn a_sub_to_users_gives_each_row_and_the_role_of_the_caller_only() {
    let server = serve().await;
    server.add_user_with_role(&test_id("carol"), "admin");
    for (user, role) in [(test_id("alice"), "member"), (test_id("carol"), "admin")] {
        let mut client = Client::connect(server.port, &user).await;
        client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
        let snapshot = client.next().await;
        assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
        let rows = snapshot["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "alice, bob and carol: {snapshot}");
        for row in rows {
            let expected = if row["id"] == json!(user) { own_users_row(&user, role) } else { other_users_row(&row["id"]) };
            assert_eq!(row, &expected, "{snapshot}");
        }
    }
}

#[tokio::test]
async fn a_sub_to_users_that_names_another_user_gives_the_id_name_and_deleted_only() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let filter = json!({"id": {"_eq": test_id("bob")}});
    alice.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": filter})).await;
    let snapshot = alice.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    assert_eq!(snapshot["rows"], json!([other_users_row(&json!(test_id("bob")))]), "{snapshot}");
}

#[tokio::test]
async fn a_client_cannot_insert_update_or_delete_a_user() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let attempts = [
        json!([{"op": "insert", "collection": "users", "row": {"id": test_id("carol")}}]),
        json!([{"op": "insert", "collection": "users", "row": {"id": test_id("alice")}}]),
        json!([{"op": "update", "collection": "users", "id": test_id("alice"), "set": {}}]),
        // escalation: a user cannot give herself a role
        json!([{"op": "update", "collection": "users", "id": test_id("alice"), "set": {"role": "admin"}}]),
        json!([{"op": "delete", "collection": "users", "id": test_id("alice")}]),
        json!([{"op": "delete", "collection": "users", "id": test_id("bob")}]),
    ];
    for (n, ops) in attempts.into_iter().enumerate() {
        let result = alice.write(&format!("w{n}"), ops).await;
        // Each signed-in user reads the id and the name of each row of `users` (the core schema of 1c), so a delete of
        // Bob's row is `rule_denied` too: the row exists for alice.
        assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("rule_denied")), "{n}: {result}");
    }
    alice.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let snapshot = alice.next().await;
    let rows = json!([own_users_row(&test_id("alice"), "member"), other_users_row(&json!(test_id("bob")))]);
    assert_eq!(snapshot["rows"], rows, "the rows are unchanged: {snapshot}");
}

#[tokio::test]
async fn a_change_to_a_users_row_reaches_a_subscription_to_users_with_the_fields_of_the_reader() {
    use ferrobase_data::{Change, CollectionName, Commit, OldRow, Value as Data};
    use std::{collections::BTreeMap, sync::Arc};

    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    alice.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    assert_eq!(alice.next().await["t"], "snapshot");
    // A whole row of `users`, as the writer's capture gives it.
    let row = |id: &str, name: &str, version: i64| -> BTreeMap<String, Data> {
        BTreeMap::from([
            ("id".to_string(), Data::Text(id.to_string())),
            ("name".to_string(), Data::Text(name.to_string())),
            ("role".to_string(), Data::Text("member".into())),
            ("email".to_string(), Data::Null),
            ("username".to_string(), Data::Null),
            ("email_verified".to_string(), Data::Bool(false)),
            ("disabled".to_string(), Data::Bool(false)),
            ("superuser".to_string(), Data::Bool(false)),
            ("deleted".to_string(), Data::Bool(false)),
            ("_version".to_string(), Data::Int(version)),
        ])
    };
    let change = |id: &str| Change {
        collection: CollectionName::parse("users").unwrap(),
        old: OldRow::Row(row(id, "", 1)),
        new: Some(row(id, "New", 2)),
        by_record: true,
    };
    let origin = || ferrobase_data::Origin::new(String::new(), None);
    // No client can change a user, so the commits are given to the hub by hand, as the writer thread does.
    let on_commit = server.hub.on_commit();
    // Above the number of the snapshot: the raw SQL of the start moved it with no commit.
    let base = base(&server);
    let commit = |seq, name: &str| Commit {
        seq,
        changes: vec![change(&test_id(name))],
        origin: origin(),
        authority: ferrobase_data::HookAuthority::Full,
    };
    on_commit(Arc::new(commit(base + 1, "bob")));
    let other = alice.next().await;
    assert_eq!(
        (other["t"].as_str(), &other["row"]),
        (Some("change"), &json!({"id": test_id("bob"), "name": "New", "deleted": false, "_version": 2})),
        "{other}"
    );
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 1}));
    on_commit(Arc::new(commit(base + 2, "alice")));
    let own = alice.next().await;
    assert_eq!(
        (own["t"].as_str(), own["row"]["id"].as_str(), own["row"]["role"].as_str()),
        (Some("change"), Some(test_id("alice").as_str()), Some("member")),
        "{own}"
    );
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 2}));
}

// ---- Data core 1b, Task 2: in, user.role, and rules with exists that are not evaluated yet ----

#[tokio::test]
async fn a_filter_with_in_gives_the_rows_in_the_list_and_stays_live() {
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), false)).await;
    alice.write("w2", insert(&test_id("n2"), "b", &test_id("alice"), false)).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let filter = json!({"title": {"_in": ["a", 1, "c"]}});
    let snapshot = subscribe(&mut bob, "s1", filter).await;
    assert_eq!(
        snapshot["rows"].as_array().unwrap().iter().map(|row| row["id"].clone()).collect::<Vec<_>>(),
        [json!(test_id("n1"))],
        "{snapshot}"
    );
    alice.write("w3", insert(&test_id("n3"), "c", &test_id("alice"), false)).await;
    let change = bob.next().await;
    assert_eq!((change["event"].clone(), change["row"]["id"].clone()), (json!("insert"), json!(test_id("n3"))), "{change}");
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 3}));
    alice.write("w4", json!([{"op": "update", "collection": "notes/notes", "id": test_id("n3"), "set": {"title": "d"}}])).await;
    let left = bob.next().await;
    assert_eq!((left["event"].clone(), left["id"].clone()), (json!("delete"), json!(test_id("n3"))), "{left}");
}

#[tokio::test]
async fn a_filter_with_exists_other_or_a_user_value_is_an_invalid_expression() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let filters = [
        json!({"_exists": {"_collection": "notes", "_on": {"owner": test_id("alice")}}}),
        json!({"_not": {"_exists": {"_collection": "notes", "_on": {"owner": {"_field": "owner"}}}}}),
        json!({"owner": {"_eq": {"_other": "owner"}}}),
        json!({"owner": {"_eq": {"_user": "role"}}}),
        json!({"_user": {"id": {"_in": [test_id("alice")]}}}),
    ];
    for (index, filter) in filters.into_iter().enumerate() {
        let id = format!("s{index}");
        let refused = subscribe(&mut client, &id, filter.clone()).await;
        assert_eq!((refused["code"].clone(), refused["id"].clone()), (json!("invalid_expression"), json!(id)), "{filter}: {refused}");
    }
    assert_eq!(subscribe(&mut client, "ok", Value::Null).await["t"], "snapshot", "the connection stays usable");
}

/// `members` is pure; `notes` reads and writes through `exists` on `members`, which Tasks 5 to 7 evaluate.
const WITH_EXISTS: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "members": {
            "fields": { "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": null, "delete": null }
        },
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "user": { "_user": "id" } } } },
                "create": { "_exists": { "_collection": "members", "_on": { "user": { "_user": "id" } } } },
                "update": null,
                "delete": null
            }
        }
    }
}"#;

#[tokio::test]
async fn a_write_under_a_rule_with_exists_is_checked_and_a_sub_whose_read_rule_has_exists_gets_its_rows() {
    let server = start(WITH_EXISTS).await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let joined = alice
        .write("w1", json!([{"op": "insert", "collection": "notes/members", "row": {"id": test_id("m1"), "user": test_id("alice")}}]))
        .await;
    assert_eq!(joined["ok"], true, "{joined}");
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 1}));
    // the read rule has exists: the subscription is served by the queried change feed
    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    let snapshot = alice.next().await;
    assert_eq!((snapshot["t"].clone(), snapshot["rows"].clone()), (json!("snapshot"), json!([])), "{snapshot}");
    // the create rule has exists: alice is a member, so her note is stored, and it reaches her subscription
    let written =
        alice.write("w2", json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "a"}}])).await;
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!(changes_until_commit(&mut alice, base + 2).await, vec![frame("s1", "insert", &test_id("n1"))]);
    // bob is not a member: the same rule denies his note
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let denied = bob.write("w3", json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n2"), "title": "b"}}])).await;
    assert_eq!((denied["ok"].clone(), denied["error"]["code"].clone()), (json!(false), json!("rule_denied")), "{denied}");
    // the connection stays usable, and a collection with pure rules is served
    let members = subscribe_to(&mut alice, "s2", "members", Value::Null).await;
    assert_eq!(members["rows"].as_array().unwrap().len(), 1, "{members}");
}

/// `pay`: `salary` is readable by the owner and an admin, and writable by an admin.
const FIELD_WRITE: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "pay": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true },
                "salary": {
                    "type": "int", "required": false,
                    "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "_user": { "role": { "_eq": "admin" } } }] },
                    "write": { "_user": { "role": { "_eq": "admin" } } }
                }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": null }
        }
    }
}"#;

#[tokio::test]
async fn a_field_write_rule_denies_a_change_of_its_field_with_rule_denied_that_names_the_field() {
    let server = start(FIELD_WRITE).await;
    server.add_user_with_role(&test_id("carol"), "admin");
    let mut carol = Client::connect(server.port, &test_id("carol")).await;
    let row = json!({"id": test_id("p1"), "owner": test_id("alice"), "title": "a", "salary": 100});
    let stored = carol.write("w1", json!([{"op": "insert", "collection": "notes/pay", "row": row}])).await;
    assert_eq!(stored["ok"], true, "{stored}");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let set =
        |salary: i64| json!([{"op": "update", "collection": "notes/pay", "id": test_id("p1"), "set": {"title": "b", "salary": salary}}]);
    // the stored value is no change; another value is denied, and the message names the field, not a value
    let same = alice.write("w2", set(100)).await;
    assert_eq!(same["ok"], true, "{same}");
    let denied = alice.write("w3", set(200)).await;
    assert_eq!((denied["ok"].clone(), denied["error"]["code"].clone()), (json!(false), json!("rule_denied")), "{denied}");
    let message = denied["error"]["message"].as_str().unwrap();
    assert!(message.contains("\"salary\"") && !message.contains("200") && !message.contains("100"), "{message}");
    // bob cannot read salary: the true value is denied too
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let hidden = bob.write("w4", set(100)).await;
    assert_eq!(hidden["error"], denied["error"], "{hidden}");
}

#[tokio::test]
async fn a_sub_beyond_the_limit_gets_too_many_subscriptions_with_its_id_and_an_unsub_frees_a_slot() {
    use ferrobase_sync::server::MAX_SUBSCRIPTIONS;
    let server = serve().await;
    let base = base(&server);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    for i in 0..MAX_SUBSCRIPTIONS {
        let snapshot = subscribe(&mut bob, &format!("s{i}"), Value::Null).await;
        assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    }
    let refused = subscribe(&mut bob, "over", Value::Null).await;
    assert_eq!(
        (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str()),
        (Some("error"), Some("too_many_subscriptions"), Some("over")),
        "{refused}"
    );
    assert!(refused["message"].as_str().unwrap().contains(&MAX_SUBSCRIPTIONS.to_string()), "{refused}");

    // the other subscriptions keep working: each gets the insert, then the commit comes
    alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"), false)).await;
    let mut subs = Vec::new();
    for _ in 0..MAX_SUBSCRIPTIONS {
        let change = bob.next().await;
        assert_eq!((change["t"].as_str(), change["event"].as_str()), (Some("change"), Some("insert")), "{change}");
        subs.push(change["sub"].as_str().unwrap().to_string());
    }
    subs.sort();
    let mut expected: Vec<String> = (0..MAX_SUBSCRIPTIONS).map(|i| format!("s{i}")).collect();
    expected.sort();
    assert_eq!(subs, expected);
    assert_eq!(bob.next().await, json!({"t": "commit", "seq": base + 1}));

    // an unsub frees a slot; the refused id was never live, so it can be used now
    bob.send(json!({"t": "unsub", "id": "s0"})).await;
    let snapshot = subscribe(&mut bob, "over", Value::Null).await;
    assert_eq!((snapshot["t"].as_str(), snapshot["sub"].as_str()), (Some("snapshot"), Some("over")), "{snapshot}");
    let refused = subscribe(&mut bob, "again", Value::Null).await;
    assert_eq!(refused["code"], "too_many_subscriptions", "{refused}");
}

/// A stored value that does not convert makes the snapshot query fail with `storage`. The `error`
/// frame's message names the collection, the field and the problem, never the stored value.
#[tokio::test]
async fn a_storage_error_frame_names_the_collection_and_field_but_no_stored_value() {
    let server = serve().await;
    server
        .database
        .with_writer(|conn| {
            // Text that is not UTF-8 after a readable part; json text that does not parse, written past its CHECK.
            conn.execute(
                "INSERT INTO notes_notes (id, title, private, owner) VALUES (?1, CAST(x'5345435245542d5449544c45ff' AS TEXT), 0, ?2)",
                [test_id("n1"), test_id("alice")],
            )?;
            conn.execute_batch("PRAGMA ignore_check_constraints = ON;")?;
            conn.execute("INSERT INTO notes_docs (id, data) VALUES (?1, 'SECRET-JSON {')", [test_id("d1")])?;
            conn.execute_batch("PRAGMA ignore_check_constraints = OFF;")
        })
        .unwrap()
        .unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for (id, collection, field) in [("s1", "notes/notes", "title"), ("s2", "notes/docs", "data")] {
        client.send(json!({"t": "sub", "id": id, "collection": collection, "where": null})).await;
        let refused = client.next().await;
        assert_eq!(
            (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str()),
            (Some("error"), Some("storage"), Some(id)),
            "{refused}"
        );
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains(&format!("collection \"{collection}\"")) && message.contains(&format!("field \"{field}\"")), "{message}");
        assert!(!message.contains("SECRET"), "the message holds the stored value: {message}");
    }
}

// ---- The filter spelling (Part A): the server reads only the Hasura spelling, protocol 3 ----

/// Five rows of `numbers`: only `n1` holds `a > 1`, `a < 5` and `b = 2`; each other row holds two of them.
async fn numbers(server: &TestServer) -> Client {
    let base = base(server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let rows = [("n1", 3, 2), ("n2", 3, 1), ("n3", 7, 2), ("n4", 1, 2), ("n5", 5, 2)];
    let ops: Vec<Value> = rows
        .iter()
        .map(|(id, a, b)| json!({"op": "insert", "collection": "notes/numbers", "row": {"id": test_id(id), "a": a, "b": b}}))
        .collect();
    assert_eq!(client.write("w1", Value::Array(ops)).await["ok"], true);
    assert_eq!(client.next().await, json!({"t": "commit", "seq": base + 1}));
    client
}

#[tokio::test]
async fn a_filter_in_the_new_form_gets_exactly_the_rows_that_hold_every_comparison() {
    let server = serve().await;
    let base = base(&server);
    let mut client = numbers(&server).await;
    let filter = json!({"a": {"_gt": 1, "_lt": 5}, "b": {"_eq": 2}});
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/numbers", "where": filter})).await;
    let snapshot = client.next().await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "s1", "rows": [{"id": test_id("n1"), "a": 3, "b": 2, "_version": 1}], "seq": base + 1})
    );
}

/// The frame as text: a `json!` value would keep only the last entry of a duplicate key.
async fn refusal(client: &mut Client, frame: &str) -> Value {
    client.send_text(frame.to_string()).await;
    client.next().await
}

#[tokio::test]
async fn a_duplicate_key_in_the_where_of_a_sub_or_an_agg_is_an_invalid_expression() {
    let server = serve().await;
    let mut client = numbers(&server).await;
    let sub = r#"{"t":"sub","id":"s1","collection":"notes/numbers","where":{"a":{"_eq":1},"a":{"_eq":2}}}"#;
    let refused = refusal(&mut client, sub).await;
    assert_eq!(
        (refused["t"].clone(), refused["code"].clone(), refused["id"].clone()),
        (json!("error"), json!("invalid_expression"), json!("s1"))
    );
    assert!(refused["message"].as_str().unwrap().contains(r#"the key "a" appears twice"#), "{refused}");
    let agg = r#"{"t":"agg","id":"g1","collection":"notes/numbers","where":{"b":{"_gt":0,"_gt":1}},"measures":[{"fn":"count","as":"n"}]}"#;
    let refused = refusal(&mut client, agg).await;
    assert_eq!(
        (refused["t"].clone(), refused["code"].clone(), refused["id"].clone()),
        (json!("error"), json!("invalid_expression"), json!("g1"))
    );
    assert!(refused["message"].as_str().unwrap().contains(r#"the key "_gt" appears twice"#), "{refused}");
    let snapshot = subscribe_to(&mut client, "s2", "numbers", json!({"a": {"_eq": 3}})).await;
    assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(2), "the connection stays usable: {snapshot}");
}

#[tokio::test]
async fn eq_null_the_old_form_and_a_user_value_in_a_filter_are_invalid_expressions() {
    let server = serve().await;
    let mut client = numbers(&server).await;
    let cases = [
        (json!({"a": {"_eq": null}}), r#""_eq" cannot take null; use "_is_null""#),
        // The old spelling: "eq" reads as a field name whose value is not an object of operators.
        (json!({"eq": [{"field": "a"}, {"value": 1}]}), r#"the field "eq" takes an object of operators"#),
        (json!({"a": {"_eq": {"_user": "id"}}}), "a filter cannot use a user value"),
        (json!({"_user": {"role": {"_eq": "admin"}}}), "a filter cannot use a user value"),
    ];
    for (index, (filter, message)) in cases.into_iter().enumerate() {
        let id = format!("s{index}");
        client.send(json!({"t": "sub", "id": id, "collection": "notes/numbers", "where": filter})).await;
        let refused = client.next().await;
        assert_eq!((refused["code"].clone(), refused["id"].clone()), (json!("invalid_expression"), json!(id)), "{filter}: {refused}");
        assert!(refused["message"].as_str().unwrap().contains(message), "{filter}: {refused}");
    }
}

/// A number that is not finite fails as the frame is parsed: the whole frame is `invalid_message` (with the
/// frame's id), and the message names no key of the filter (README, "Filters and rules as JSON").
#[tokio::test]
async fn a_number_that_is_not_finite_in_a_where_fails_the_whole_frame() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for number in ["1e400", "-1E+400"] {
        client.send_text(format!(r#"{{"t":"sub","id":"s1","collection":"notes/notes","where":{{"title":{{"_eq":{number}}}}}}}"#)).await;
        let error = client.next().await;
        assert_eq!((error["t"].clone(), error["code"].clone()), (json!("error"), json!("invalid_message")), "{number}: {error}");
        assert_eq!(error["id"], "s1", "{number}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(!message.contains("title") && !message.contains("_eq"), "{number}: {message}");
    }
    assert_eq!(subscribe(&mut client, "s2", Value::Null).await["t"], "snapshot");
}

#[tokio::test]
async fn a_hello_with_protocol_1_to_8_gets_unsupported_protocol() {
    let server = serve().await;
    // Version 4 read a comparison with null as false; version 5 reads it as unknown. Version 6 adds `search` to `sub`,
    // `ready.time`, and the `field` and `reason` of the error of a write. Version 7 adds `build` and `platform` to
    // `hello` and the close 4005. Version 8 adds `call` and `callResult`. Version 9 adds `watch`. No server serves two of
    // them.
    for protocol in [1, 2, 3, 4, 5, 6, 7, 8] {
        let mut client = Client::connect_raw(server.port).await;
        client.send(json!({"t": "hello", "protocol": protocol, "token": token("alice")})).await;
        let error = client.next().await;
        assert_eq!(error["code"], "unsupported_protocol", "{error}");
        assert_eq!(error["supported"], json!({"min": 9, "max": 9}), "{error}");
        // The README quotes this text.
        assert_eq!(error["message"], format!("this server speaks protocol 9 to 9; the client sent protocol {protocol}"), "{error}");
    }
    let (_, ready) = Client::connect_with_protocol(server.port, &test_id("alice"), 9).await;
    assert_eq!((ready["t"].clone(), ready["protocol"].clone()), (json!("ready"), json!(9)), "{ready}");
}

#[tokio::test]
async fn the_limits_of_a_filter_keep_their_codes_and_a_deep_filter_gets_an_error() {
    let server = serve().await;
    let mut client = numbers(&server).await;
    let literals: Vec<i64> = (0..101).collect();
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/numbers", "where": {"a": {"_in": literals}}})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].clone(), refused["id"].clone()), (json!("invalid_expression"), json!("s1")), "{refused}");
    assert!(refused["message"].as_str().unwrap().contains(r#""_in" takes at most 100 literals"#), "{refused}");
    // Nodes as `check` counts them: `_and` is 1; `{"a": {"_neq": n}}` is 3 (the comparison, the field,
    // the literal); `{"a": {"_in": [..]}}` is 2 and 1 for each literal. So `_and` of 84 `_neq` and an
    // `_in` of one literal is 1 + 252 + 3 = 256 nodes, and with two literals it is 257.
    let wide = |literals: Vec<i64>| {
        let mut items: Vec<Value> = (100..184).map(|n| json!({"a": {"_neq": n}})).collect();
        items.push(json!({"a": {"_in": literals}}));
        json!({"_and": items})
    };
    let accepted = subscribe_to(&mut client, "s2", "numbers", wide(vec![3])).await;
    assert_eq!((accepted["t"].clone(), accepted["sub"].clone()), (json!("snapshot"), json!("s2")), "256 nodes: {accepted}");
    client.send(json!({"t": "sub", "id": "s5", "collection": "notes/numbers", "where": wide(vec![3, 4])})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].clone(), refused["id"].clone()), (json!("invalid_expression"), json!("s5")), "257 nodes: {refused}");
    assert!(refused["message"].as_str().unwrap().contains("more than 256 nodes"), "{refused}");
    let deep =
        format!(r#"{{"t":"sub","id":"s3","collection":"notes/numbers","where":{}{{}}{}}}"#, r#"{"_not":"#.repeat(200), "}".repeat(200));
    let refused = refusal(&mut client, &deep).await;
    assert_eq!(
        (refused["t"].clone(), refused["code"].clone(), refused["id"].clone()),
        (json!("error"), json!("invalid_message"), json!("s3")),
        "{refused}"
    );
    let snapshot = subscribe_to(&mut client, "s4", "numbers", json!({"b": {"_eq": 1}})).await;
    assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(1), "the connection stays usable: {snapshot}");
}

/// Fix A, final wave: an operation that changed a row and then failed moves the number with no commit (the raise). The
/// session gets no frame of the raise: a frame of it would put the client's number at the horizon, and the rows that the
/// operation changed would never come; the socket closes with 1012 `data_changed` instead. A write after it with no net
/// change answers the number of the last commit, which the client got as a `commit` frame, not the raised number, which
/// no frame names: a client that settles at `seq >= write.seq` settles it at once. A repeat of its key gets the same
/// number, and so does a write with no op.
#[tokio::test]
async fn a_no_change_write_after_a_raise_answers_the_last_commit_and_the_raise_sends_no_frame() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let note = test_id("n1");
    let written = alice.write("w1", insert(&note, "a", &test_id("alice"), false)).await;
    assert_eq!(written["ok"], true, "{written}");
    let last = written["seq"].as_u64().unwrap();
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": last}));
    let database = server.database.clone();
    let schema = (*database.schema()).clone();
    let failed = ferrobase_spawn::spawn_blocking(move || {
        database.operation(
            move |conn| {
                conn.execute("UPDATE notes_notes SET title = 'raw' WHERE id = ?1", [note]).map_err(|e| e.to_string())?;
                Err::<(), String>("the operation fails after its row change".into())
            },
            ferrobase_data::NextGeneration { schema, access: None },
            || {},
        )
    })
    .await
    .unwrap();
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(server.database.seq().unwrap(), last + 1, "the operation raised");
    assert_eq!(alice.next_or_close().await, Err(Some(1012)), "the raise closes the socket and sends no frame");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let key = ferrobase_sync::test_support::fresh_key();
    let unchanged = json!([{"op": "update", "collection": "notes/notes", "id": test_id("n1"), "set": {"title": "raw"}}]);
    for id in ["w2", "w3"] {
        let answer = alice.write_keyed(id, &key, unchanged.clone()).await;
        assert_eq!((answer["ok"].clone(), answer["seq"].clone()), (json!(true), json!(last)), "{id}: {answer}");
    }
    let empty = alice.write("w4", json!([])).await;
    assert_eq!((empty["ok"].clone(), empty["seq"].clone()), (json!(true), json!(last)), "{empty}");
    alice.expect_nothing_before_pong().await;
}
