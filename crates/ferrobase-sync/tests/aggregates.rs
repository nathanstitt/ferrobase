//! Aggregates on the wire, part 1 (protocol 2): the `agg` message and its first answer, `aggSnapshot`; the
//! gating by the protocol version of the session; the limits; the id space that a `sub` shares; `unsub`.
use std::time::Duration;

use ferrobase_data::{Group, Hooks, HooksFactory, NoHooks, Scalar, User};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    protocol::{AGGREGATE_PROTOCOL, ClientMessage, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, ServerMessage},
    server::{CLOSE_UNSUPPORTED_PROTOCOL, MAX_AGGREGATES, MAX_SUBSCRIPTIONS},
    test_support::{Client, TestServer, start, start_with_config},
};
use serde_json::{Value, json};

/// `items`: every user reads and writes every row; `secret` is readable by the row's owner only.
/// `drafts`: a row is readable by its owner only.
const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "items": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": false },
                "amount": { "type": "int", "required": false },
                "secret": { "type": "int", "required": false, "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } }
            },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "drafts": {
            "fields": { "owner": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "eq": [{ "field": "owner" }, { "user": "id" }] }, "create": { "and": [] }, "update": null, "delete": null }
        }
    }
}"#;

/// The largest int that a client can hold exactly: 2^53 - 1.
const MAX_INT: i64 = 9_007_199_254_740_991;

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn alice() -> User {
    User { id: "alice".into(), role: "member".into() }
}

async fn serve() -> TestServer {
    start(SCHEMA, no_hooks()).await
}

fn item(id: &str, owner: &str, amount: i64) -> Value {
    json!({"op": "insert", "collection": "notes/items", "row": {"id": id, "owner": owner, "title": format!("t {id}"), "amount": amount, "secret": 7}})
}

/// `agg` of `notes/items`.
fn agg(id: &str, group_by: Value, measures: Value) -> Value {
    let mut message = json!({"t": "agg", "id": id, "collection": "notes/items", "where": null, "measures": measures});
    if !group_by.is_null() {
        message["groupBy"] = group_by;
    }
    message
}

fn count_all(id: &str) -> Value {
    agg(id, Value::Null, json!([{"fn": "count", "as": "n"}]))
}

fn sub(id: &str) -> Value {
    json!({"t": "sub", "id": id, "collection": "notes/items", "where": null})
}

async fn connect_v(server: &TestServer, protocol: u32, user: &str) -> (Client, Value) {
    Client::connect_with_protocol(server.port, user, protocol).await
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

// ---------------------------------------------------------------------------------------------- the JSON

#[test]
fn the_constants_are_protocol_2_with_a_minimum_of_1() {
    assert_eq!((PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, AGGREGATE_PROTOCOL), (2, 1, 2));
    assert_eq!(MAX_AGGREGATES, 16);
}

#[test]
fn agg_parses_from_the_json_of_the_spec() {
    let text = r#"{"t":"agg","id":"a1","collection":"notes/notes","where":{"eq":[{"field":"private"},{"value":false}]},"groupBy":["owner"],"measures":[{"fn":"count","as":"notes"},{"fn":"max","field":"title","as":"last"}]}"#;
    let ClientMessage::Agg { id, collection, r#where, group_by, measures } = serde_json::from_str(text).unwrap() else {
        panic!("not an agg")
    };
    assert_eq!((id.as_str(), collection.as_str()), ("a1", "notes/notes"));
    assert_eq!(r#where, Some(json!({"eq": [{"field": "private"}, {"value": false}]})));
    assert_eq!(group_by, Some(vec!["owner".to_string()]));
    assert_eq!(measures.len(), 2);
    assert_eq!(
        serde_json::to_value(&measures).unwrap(),
        json!([{"fn": "count", "as": "notes"}, {"fn": "max", "field": "title", "as": "last"}])
    );

    let plain = r#"{"t":"agg","id":"a2","collection":"notes/notes","where":null,"measures":[{"fn":"count","as":"all"}]}"#;
    assert!(matches!(
        serde_json::from_str::<ClientMessage>(plain).unwrap(),
        ClientMessage::Agg { r#where: None, group_by: None, measures, .. } if measures.len() == 1
    ));
    let empty_groups =
        r#"{"t":"agg","id":"a2","collection":"notes/notes","where":null,"groupBy":[],"measures":[{"fn":"count","as":"all"}]}"#;
    assert!(
        matches!(serde_json::from_str::<ClientMessage>(empty_groups).unwrap(), ClientMessage::Agg { group_by: Some(groups), .. } if groups.is_empty())
    );
}

#[test]
fn agg_refuses_a_null_a_missing_where_a_missing_key_and_an_unknown_key() {
    let measures = r#""measures":[{"fn":"count","as":"n"}]"#;
    for bad in [
        format!(r#"{{"t":"agg","id":"a","collection":"a/b","where":null,"groupBy":null,{measures}}}"#),
        r#"{"t":"agg","id":"a","collection":"a/b","where":null,"measures":null}"#.to_string(),
        // `where` is a required key; its value may be null.
        format!(r#"{{"t":"agg","id":"a","collection":"a/b",{measures}}}"#),
        r#"{"t":"agg","id":"a","collection":"a/b","where":null}"#.to_string(),
        format!(r#"{{"t":"agg","id":"a","collection":"a/b","where":null,{measures},"limit":5}}"#),
        r#"{"t":"agg","id":"a","collection":"a/b","where":null,"measures":[{"fn":"count","as":"n","x":1}]}"#.to_string(),
        r#"{"t":"agg","id":"a","collection":"a/b","where":null,"measures":[{"fn":"sum","field":null,"as":"n"}]}"#.to_string(),
        r#"{"t":"agg","id":"a","collection":"a/b","where":null,"measures":[{"fn":"median","as":"n"}]}"#.to_string(),
    ] {
        assert!(serde_json::from_str::<ClientMessage>(&bad).is_err(), "{bad}");
    }
}

#[test]
fn agg_snapshot_and_agg_change_serialize_to_the_json_of_the_spec() {
    let group = |key: Vec<Scalar>, values: &[(&str, Scalar)]| Group {
        key,
        values: values.iter().map(|(name, value)| ((*name).to_string(), value.clone())).collect(),
    };
    let snapshot = ServerMessage::AggSnapshot {
        agg: "a1".into(),
        seq: 57,
        groups: vec![
            group(vec![Scalar::Text("alice".into())], &[("last", Scalar::Text("c".into())), ("notes", Scalar::Int(3))]),
            group(vec![Scalar::Null], &[("last", Scalar::Null), ("notes", Scalar::Int(1))]),
        ],
    };
    assert_eq!(
        serde_json::to_string(&snapshot).unwrap(),
        r#"{"t":"aggSnapshot","agg":"a1","seq":57,"groups":[{"key":["alice"],"values":{"last":"c","notes":3}},{"key":[null],"values":{"last":null,"notes":1}}]}"#
    );
    let whole = ServerMessage::AggSnapshot { agg: "a2".into(), seq: 63, groups: vec![group(vec![], &[("all", Scalar::Int(5))])] };
    assert_eq!(
        serde_json::to_string(&whole).unwrap(),
        r#"{"t":"aggSnapshot","agg":"a2","seq":63,"groups":[{"key":[],"values":{"all":5}}]}"#
    );
    let change = ServerMessage::AggChange {
        agg: "a1".into(),
        seq: 63,
        upserts: vec![group(vec![Scalar::Text("carol".into())], &[("last", Scalar::Text("m".into())), ("notes", Scalar::Int(1))])],
        deletes: vec![vec![Scalar::Text("bob".into())]],
    };
    assert_eq!(
        serde_json::to_string(&change).unwrap(),
        r#"{"t":"aggChange","agg":"a1","seq":63,"upserts":[{"key":["carol"],"values":{"last":"m","notes":1}}],"deletes":[["bob"]]}"#
    );
}

#[tokio::test]
async fn a_null_group_by_or_null_measures_on_the_wire_is_invalid_message_with_the_id() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    for message in [
        json!({"t": "agg", "id": "a1", "collection": "notes/items", "where": null, "groupBy": null, "measures": [{"fn": "count", "as": "n"}]}),
        json!({"t": "agg", "id": "a1", "collection": "notes/items", "where": null, "measures": null}),
        json!({"t": "agg", "id": "a1", "collection": "notes/items", "measures": [{"fn": "count", "as": "n"}]}),
    ] {
        client.send(message.clone()).await;
        let answer = client.next().await;
        assert_eq!(
            (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
            (Some("error"), Some("invalid_message"), Some("a1")),
            "{message}: {answer}"
        );
    }
    // Nothing is kept: the id is free.
    client.send(count_all("a1")).await;
    assert_eq!(client.next().await["t"], "aggSnapshot");
}

// ------------------------------------------------------------------------------------ protocol versions

#[tokio::test]
async fn ready_names_the_version_of_the_hello() {
    let server = serve().await;
    let (_one, ready_one) = connect_v(&server, 1, "alice").await;
    assert_eq!(ready_one["protocol"], 1, "{ready_one}");
    let (_two, ready_two) = connect_v(&server, 2, "alice").await;
    assert_eq!(ready_two["protocol"], 2, "{ready_two}");
    // The rest of `ready` does not depend on the version.
    for field in ["seq", "schemaVersion", "session", "limits"] {
        assert_eq!(ready_one[field], ready_two[field], "{field}");
    }
}

#[tokio::test]
async fn protocol_3_is_unsupported_with_the_range_1_to_2() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 3, "userId": "alice"})).await;
    let error = client.next().await;
    assert_eq!(error["code"], "unsupported_protocol", "{error}");
    assert_eq!(error["supported"], json!({"min": 1, "max": 2}), "{error}");
    assert_eq!(client.close_code().await, Some(CLOSE_UNSUPPORTED_PROTOCOL));
}

#[tokio::test]
async fn agg_on_a_version_1_session_is_invalid_message_with_its_id_and_the_session_goes_on() {
    let server = serve().await;
    server.write_as(&alice(), json!([item("i1", "alice", 5)])).unwrap();
    let (mut client, _) = connect_v(&server, 1, "alice").await;
    for message in [count_all("a1"), agg("a2", json!(["secret"]), json!([{"fn": "count", "as": "n"}]))] {
        client.send(message).await;
        let answer = client.next().await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{answer}");
        assert!(answer["id"] == "a1" || answer["id"] == "a2", "{answer}");
        assert!(answer["message"].as_str().unwrap().contains("protocol 2"), "{answer}");
    }
    // Nothing was kept or run: the id is free for a `sub`, and a version-1 `sub` works as before.
    client.send(sub("a1")).await;
    let snapshot = client.next().await;
    assert_eq!((snapshot["t"].as_str(), snapshot["sub"].as_str()), (Some("snapshot"), Some("a1")), "{snapshot}");
    let seq = server.write_as(&alice(), json!([item("i2", "alice", 6)])).unwrap();
    let change = client.next().await;
    assert_eq!(
        (change["t"].as_str(), change["event"].as_str(), change["seq"].as_u64()),
        (Some("change"), Some("insert"), Some(seq)),
        "{change}"
    );
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    assert_eq!(server.hub.sub_queries().running, 0);
}

#[tokio::test]
async fn agg_before_hello_is_not_ready_with_its_id() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(count_all("a1")).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("not_ready"), Some("a1")), "{answer}");
}

#[tokio::test]
async fn agg_with_an_id_over_the_limit_is_invalid_message_with_no_id() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    client.send(count_all(&"x".repeat(129))).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer.get("id")), (Some("invalid_message"), None), "{answer}");
}

// ------------------------------------------------------------------------------------------- the answer

#[tokio::test]
async fn the_snapshot_has_the_groups_of_the_read_transaction_and_its_seq() {
    let server = serve().await;
    let seq = server
        .write_as(&alice(), json!([item("i1", "alice", 5), item("i2", "alice", 7), item("i3", "bob", 1), item("i4", "bob", 2)]))
        .unwrap();
    let (mut client, ready) = connect_v(&server, 2, "alice").await;
    assert_eq!(ready["seq"], seq);
    client
        .send(agg(
            "a1",
            json!(["owner"]),
            json!([{"fn": "count", "as": "n"}, {"fn": "sum", "field": "amount", "as": "total"}, {"fn": "max", "field": "title", "as": "last"}]),
        ))
        .await;
    assert_eq!(
        client.next().await,
        json!({"t": "aggSnapshot", "agg": "a1", "seq": seq, "groups": [
            {"key": ["alice"], "values": {"last": "t i2", "n": 2, "total": 12}},
            {"key": ["bob"], "values": {"last": "t i4", "n": 2, "total": 3}},
        ]})
    );
    // One group with the key [] and no groupBy; a filter narrows it.
    client
        .send(json!({"t": "agg", "id": "a2", "collection": "notes/items", "where": {"eq": [{"field": "owner"}, {"value": "bob"}]},
        "measures": [{"fn": "count", "as": "n"}, {"fn": "avg", "field": "amount", "as": "mean"}]}))
        .await;
    assert_eq!(
        client.next().await,
        json!({"t": "aggSnapshot", "agg": "a2", "seq": seq, "groups": [{"key": [], "values": {"mean": 1.5, "n": 2}}]})
    );
}

#[tokio::test]
async fn the_aggregate_runs_for_the_session_user_not_a_claim() {
    let server = serve().await;
    server
        .write_as(
            &alice(),
            json!([
                {"op": "insert", "collection": "notes/drafts", "row": {"id": "d1", "owner": "alice"}},
                {"op": "insert", "collection": "notes/drafts", "row": {"id": "d2", "owner": "alice"}},
                {"op": "insert", "collection": "notes/drafts", "row": {"id": "d3", "owner": "bob"}},
            ]),
        )
        .unwrap();
    let count = json!({"t": "agg", "id": "a1", "collection": "notes/drafts", "where": null, "measures": [{"fn": "count", "as": "n"}]});
    let (mut a, _) = connect_v(&server, 2, "alice").await;
    let (mut b, _) = connect_v(&server, 2, "bob").await;
    a.send(count.clone()).await;
    b.send(count).await;
    assert_eq!(a.next().await["groups"], json!([{"key": [], "values": {"n": 2}}]));
    assert_eq!(b.next().await["groups"], json!([{"key": [], "values": {"n": 1}}]));
    // A field of the message that names a user is not a field of the message.
    a.send(json!({"t": "agg", "id": "a2", "userId": "bob", "collection": "notes/drafts", "where": null, "measures": [{"fn": "count", "as": "n"}]})).await;
    assert_eq!(a.next().await["code"], "invalid_message");
}

// ----------------------------------------------------------------------------------------------- errors

#[tokio::test]
async fn a_refused_aggregate_gets_its_wire_code_with_its_id_and_keeps_nothing() {
    let server = serve().await;
    server.write_as(&alice(), json!([item("i1", "alice", 5)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let cases = [
        // A field with a read rule cannot be aggregated, for any user.
        ("invalid_aggregate", agg("a1", Value::Null, json!([{"fn": "sum", "field": "secret", "as": "s"}]))),
        ("invalid_aggregate", agg("a1", json!(["secret"]), json!([{"fn": "count", "as": "n"}]))),
        ("invalid_aggregate", agg("a1", Value::Null, json!([{"fn": "sum", "field": "nothing", "as": "s"}]))),
        ("invalid_aggregate", agg("a1", Value::Null, json!([{"fn": "sum", "as": "s"}]))),
        ("invalid_aggregate", agg("a1", Value::Null, json!([]))),
        ("invalid_aggregate", agg("a1", json!(["owner", "title", "amount"]), json!([{"fn": "count", "as": "n"}]))),
        (
            "unknown_collection",
            json!({"t": "agg", "id": "a1", "collection": "notes/nothing", "where": null, "measures": [{"fn": "count", "as": "n"}]}),
        ),
        (
            "unknown_collection",
            json!({"t": "agg", "id": "a1", "collection": "no-slash", "where": null, "measures": [{"fn": "count", "as": "n"}]}),
        ),
        (
            "invalid_expression",
            json!({"t": "agg", "id": "a1", "collection": "notes/items", "where": {"nope": 1}, "measures": [{"fn": "count", "as": "n"}]}),
        ),
        (
            "invalid_expression",
            json!({"t": "agg", "id": "a1", "collection": "notes/items", "where": {"eq": [{"field": "nothing"}, {"value": 1}]}, "measures": [{"fn": "count", "as": "n"}]}),
        ),
    ];
    for (code, message) in cases {
        client.send(message.clone()).await;
        let answer = client.next().await;
        assert_eq!(
            (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
            (Some("error"), Some(code), Some("a1")),
            "{message}: {answer}"
        );
    }
    // The hidden field's name is in the message; no row value is.
    client.send(agg("a1", Value::Null, json!([{"fn": "sum", "field": "secret", "as": "s"}]))).await;
    let answer = client.next().await;
    assert!(answer["message"].as_str().unwrap().contains("secret"), "{answer}");
    assert!(!answer["message"].as_str().unwrap().contains('7'), "{answer}");
    // Nothing was kept: the same id serves a valid aggregate, and the connection holds one aggregate.
    client.send(count_all("a1")).await;
    assert_eq!(client.next().await["t"], "aggSnapshot");
    client.send(count_all("a1")).await;
    assert_eq!(client.next().await["code"], "invalid_message", "the live aggregate holds the id");
}

#[tokio::test]
async fn more_than_1000_groups_is_too_many_groups() {
    let server = serve().await;
    for chunk in 0..6 {
        let ops: Vec<Value> =
            (0..200).map(|index| item(&format!("i{chunk}-{index}"), &format!("o{:04}", chunk * 200 + index), 1)).collect();
        // 1200 owners: more than the limit of groups.
        server.write_as(&alice(), Value::Array(ops)).unwrap();
    }
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    client.send(agg("a1", json!(["owner"]), json!([{"fn": "count", "as": "n"}]))).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("too_many_groups"), Some("a1")), "{answer}");
    // Nothing was kept: a filter that leaves 5 groups is answered under the same id.
    client
        .send(json!({"t": "agg", "id": "a1", "collection": "notes/items", "where": {"in": [{"field": "owner"}, [{"value": "o0000"}, {"value": "o0001"}, {"value": "o0002"}, {"value": "o0003"}, {"value": "o0004"}]]},
            "groupBy": ["owner"], "measures": [{"fn": "count", "as": "n"}]}))
        .await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "aggSnapshot", "{answer}");
    assert_eq!(answer["groups"].as_array().unwrap().len(), 5, "{answer}");
}

#[tokio::test]
async fn a_sum_past_the_largest_exact_int_is_aggregate_overflow_and_names_the_measure_only() {
    let server = serve().await;
    server.write_as(&alice(), json!([item("i1", "alice", MAX_INT), item("i2", "alice", MAX_INT)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    client.send(agg("a1", Value::Null, json!([{"fn": "sum", "field": "amount", "as": "total"}]))).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("aggregate_overflow"), Some("a1")), "{answer}");
    let text = answer["message"].as_str().unwrap();
    assert!(text.contains("total") && !text.contains(&MAX_INT.to_string()), "{answer}");
    // The same rows give a count.
    client.send(count_all("a1")).await;
    assert_eq!(client.next().await["groups"], json!([{"key": [], "values": {"n": 2}}]));
}

// ------------------------------------------------------------------------------------ ids and limits

#[tokio::test]
async fn aggregates_and_subscriptions_share_one_id_space() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    client.send(sub("x")).await;
    assert_eq!(client.next().await["t"], "snapshot");
    client.send(count_all("y")).await;
    assert_eq!(client.next().await["t"], "aggSnapshot");

    // An agg with the id of a live sub, a sub with the id of a live agg, and a repeat of each.
    for (message, id) in [(count_all("x"), "x"), (sub("y"), "y"), (count_all("y"), "y"), (sub("x"), "x")] {
        client.send(message.clone()).await;
        let answer = client.next().await;
        assert_eq!(
            (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
            (Some("error"), Some("invalid_message"), Some(id)),
            "{message}: {answer}"
        );
        assert!(answer["message"].as_str().unwrap().contains("exists already"), "{answer}");
    }
    // The refusals changed nothing: both are still live. A write reaches the sub `x`.
    let seq = server.write_as(&alice(), json!([item("i1", "alice", 1)])).unwrap();
    let change = client.next().await;
    assert_eq!((change["t"].as_str(), change["sub"].as_str(), change["seq"].as_u64()), (Some("change"), Some("x"), Some(seq)), "{change}");
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));

    // `unsub` ends either, and the id is free for the other kind.
    client.send(json!({"t": "unsub", "id": "y"})).await;
    client.send(sub("y")).await;
    assert_eq!(client.next().await["t"], "snapshot");
    client.send(json!({"t": "unsub", "id": "x"})).await;
    client.send(count_all("x")).await;
    assert_eq!(client.next().await["t"], "aggSnapshot");
}

#[tokio::test]
async fn the_17th_aggregate_is_too_many_aggregates_and_unsub_frees_a_place() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    for index in 0..MAX_AGGREGATES {
        client.send(count_all(&format!("a{index}"))).await;
        assert_eq!(client.next().await["t"], "aggSnapshot", "{index}");
    }
    client.send(count_all("late")).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("too_many_aggregates"), Some("late")), "{answer}");
    // The refusal kept nothing: `late` is a free id, and a `sub` is not limited by the aggregates.
    client.send(sub("late")).await;
    assert_eq!(client.next().await["t"], "snapshot");
    client.send(json!({"t": "unsub", "id": "late"})).await;
    // A place that `unsub` of an aggregate frees.
    client.send(json!({"t": "unsub", "id": "a3"})).await;
    client.send(count_all("late")).await;
    assert_eq!(client.next().await["t"], "aggSnapshot");
    client.send(count_all("later")).await;
    assert_eq!(client.next().await["code"], "too_many_aggregates");
}

#[tokio::test]
async fn ninety_nine_subscriptions_and_one_aggregate_fill_the_subscription_limit() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    for index in 0..MAX_SUBSCRIPTIONS - 1 {
        client.send(sub(&format!("s{index}"))).await;
        assert_eq!(client.next().await["t"], "snapshot", "{index}");
    }
    client.send(count_all("a0")).await;
    assert_eq!(client.next().await["t"], "aggSnapshot");
    // 100 places are taken: an aggregate and a `sub` are both refused with the subscription limit.
    for message in [count_all("a1"), sub("s99")] {
        client.send(message.clone()).await;
        let answer = client.next().await;
        assert_eq!(answer["code"], "too_many_subscriptions", "{message}: {answer}");
    }
    // `unsub` of the aggregate frees the place.
    client.send(json!({"t": "unsub", "id": "a0"})).await;
    client.send(sub("s99")).await;
    assert_eq!(client.next().await["t"], "snapshot");
    // 100 subscriptions: the same for an aggregate.
    client.send(count_all("a1")).await;
    assert_eq!(client.next().await["code"], "too_many_subscriptions");
}

#[tokio::test]
async fn an_agg_takes_a_token_of_the_message_bucket() {
    let limits = Limits { rate_per_second: 0, rate_burst: 4, ..Limits::default() };
    let server = start_with_config(SCHEMA, no_hooks(), HubConfig { limits, ..HubConfig::default() }).await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    // `hello` took one of 4: three aggregates, then the bucket is empty.
    for index in 0..3 {
        client.send(count_all(&format!("a{index}"))).await;
        assert_eq!(client.next().await["t"], "aggSnapshot", "{index}");
    }
    client.send(count_all("a3")).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("rate_limited"), Some("a3")), "{answer}");
    // `unsub` and `ping` are never refused.
    client.send(json!({"t": "unsub", "id": "a0"})).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
}

// ------------------------------------------------------------------------- the permit and the pending slot

/// An `agg` waits for a permit of the queries of `sub`, as a `sub` does, and the connection keeps reading:
/// a `ping` gets its `pong` at once, a later client frame waits its turn, and a commit is queued.
#[tokio::test]
async fn an_agg_waits_for_a_permit_while_a_ping_gets_a_pong_and_the_other_frames_wait_in_order() {
    let server = serve().await;
    server.write_as(&alice(), json!([item("i1", "alice", 5)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(count_all("a1")).await;
    until("the agg waits for its permit", || server.hub.sub_queries().waiting == 1).await;
    assert_eq!(server.hub.sub_queries().running, 0);
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    client.send(sub("s1")).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    let seq = server.write_as(&alice(), json!([item("i2", "alice", 6)])).unwrap();
    until("the commit is queued", || server.hub.sub_queries().queued_commits == 1).await;
    drop(permits);
    // The aggregate answers first; then the queued commit, then the `sub` that came after the `agg`.
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["agg"].as_str()), (Some("aggSnapshot"), Some("a1")), "{answer}");
    assert!(answer["seq"].as_u64().unwrap() >= 1);
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    let snapshot = client.next().await;
    assert_eq!((snapshot["t"].as_str(), snapshot["sub"].as_str()), (Some("snapshot"), Some("s1")), "{snapshot}");
    assert_eq!(snapshot["rows"].as_array().unwrap().len(), 2);
    assert_eq!(server.hub.sub_queries().queued_commits, 0);
}

/// One pending slot for `sub` and `agg` together: the queries of both count in the same `SubQueries`.
#[tokio::test]
async fn the_queries_of_agg_and_sub_run_under_the_same_permits() {
    let server = serve().await;
    let (mut one, _) = connect_v(&server, 2, "alice").await;
    let (mut two, _) = connect_v(&server, 2, "bob").await;
    let permits = server.hub.hold_sub_permits().await;
    one.send(count_all("a1")).await;
    two.send(sub("s1")).await;
    until("both wait", || server.hub.sub_queries().waiting == 2).await;
    drop(permits);
    assert_eq!(one.next().await["t"], "aggSnapshot");
    assert_eq!(two.next().await["t"], "snapshot");
    let counts = server.hub.sub_queries();
    assert_eq!((counts.waiting, counts.running), (0, 0));
}

/// A connection that ends while its `agg` waits gives its permit back and leaves nothing behind.
#[tokio::test]
async fn an_agg_that_waits_when_its_connection_ends_leaves_no_wait_behind() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(count_all("a1")).await;
    until("the agg waits", || server.hub.sub_queries().waiting == 1).await;
    drop(client);
    until("the connection ends", || server.hub.connection_count() == 0).await;
    assert_eq!(server.hub.sub_queries().waiting, 0);
    drop(permits);
    let (mut other, _) = connect_v(&server, 2, "alice").await;
    other.send(count_all("a1")).await;
    assert_eq!(other.next().await["t"], "aggSnapshot");
}
