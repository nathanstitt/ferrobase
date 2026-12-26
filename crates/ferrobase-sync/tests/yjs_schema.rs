//! A `derived` text field on the wire (plan 2d-3, Task 5, D4 and D6; spec 17): no snapshot or `change` frame holds it,
//! and a write that changes only it still sends a `change`, with the new `_version`.
use ferrobase_data::User;
use ferrobase_sync::test_support::{Client, TestServer, start, test_id};
use serde_json::{Value, json};

/// `docs` as in spec 10.1: every user reads and writes every row; `body` writes its text to the derived `body_text`.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "docs": {
            "fields": {
                "title": { "type": "text", "required": true },
                "body": { "type": "yjs", "required": true, "protectedKeys": [],
                          "text": { "field": "body_text", "from": "xmlFragment:prosemirror" } },
                "body_text": { "type": "text", "required": false, "derived": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

/// A server with the doc `d1`, written by the server with its body text.
async fn serve() -> TestServer {
    let server = start(SCHEMA).await;
    let row = json!({"id": test_id("d1"), "title": "plan", "body": test_id("b1"), "body_text": "the quokka sleeps"});
    server.write_full(json!([{"op": "insert", "collection": "notes/docs", "row": row}])).unwrap();
    server
}

fn update(set: Value) -> Value {
    json!([{"op": "update", "collection": "notes/docs", "id": test_id("d1"), "set": set}])
}

/// The `change` frames up to the `commit` of `seq`, in order.
async fn changes_until_commit(client: &mut Client, seq: u64) -> Vec<Value> {
    let mut out = Vec::new();
    loop {
        let message = client.next().await;
        if message["t"] == "commit" {
            assert_eq!(message["seq"], seq, "{message}");
            return out;
        }
        assert_eq!((message["t"].as_str(), message["seq"].as_u64()), (Some("change"), Some(seq)), "{message}");
        out.push(message);
    }
}

async fn subscribe(client: &mut Client) -> Value {
    client.send(json!({"t": "sub", "id": "s", "collection": "notes/docs", "where": null})).await;
    client.next().await
}

#[tokio::test]
async fn a_derived_field_is_in_no_snapshot_and_no_change() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut client).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    let row = &snapshot["rows"][0];
    assert_eq!((row["title"].clone(), row["body"].clone()), (json!("plan"), json!(test_id("b1"))), "{snapshot}");
    assert!(row.get("body_text").is_none(), "{snapshot}");
    let seq = server.write_full(update(json!({"title": "plan 2", "body_text": "the quokka wakes"}))).unwrap();
    let frames = changes_until_commit(&mut client, seq).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0]["row"]["title"], "plan 2", "{frames:?}");
    assert!(frames[0]["row"].get("body_text").is_none(), "{frames:?}");
    let seq = server.write_as(&alice(), update(json!({"title": "plan 3"}))).unwrap();
    let frames = changes_until_commit(&mut client, seq).await;
    assert!(frames.len() == 1 && frames[0]["row"].get("body_text").is_none(), "{frames:?}");
}

/// `docs` with a field that no one reads (`secret`), so the query path compares rows without `_version`, and a search,
/// whose changes go on the query path.
const RULED: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "docs": {
            "fields": {
                "title": { "type": "text", "required": true },
                "secret": { "type": "text", "required": false, "read": { "title": { "_eq": "never" } } },
                "body": { "type": "yjs", "required": true, "protectedKeys": [],
                          "text": { "field": "body_text", "from": "xmlFragment:prosemirror" } },
                "body_text": { "type": "text", "required": false, "derived": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} },
            "search": { "fields": ["title"], "analyzer": "words", "prefixIndex": true }
        }
    }
}"#;

/// Ruling 62 on the query path.
#[tokio::test]
async fn with_a_field_read_rule_a_search_gets_a_change_of_only_the_derived_field() {
    let server = start(RULED).await;
    let row = json!({"id": test_id("d1"), "title": "plan", "body": test_id("b1"), "body_text": "the quokka sleeps"});
    server.write_full(json!([{"op": "insert", "collection": "notes/docs", "row": row}])).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client
        .send(json!({"t": "sub", "id": "s", "collection": "notes/docs", "where": null, "search": {"text": "plan"},
                     "orderBy": [{"field": "id", "direction": "asc", "nulls": "last"}], "limit": 10}))
        .await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(1), "{snapshot}");
    // The twin: a write of only the field that the user cannot read sends nothing.
    let seq = server.write_full(update(json!({"secret": "s"}))).unwrap();
    assert_eq!(changes_until_commit(&mut client, seq).await, Vec::<Value>::new());
    let seq = server.write_full(update(json!({"body_text": "the quokka wakes"}))).unwrap();
    let frames = changes_until_commit(&mut client, seq).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0]["event"], "update", "{frames:?}");
    assert!(frames[0]["row"].get("body_text").is_none() && frames[0]["row"].get("secret").is_none(), "{frames:?}");
}

#[tokio::test]
async fn a_change_of_only_the_derived_field_sends_a_change_with_no_text() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(subscribe(&mut client).await["t"], "snapshot");
    let seq = server.write_full(update(json!({"body_text": "the quokka wakes"}))).unwrap();
    let frames = changes_until_commit(&mut client, seq).await;
    assert_eq!(frames.len(), 1, "the row changed (spec 17): {frames:?}");
    // The second version of the row: the insert made the first.
    assert!(frames[0]["row"].get("body_text").is_none() && frames[0]["row"]["_version"] == 2, "{frames:?}");
    // The twin: a change of a field that the user reads sends one frame.
    let seq = server.write_full(update(json!({"title": "plan 2"}))).unwrap();
    assert_eq!(changes_until_commit(&mut client, seq).await.len(), 1);
}
