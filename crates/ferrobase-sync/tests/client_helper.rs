//! The test client itself: a helper that reads ahead must give the frames that it did not use in arrival order.
use ferrobase_data::{Hooks, HooksFactory, NoHooks};
use ferrobase_sync::test_support::{Client, fresh_key, start, test_id};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 5,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn insert(id: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(id), "title": "t"}}])
}

/// The answer of `write_keyed` is in the backlog with frames before and after it: the frames that it leaves come out in
/// arrival order. The server answers the writes of one connection in the order that they came, so the result of `w0`
/// comes before the result of `w2`, and the commits come in rising order.
#[tokio::test]
async fn write_keyed_leaves_the_backlog_in_arrival_order() {
    let server = start(SCHEMA, no_hooks()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    // Three writes with no read between them, then a fourth whose helper reads (and keeps) the frames of the first three.
    for n in 0..3 {
        client.send(json!({"t": "write", "id": format!("w{n}"), "key": fresh_key(), "ops": insert(&format!("n{n}"))})).await;
    }
    let fourth = client.write("w3", insert("n3")).await;
    let fourth_seq = fourth["seq"].as_u64().expect("the result of w3");
    // The result of `w1` is in the backlog, after the result of `w0` and before the result of `w2`.
    let again = client.write("w1", insert("n4")).await;
    assert_eq!(again["seq"].as_u64(), Some(fourth_seq - 2), "the backlog's result of w1: {again}");
    let mut frames = Vec::new();
    let mut last_commit = 0;
    // The frames up to the commit of the fifth write (n4), which comes last.
    while last_commit < fourth_seq + 1 {
        let frame = client.next().await;
        if frame["t"] == "commit" {
            last_commit = frame["seq"].as_u64().expect("a commit has a seq");
        }
        frames.push(frame);
    }
    let result_of = |id: &str| frames.iter().position(|frame| frame["t"] == "writeResult" && frame["id"] == id);
    let (w0, w2) = (result_of("w0").expect("the result of w0"), result_of("w2").expect("the result of w2"));
    assert!(w0 < w2, "the frames came out of order: {frames:?}");
    let commits: Vec<u64> = frames.iter().filter(|frame| frame["t"] == "commit").filter_map(|frame| frame["seq"].as_u64()).collect();
    assert!(commits.is_sorted(), "the commits came out of order: {commits:?}");
}
