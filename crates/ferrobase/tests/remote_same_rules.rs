//! Spec test 16 (plan remote-cli-1, Task 14, S1): one table of cases gives the same result over the sync socket (an
//! API token in `hello`) and over the v1 HTTP API with the same token.

use std::collections::BTreeSet;

use ferrobase_sync::test_support::{Client, test_id};
use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, request, write_request};

/// The result of a write: `ok`, or the error code.
fn outcome_of_socket(answer: &Value) -> String {
    if answer["ok"] == true { "ok".to_owned() } else { answer["error"]["code"].as_str().unwrap_or("no code").to_owned() }
}

/// The result of an HTTP write: `ok` for 200, or the error code.
fn outcome_of_http((status, answer): (u16, Value)) -> String {
    if status == 200 { "ok".to_owned() } else { answer["error"]["code"].as_str().unwrap_or("no code").to_owned() }
}

/// The ids of the items with `id` that a socket `sub` with `where` gives.
async fn socket_ids(client: &mut Client, sub: &str, id: &str) -> BTreeSet<String> {
    client.send(json!({"t": "sub", "id": sub, "collection": "rmt/items", "where": {"id": {"_eq": id}}})).await;
    let answer = client.answer_of(sub).await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    let rows = answer["rows"].as_array().unwrap_or_else(|| panic!("a snapshot has rows: {answer}"));
    rows.iter().map(|row| row["id"].as_str().expect("an id").to_owned()).collect()
}

/// The ids of the items with `id` that `records/query` gives to `token`.
fn http_ids(app: &RemoteApp, token: &str, id: &str) -> BTreeSet<String> {
    let body = json!({"collection": "rmt/items", "where": {"id": {"_eq": id}}});
    let (status, page) = request(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(token), Some(&body));
    assert_eq!(status, 200, "{page}");
    let records = page["records"].as_array().unwrap_or_else(|| panic!("no records: {page}"));
    records.iter().map(|record| record["id"].as_str().expect("an id").to_owned()).collect()
}

/// S1: a read of another user's item (no row on each path; twin: the owner reads it on each path), a write of `secret`
/// by the owner, an update of another user's item, a guard refusal, and a write with a `read` token give the same
/// result on the socket and over HTTP.
#[tokio::test(flavor = "multi_thread")]
async fn the_socket_and_http_give_the_same_result() {
    let app = RemoteApp::start();
    let port = app.server.port();
    let ann_item = app.touch("ann", 1).await.into_iter().next().expect("an item of ann");
    let ann = app.scoped_token("ann", &["read", "write"]);
    let bob = app.scoped_token("bob", &["read", "write"]);
    let bob_reader = app.scoped_token("bob", &["read"]);
    let (mut ann_socket, _) = Client::connect_with_token(port, &ann).await;
    let (mut bob_socket, _) = Client::connect_with_token(port, &bob).await;
    let (mut reader_socket, _) = Client::connect_with_token(port, &bob_reader).await;

    assert_eq!(socket_ids(&mut bob_socket, "s-read", &ann_item).await, BTreeSet::new(), "socket: a read of another user's item");
    assert_eq!(http_ids(&app, &bob, &ann_item), BTreeSet::new(), "http: a read of another user's item");
    assert_eq!(socket_ids(&mut ann_socket, "s-own", &ann_item).await, BTreeSet::from([ann_item.clone()]), "socket: the owner");
    assert_eq!(http_ids(&app, &ann, &ann_item), BTreeSet::from([ann_item.clone()]), "http: the owner");

    let bob_insert = |name: &str, title: &str| json!([{"op": "insert", "collection": "rmt/items", "row": {"id": test_id(name), "title": title, "owner": RemoteApp::user_id("bob")}}]);
    let cases: Vec<(&str, &str, Value, Value)> = vec![
        (
            "a write of secret by the owner",
            "ann",
            json!([{"op": "update", "collection": "rmt/items", "id": ann_item, "set": {"secret": "s1-socket"}}]),
            json!([{"op": "update", "collection": "rmt/items", "id": ann_item, "set": {"secret": "s1-http"}}]),
        ),
        (
            "an update of another user's item",
            "bob",
            json!([{"op": "update", "collection": "rmt/items", "id": ann_item, "set": {"title": "bob"}}]),
            json!([{"op": "update", "collection": "rmt/items", "id": ann_item, "set": {"title": "bob"}}]),
        ),
        ("a guard refusal", "bob", bob_insert("s1-guard-ws", "guard-no"), bob_insert("s1-guard-web", "guard-no")),
        ("a write with a read token", "reader", bob_insert("s1-read-ws", "s1"), bob_insert("s1-read-web", "s1")),
    ];
    let mut results = Vec::new();
    for (index, (case, who, socket_ops, http_ops)) in cases.into_iter().enumerate() {
        let (socket, token) = match who {
            "ann" => (&mut ann_socket, &ann),
            "bob" => (&mut bob_socket, &bob),
            _ => (&mut reader_socket, &bob_reader),
        };
        let socket_answer = socket.write(&format!("w{index}"), socket_ops).await;
        let over_socket = outcome_of_socket(&socket_answer);
        let key = format!("s1-case-key-{index:04}");
        let (status, http_answer) = write_request(app.url(), token, Some(&key), &json!({"ops": http_ops}));
        // No answer shows the field that no user reads: not the value of the hook, nor a value that a case wrote.
        for answer in [&socket_answer, &http_answer] {
            let text = answer.to_string();
            assert!(!text.contains("\"secret\"") && !text.contains("s1-") && !text.contains("hidden-"), "{case}: {text}");
        }
        let over_http = outcome_of_http((status, http_answer));
        assert_eq!(over_socket, over_http, "{case}");
        results.push((case, over_http));
    }
    // The results themselves, so that a case that passes on both paths by mistake does not pass the test.
    let expected = vec![
        ("a write of secret by the owner", "ok".to_owned()),
        ("an update of another user's item", "not_found".to_owned()),
        ("a guard refusal", "rejected".to_owned()),
        ("a write with a read token", "insufficient_scope".to_owned()),
    ];
    assert_eq!(results, expected);
}
