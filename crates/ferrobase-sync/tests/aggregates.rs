//! Aggregates on the wire (protocol 2). Part 1: the `agg` message and its first answer, `aggSnapshot`; the
//! gating by the protocol version of the session; the limits; the id space that a `sub` shares; `unsub`.
//! Part 2: live aggregates: `aggChange` after commits, the bound of one query per interval, the end of an
//! aggregate that passes a limit, and the order of the frames.
//!
//! The tests run on tokio's current-thread runtime: `TestServer::write_as` blocks that thread until the
//! commit. No test waits for a time: a live test waits for an `aggChange` of a known number, or for the
//! `commit` frame of the last write, then `Hub::aggregates_settled`, then a `ping` and its `pong`.
use std::{collections::BTreeMap, time::Duration};

use ferrobase_data::{Group, Hooks, HooksFactory, NoHooks, Scalar, User};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    protocol::{AGGREGATE_PROTOCOL, ClientMessage, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, ServerMessage},
    server::{CLOSE_UNSUPPORTED_PROTOCOL, MAX_AGGREGATES, MAX_SUBSCRIPTIONS},
    test_support::{Client, Held, PROJECTS_SCHEMA, TestServer, start_with_aggregate_interval, start_with_config},
};
use futures_util::FutureExt;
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

/// A server whose aggregates run again only after an hour: the tests of part 1 see no `aggChange`.
async fn serve() -> TestServer {
    start_with_aggregate_interval(SCHEMA, no_hooks(), Duration::from_secs(3600)).await
}

/// A server whose dirty aggregates run again at the first free turn of their connection's loop.
async fn serve_live() -> TestServer {
    start_with_aggregate_interval(SCHEMA, no_hooks(), Duration::ZERO).await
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

// ------------------------------------------------------------------------ part 2: live aggregates

/// The groups that a client holds for one aggregate: an `aggSnapshot` replaces them, an `aggChange` upserts
/// its groups and removes its deletes. The `seq` of the frames of one aggregate rises.
#[derive(Debug, Default)]
struct HeldGroups {
    seq: u64,
    groups: BTreeMap<String, Value>,
}

impl HeldGroups {
    fn apply(&mut self, frame: &Value) {
        let seq = frame["seq"].as_u64().expect("a seq");
        match frame["t"].as_str() {
            Some("aggSnapshot") => {
                self.groups =
                    frame["groups"].as_array().unwrap().iter().map(|group| (group["key"].to_string(), group["values"].clone())).collect();
            }
            Some("aggChange") => {
                assert!(seq > self.seq, "the seq of an aggChange rises: {} then {frame}", self.seq);
                for group in frame["upserts"].as_array().unwrap() {
                    self.groups.insert(group["key"].to_string(), group["values"].clone());
                }
                for key in frame["deletes"].as_array().unwrap() {
                    assert!(self.groups.remove(&key.to_string()).is_some(), "a delete of a group that the client holds: {frame}");
                }
            }
            _ => panic!("not a frame of an aggregate: {frame}"),
        }
        self.seq = seq;
    }

    /// The groups as the JSON of a snapshot's `groups`, in the client's key order.
    fn json(&self) -> BTreeMap<String, Value> {
        self.groups.clone()
    }
}

/// The groups of an `aggSnapshot` frame, keyed as `HeldGroups` keys them.
fn groups_of(snapshot: &Value) -> BTreeMap<String, Value> {
    assert_eq!(snapshot["t"], "aggSnapshot", "{snapshot}");
    snapshot["groups"].as_array().unwrap().iter().map(|group| (group["key"].to_string(), group["values"].clone())).collect()
}

/// Sends `agg` and returns the groups of its snapshot as held groups.
async fn start_agg(client: &mut Client, message: Value) -> HeldGroups {
    client.send(message).await;
    let snapshot = client.next().await;
    let mut held = HeldGroups::default();
    held.apply(&snapshot);
    held
}

/// Waits, with a guard of 20 seconds, until no aggregate of the hub is dirty or running.
async fn settled(server: &TestServer) {
    tokio::time::timeout(Duration::from_secs(20), server.hub.aggregates_settled()).await.expect("the aggregates did not settle");
}

/// Reads frames until the `commit` frame of `seq`, then waits for the aggregates to settle, then sends a
/// `ping` and reads until its `pong`. Returns every frame read before the `pong`, the commits included.
async fn read_until_quiet(server: &TestServer, client: &mut Client, seq: u64) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = client.next().await;
        let done = frame["t"] == "commit" && frame["seq"].as_u64() == Some(seq);
        frames.push(frame);
        if done {
            break;
        }
    }
    settled(server).await;
    client.send(json!({"t": "ping"})).await;
    loop {
        let frame = client.next().await;
        if frame == json!({"t": "pong"}) {
            return frames;
        }
        frames.push(frame);
    }
}

/// The `aggChange` frames of `frames`.
fn changes(frames: &[Value]) -> Vec<&Value> {
    frames.iter().filter(|frame| frame["t"] == "aggChange").collect()
}

fn update_item(id: &str, set: Value) -> Value {
    json!({"op": "update", "collection": "notes/items", "id": id, "set": set})
}

fn delete_item(id: &str) -> Value {
    json!({"op": "delete", "collection": "notes/items", "id": id})
}

fn by_owner(id: &str) -> Value {
    agg(id, json!(["owner"]), json!([{"fn": "count", "as": "n"}, {"fn": "sum", "field": "amount", "as": "total"}]))
}

/// The client's groups equal a fresh query: the snapshot of a new `agg` with the same request.
async fn assert_fresh(client: &mut Client, held: &HeldGroups, request: Value) {
    client.send(request).await;
    assert_eq!(held.json(), groups_of(&client.next().await), "the client's groups and a fresh query");
}

/// An insert, an update and a delete each give one `aggChange` with the groups that changed: a new group,
/// a group whose values changed, the key of a group that emptied. The frame comes after the commit's
/// `commit` frame, with the number of the query, which reads that commit.
#[tokio::test]
async fn insert_update_and_delete_give_the_groups_that_changed() {
    let server = serve_live().await;
    server.write_as(&alice(), json!([item("i1", "alice", 5), item("i2", "alice", 7), item("i3", "bob", 1)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let mut held = start_agg(&mut client, by_owner("a1")).await;

    let cases = [
        (json!([item("i4", "carol", 3)]), json!([{"key": ["carol"], "values": {"n": 1, "total": 3}}]), json!([])),
        (json!([update_item("i1", json!({"amount": 10}))]), json!([{"key": ["alice"], "values": {"n": 2, "total": 17}}]), json!([])),
        (json!([delete_item("i3")]), json!([]), json!([["bob"]])),
        (
            json!([update_item("i4", json!({"owner": "dave"})), item("i5", "alice", 1)]),
            json!([{"key": ["alice"], "values": {"n": 3, "total": 18}}, {"key": ["dave"], "values": {"n": 1, "total": 3}}]),
            json!([["carol"]]),
        ),
    ];
    for (ops, upserts, deletes) in cases {
        let seq = server.write_as(&alice(), ops.clone()).unwrap();
        assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}), "{ops}");
        let change = client.next().await;
        assert_eq!(change, json!({"t": "aggChange", "agg": "a1", "seq": seq, "upserts": upserts, "deletes": deletes}), "{ops}");
        held.apply(&change);
    }
    assert_fresh(&mut client, &held, by_owner("fresh")).await;
}

/// A commit that changes rows but no group's values runs the query and sends nothing; so does a commit of a
/// field that the aggregate does not read. A commit of another collection runs no query.
#[tokio::test]
async fn a_change_that_changes_no_group_gives_no_frame() {
    let server = serve_live().await;
    server.write_as(&alice(), json!([item("i1", "alice", 5), item("i2", "bob", 5)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let held = start_agg(&mut client, by_owner("a1")).await;
    // The title is not grouped or measured; the swap of the owners of two rows of the same amount keeps
    // each group's values.
    for ops in [
        json!([update_item("i1", json!({"title": "other"}))]),
        json!([update_item("i1", json!({"owner": "bob"})), update_item("i2", json!({"owner": "alice"}))]),
    ] {
        let runs = server.hub.aggregate_queries();
        let seq = server.write_as(&alice(), ops.clone()).unwrap();
        assert_eq!(read_until_quiet(&server, &mut client, seq).await, [json!({"t": "commit", "seq": seq})], "{ops}");
        assert_eq!(server.hub.aggregate_queries(), runs + 1, "the commit made the aggregate run once: {ops}");
    }
    let runs = server.hub.aggregate_queries();
    let seq =
        server.write_as(&alice(), json!([{"op": "insert", "collection": "notes/drafts", "row": {"id": "d1", "owner": "alice"}}])).unwrap();
    assert_eq!(read_until_quiet(&server, &mut client, seq).await, [json!({"t": "commit", "seq": seq})]);
    assert_eq!(server.hub.aggregate_queries(), runs, "no query for a commit of another collection");
    assert_fresh(&mut client, &held, by_owner("fresh")).await;
}

/// The bound: with an interval of an hour, 1000 commits after the snapshot run no live query. With an
/// interval of 0 the change comes (the test above).
#[tokio::test]
async fn with_an_interval_of_an_hour_1000_commits_run_no_query() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    start_agg(&mut client, count_all("a1")).await;
    let mut last = 0;
    for index in 0..1000 {
        last = server.write_as(&alice(), json!([item(&format!("i{index}"), "alice", 1)])).unwrap();
    }
    loop {
        let frame = client.next().await;
        assert_eq!(frame["t"], "commit", "{frame}");
        if frame["seq"].as_u64() == Some(last) {
            break;
        }
    }
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    assert_eq!(server.hub.aggregate_queries(), 0);
    assert!(server.hub.aggregates_settled().now_or_never().is_none(), "the aggregate is dirty");
}

/// A sum that passes the largest exact int after a commit ends the live aggregate with `aggregate_overflow`
/// and its id; the id and the place are free after it.
#[tokio::test]
async fn a_live_sum_past_the_largest_exact_int_ends_the_aggregate() {
    let server = serve_live().await;
    server.write_as(&alice(), json!([item("i1", "alice", MAX_INT)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    start_agg(&mut client, agg("a1", Value::Null, json!([{"fn": "sum", "field": "amount", "as": "total"}]))).await;
    let seq = server.write_as(&alice(), json!([item("i2", "alice", 1)])).unwrap();
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    let ended = client.next().await;
    assert_eq!(
        (ended["t"].as_str(), ended["code"].as_str(), ended["id"].as_str()),
        (Some("error"), Some("aggregate_overflow"), Some("a1")),
        "{ended}"
    );
    settled(&server).await;
    // The aggregate is gone: a later commit sends nothing for it, and its id is free.
    let seq = server.write_as(&alice(), json!([item("i3", "alice", 1)])).unwrap();
    assert_eq!(read_until_quiet(&server, &mut client, seq).await, [json!({"t": "commit", "seq": seq})]);
    client.send(count_all("a1")).await;
    assert_eq!(client.next().await["groups"], json!([{"key": [], "values": {"n": 3}}]));
}

/// A live aggregate that grows past 1000 groups ends with `too_many_groups` and its id.
#[tokio::test]
async fn a_live_aggregate_past_1000_groups_ends_with_too_many_groups() {
    let server = serve_live().await;
    for chunk in 0..5 {
        let ops: Vec<Value> =
            (0..200).map(|index| item(&format!("i{chunk}-{index}"), &format!("o{:04}", chunk * 200 + index), 1)).collect();
        server.write_as(&alice(), Value::Array(ops)).unwrap();
    }
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let held = start_agg(&mut client, agg("a1", json!(["owner"]), json!([{"fn": "count", "as": "n"}]))).await;
    assert_eq!(held.groups.len(), 1000);
    let seq = server.write_as(&alice(), json!([item("x", "o9999", 1)])).unwrap();
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    let ended = client.next().await;
    assert_eq!((ended["code"].as_str(), ended["id"].as_str()), (Some("too_many_groups"), Some("a1")), "{ended}");
    settled(&server).await;
}

/// A dependency of an `exists` rule: a change of `members` changes which notes the user may read, so it
/// changes the aggregate of `notes`. A cascade and a `setNull` of one commit change it too.
#[tokio::test]
async fn a_change_of_a_dependency_of_an_exists_rule_changes_the_aggregate() {
    let server = start_with_aggregate_interval(PROJECTS_SCHEMA, no_hooks(), Duration::ZERO).await;
    server.add_user_with_role("carol", "admin");
    let carol = User { id: "carol".into(), role: "admin".into() };
    let insert = |collection: &str, row: Value| json!({"op": "insert", "collection": collection, "row": row});
    let note = |id: &str, project: &str, origin: Value| {
        insert("notes/notes", json!({"id": id, "project": project, "title": id, "owner": "carol", "origin": origin}))
    };
    let member = |id: &str, project: &str, user: &str| insert("notes/members", json!({"id": id, "project": project, "user": user}));
    server
        .write_as(
            &carol,
            json!([
                insert("notes/projects", json!({"id": "p1", "name": null})),
                insert("notes/projects", json!({"id": "p2", "name": null}))
            ]),
        )
        .unwrap();
    server.write_as(&carol, json!([member("c1", "p1", "carol"), member("c2", "p2", "carol"), member("a1", "p1", "alice")])).unwrap();
    server.write_as(&carol, json!([note("n1", "p1", Value::Null), note("n2", "p1", json!("p2")), note("n3", "p2", Value::Null)])).unwrap();

    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let request = |id: &str, field: &str| json!({"t": "agg", "id": id, "collection": "notes/notes", "where": null, "groupBy": [field], "measures": [{"fn": "count", "as": "n"}]});
    let mut by_project = start_agg(&mut client, request("project", "project")).await;
    let mut by_origin = start_agg(&mut client, request("origin", "origin")).await;
    assert_eq!(by_project.json(), groups_of(&json!({"t": "aggSnapshot", "groups": [{"key": ["p1"], "values": {"n": 2}}]})));

    // A membership: alice may read the notes of p2 now. No note changed.
    let seq = server.write_as(&carol, json!([member("a2", "p2", "alice")])).unwrap();
    for frame in read_until_quiet(&server, &mut client, seq).await.iter().filter(|frame| frame["t"] == "aggChange") {
        match frame["agg"].as_str() {
            Some("project") => by_project.apply(frame),
            _ => by_origin.apply(frame),
        }
    }
    assert_eq!(
        by_project.json(),
        groups_of(&json!({"t": "aggSnapshot", "groups": [{"key": ["p1"], "values": {"n": 2}}, {"key": ["p2"], "values": {"n": 1}}]}))
    );
    // The delete of p2 cascades to its notes and members, and sets `origin` of n2 to null.
    let seq = server.write_as(&carol, json!([{"op": "delete", "collection": "notes/projects", "id": "p2"}])).unwrap();
    for frame in read_until_quiet(&server, &mut client, seq).await.iter().filter(|frame| frame["t"] == "aggChange") {
        match frame["agg"].as_str() {
            Some("project") => by_project.apply(frame),
            _ => by_origin.apply(frame),
        }
    }
    assert_eq!(by_project.json(), groups_of(&json!({"t": "aggSnapshot", "groups": [{"key": ["p1"], "values": {"n": 2}}]})));
    assert_eq!(by_origin.json(), groups_of(&json!({"t": "aggSnapshot", "groups": [{"key": [null], "values": {"n": 2}}]})));
    // Alice leaves p1: she may read no note.
    let seq = server.write_as(&carol, json!([{"op": "delete", "collection": "notes/members", "id": "a1"}])).unwrap();
    for frame in read_until_quiet(&server, &mut client, seq).await.iter().filter(|frame| frame["t"] == "aggChange") {
        match frame["agg"].as_str() {
            Some("project") => by_project.apply(frame),
            _ => by_origin.apply(frame),
        }
    }
    assert!(by_project.groups.is_empty() && by_origin.groups.is_empty(), "{by_project:?} {by_origin:?}");
    assert_fresh(&mut client, &by_project, request("fresh1", "project")).await;
    assert_fresh(&mut client, &by_origin, request("fresh2", "origin")).await;
}

/// The connection runs an aggregate only when it is not busy: a commit that comes while a `sub` waits is
/// handled after the answer, and a `sub` that waits behind it in the queue is answered before the aggregate
/// (dirty by then) runs. So no `aggChange` comes between an answer and the frames it waits for.
#[tokio::test]
async fn a_dirty_aggregate_runs_after_the_pending_sub_is_answered() {
    let server = serve_live().await;
    server.write_as(&alice(), json!([item("i1", "alice", 5)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let mut held = start_agg(&mut client, count_all("a1")).await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(sub("s1")).await;
    until("the sub waits for its permit", || server.hub.sub_queries().waiting == 1).await;
    let seq = server.write_as(&alice(), json!([item("i2", "alice", 6)])).unwrap();
    until("the commit is queued", || server.hub.sub_queries().queued_commits == 1).await;
    client.send(sub("s2")).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    assert_eq!(server.hub.aggregate_queries(), 0, "nothing ran while the sub waits");
    drop(permits);
    let kinds =
        |frame: &Value| (frame["t"].as_str().unwrap().to_string(), frame["sub"].as_str().or(frame["agg"].as_str()).map(str::to_string));
    let mut frames = Vec::new();
    for _ in 0..4 {
        frames.push(client.next().await);
    }
    assert_eq!(
        frames.iter().map(kinds).collect::<Vec<_>>(),
        [
            ("snapshot".to_string(), Some("s1".to_string())),
            ("commit".to_string(), None),
            ("snapshot".to_string(), Some("s2".to_string())),
            ("aggChange".to_string(), Some("a1".to_string())),
        ],
        "{frames:?}"
    );
    assert_eq!(frames[1], json!({"t": "commit", "seq": seq}));
    held.apply(&frames[3]);
    assert_eq!(held.groups.values().next(), Some(&json!({"n": 2})));
}

/// The frames of one commit for a subscription (its `change` frames, then its `commit` frame) are never cut
/// by an `aggChange`: the aggregate's frame comes after the `commit` frame.
#[tokio::test]
async fn an_agg_change_comes_after_the_commit_frame_of_the_commit() {
    let server = serve_live().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    client.send(sub("s1")).await;
    assert_eq!(client.next().await["t"], "snapshot");
    start_agg(&mut client, count_all("a1")).await;
    let seq = server.write_as(&alice(), json!([item("i1", "alice", 1), item("i2", "bob", 2)])).unwrap();
    let frames = read_until_quiet(&server, &mut client, seq).await;
    let kinds: Vec<&str> = frames.iter().map(|frame| frame["t"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["change", "change", "commit", "aggChange"], "{frames:?}");
    assert_eq!(frames[3]["seq"].as_u64(), Some(seq));
}

/// `unsub` of a dirty aggregate removes it and its dirty mark; a closed connection does the same.
#[tokio::test]
async fn unsub_and_a_closed_connection_end_a_dirty_aggregate() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    start_agg(&mut client, count_all("a1")).await;
    let seq = server.write_as(&alice(), json!([item("i1", "alice", 1)])).unwrap();
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    assert!(server.hub.aggregates_settled().now_or_never().is_none(), "the aggregate is dirty");
    client.send(json!({"t": "unsub", "id": "a1"})).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    assert!(server.hub.aggregates_settled().now_or_never().is_some(), "unsub removed the dirty aggregate");

    start_agg(&mut client, count_all("a2")).await;
    let seq = server.write_as(&alice(), json!([item("i2", "alice", 1)])).unwrap();
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    assert!(server.hub.aggregates_settled().now_or_never().is_none(), "the aggregate is dirty");
    drop(client);
    until("the connection ends", || server.hub.connection_count() == 0).await;
    settled(&server).await;
}

/// The result after a burst of commits that come while queries run: when the stream is quiet, the
/// client's groups equal a fresh query, and the numbers of the `aggChange` frames rise.
#[tokio::test]
async fn after_a_burst_of_commits_the_groups_equal_a_fresh_query() {
    let server = serve_live().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let mut held = start_agg(&mut client, by_owner("a1")).await;
    let owners = ["alice", "bob", "carol", "dave"];
    let mut last = 0;
    for index in 0..80_usize {
        let id = format!("i{}", index % 20);
        let owner = owners[index % owners.len()];
        let amount = i64::try_from(index).unwrap() - 30;
        let ops = match index % 3 {
            0 => json!([delete_item(&id), item(&id, owner, amount)]),
            1 => json!([update_item(&id, json!({"amount": amount, "owner": owners[(index + 1) % owners.len()]}))]),
            _ => json!([delete_item(&id)]),
        };
        // Some writes fail (an update or a delete of a row that is gone); the others commit.
        if let Ok(seq) = server.write_as(&alice(), ops) {
            last = seq;
        } else {
            let seq = server.write_as(&alice(), json!([item(&id, owner, amount)])).unwrap();
            last = seq;
        }
        if index % 7 == 0 {
            // Let the connection read some of the commits now, so that later ones come while it queries.
            tokio::task::yield_now().await;
        }
    }
    for frame in changes(&read_until_quiet(&server, &mut client, last).await) {
        held.apply(frame);
    }
    assert_fresh(&mut client, &held, by_owner("fresh")).await;
}

// ------------------------------------------------------------------ the re-run is a pending query

/// Commits `count` updates of the row `i1` as alice, and waits after each 500 until the connection has
/// taken them all from its channel into its own queue (it is busy), so the channel never fills.
async fn queue_commits(server: &TestServer, count: usize, queued_before: usize) -> u64 {
    let mut last = 0;
    for index in 0..count {
        last = server.write_as(&alice(), json!([update_item("i1", json!({"amount": i64::try_from(index).unwrap()}))])).unwrap();
        if (index + 1) % 500 == 0 || index + 1 == count {
            until("the connection queues the commits", || server.hub.sub_queries().queued_commits == queued_before + index + 1).await;
        }
    }
    last
}

/// While a re-run waits for its permit (the feed permits are held), the connection keeps answering: a
/// `ping` gets its `pong`, 5000 commits wait in its queue and do not close it, and a `write` and an `unsub`
/// of another subscription wait in order. After the permit: the `aggChange` first (the answer), then the
/// queued commits' frames, then the `write` and the `unsub`. When all is quiet, the aggregate and the
/// other subscription equal fresh queries.
#[tokio::test]
async fn a_rerun_that_waits_for_its_permit_lets_the_connection_answer_and_queue() {
    let server = serve_live().await;
    server.write_as(&alice(), json!([item("i1", "alice", 1)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let mut held = Held::default();
    for id in ["s1", "s2"] {
        client.send(sub(id)).await;
        held.apply(&client.next().await);
    }
    let mut groups = start_agg(&mut client, by_owner("a1")).await;
    let permits = server.hub.hold_aggregate_permits().await;
    let first = server.write_as(&alice(), json!([item("i2", "bob", 2)])).unwrap();
    for frame in client.apply_until_commit(&mut held, first).await {
        assert_ne!(frame["t"], "aggChange", "{frame}");
    }
    until("the re-run waits for its permit", || server.hub.aggregate_reruns().waiting == 1).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}), "a ping is answered while the re-run waits");
    let last = queue_commits(&server, 5000, 0).await;
    client.send(json!({"t": "write", "id": "w1", "key": ferrobase_sync::test_support::fresh_key(), "ops": [item("i3", "carol", 3)]})).await;
    client.send(json!({"t": "unsub", "id": "s2"})).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    assert_eq!(server.hub.connection_count(), 1, "the connection is open");
    assert_eq!(server.hub.aggregate_queries(), 0);
    drop(permits);

    // The answer first: the re-run read every commit that was made before the permit came.
    let change = client.next().await;
    assert_eq!(
        (change["t"].as_str(), change["agg"].as_str(), change["seq"].as_u64()),
        (Some("aggChange"), Some("a1"), Some(last)),
        "{change}"
    );
    groups.apply(&change);
    // Then the queued commits, each with its frames.
    for frame in client.apply_until_commit(&mut held, last).await {
        assert!(frame["t"] == "change" || frame["t"] == "commit", "{frame}");
    }
    // Then the write, then the unsub: the write's commit reaches s1 only.
    let mut frames = Vec::new();
    let written = loop {
        let frame = client.next().await;
        if frame["t"] == "writeResult" {
            break frame;
        }
        frames.push(frame);
    };
    assert!(frames.is_empty(), "nothing between the queued commits and the write's answer: {frames:?}");
    assert_eq!(written["ok"], true, "{written}");
    let write_seq = written["seq"].as_u64().unwrap();
    for frame in read_until_quiet(&server, &mut client, write_seq).await {
        assert!(frame["sub"] != "s2", "the unsub was handled before the write's commit: {frame}");
        match frame["t"].as_str() {
            Some("aggChange") => groups.apply(&frame),
            _ => held.apply(&frame),
        }
    }
    assert_fresh(&mut client, &groups, by_owner("fresh")).await;
    client.send(sub("fresh-sub")).await;
    let fresh = client.next().await;
    let rows: BTreeMap<String, Value> =
        fresh["rows"].as_array().unwrap().iter().map(|row| (row["id"].as_str().unwrap().to_string(), row.clone())).collect();
    assert_eq!(held.subs.get("s1"), Some(&rows), "s1 and a fresh snapshot");
}

/// The order rule: after a re-run's answer the connection handles its queued commits, then its queued
/// client frames, and only then starts the next due re-run. So a `sub` that came during the first re-run
/// is answered before the second aggregate's re-run.
#[tokio::test]
async fn queued_frames_are_handled_before_the_next_due_rerun() {
    let server = serve_live().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    start_agg(&mut client, count_all("a1")).await;
    start_agg(&mut client, count_all("a2")).await;
    let permits = server.hub.hold_aggregate_permits().await;
    let seq = server.write_as(&alice(), json!([item("i1", "alice", 1)])).unwrap();
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    until("the first re-run waits", || server.hub.aggregate_reruns().waiting == 1).await;
    client.send(sub("s1")).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    drop(permits);
    let mut kinds = Vec::new();
    for _ in 0..3 {
        let frame = client.next().await;
        kinds.push(format!("{} {}", frame["t"].as_str().unwrap(), frame["agg"].as_str().or(frame["sub"].as_str()).unwrap()));
    }
    assert_eq!(kinds, ["aggChange a1", "snapshot s1", "aggChange a2"]);
    settled(&server).await;
}

/// An `unsub` of an aggregate whose re-run is pending waits behind the re-run: its `aggChange` can still
/// come, and nothing for it comes after the `unsub`.
#[tokio::test]
async fn unsub_of_an_aggregate_whose_rerun_waits_is_handled_after_it() {
    let server = serve_live().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    start_agg(&mut client, count_all("a1")).await;
    let permits = server.hub.hold_aggregate_permits().await;
    let seq = server.write_as(&alice(), json!([item("i1", "alice", 1)])).unwrap();
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    until("the re-run waits", || server.hub.aggregate_reruns().waiting == 1).await;
    client.send(json!({"t": "unsub", "id": "a1"})).await;
    drop(permits);
    assert_eq!(client.next().await["t"], "aggChange");
    let seq = server.write_as(&alice(), json!([item("i2", "alice", 1)])).unwrap();
    assert_eq!(read_until_quiet(&server, &mut client, seq).await, [json!({"t": "commit", "seq": seq})]);
    client.send(count_all("a1")).await;
    assert_eq!(client.next().await["t"], "aggSnapshot", "the id is free");
}

// ------------------------------------------------------------- the permits of re-runs and of feed queries

/// The re-runs of aggregates have their own permits (`AGGREGATE_QUERY_PERMITS`): while every permit of the
/// change-feed queries is held, a dirty aggregate still runs and its `aggChange` comes.
#[tokio::test]
async fn a_rerun_runs_while_every_feed_permit_is_held() {
    let server = serve_live().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let mut held = start_agg(&mut client, count_all("a1")).await;
    let permits = server.hub.hold_feed_permits().await;
    let seq = server.write_as(&alice(), json!([item("i1", "alice", 1)])).unwrap();
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    let change = client.next().await;
    assert_eq!(
        (change["t"].as_str(), change["agg"].as_str(), change["seq"].as_u64()),
        (Some("aggChange"), Some("a1"), Some(seq)),
        "{change}"
    );
    held.apply(&change);
    assert_eq!(held.groups.values().next(), Some(&json!({"n": 1})));
    drop(permits);
}

/// The feed queries of a dependent subscription do not wait behind the re-runs of aggregates: while every
/// permit of the re-runs is held (and a re-run of another connection waits for one), a commit that changes a
/// dependent subscription gives its `change` frames and its `commit` frame.
#[tokio::test]
async fn a_feed_query_runs_while_every_aggregate_permit_is_held() {
    let server = start_with_aggregate_interval(PROJECTS_SCHEMA, no_hooks(), Duration::ZERO).await;
    server.add_user_with_role("carol", "admin");
    let carol = User { id: "carol".into(), role: "admin".into() };
    let insert = |collection: &str, row: Value| json!({"op": "insert", "collection": collection, "row": row});
    let note = |id: &str| insert("notes/notes", json!({"id": id, "project": "p1", "title": id, "owner": "carol", "origin": null}));
    server.write_as(&carol, json!([insert("notes/projects", json!({"id": "p1", "name": null}))])).unwrap();
    server
        .write_as(
            &carol,
            json!([
                insert("notes/members", json!({"id": "a1", "project": "p1", "user": "alice"})),
                insert("notes/members", json!({"id": "b1", "project": "p1", "user": "bob"})),
                insert("notes/members", json!({"id": "c1", "project": "p1", "user": "carol"}))
            ]),
        )
        .unwrap();
    let (mut alice_client, _) = connect_v(&server, 2, "alice").await;
    let mut held = Held::default();
    alice_client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    held.apply(&alice_client.next().await);
    let (mut bob_client, _) = connect_v(&server, 2, "bob").await;
    let count = json!({"t": "agg", "id": "a1", "collection": "notes/notes", "where": null, "measures": [{"fn": "count", "as": "n"}]});
    let mut groups = start_agg(&mut bob_client, count).await;

    let permits = server.hub.hold_aggregate_permits().await;
    let seq = server.write_as(&carol, json!([note("n1")])).unwrap();
    assert_eq!(bob_client.next().await, json!({"t": "commit", "seq": seq}));
    until("bob's re-run waits for its permit", || server.hub.aggregate_reruns().waiting == 1).await;
    let frames = alice_client.apply_until_commit(&mut held, seq).await;
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert_eq!((frames[0]["t"].as_str(), frames[0]["event"].as_str()), (Some("change"), Some("insert")), "{frames:?}");
    assert_eq!(server.hub.aggregate_queries(), 0, "the re-run still waits");

    drop(permits);
    let change = bob_client.next().await;
    assert_eq!((change["t"].as_str(), change["seq"].as_u64()), (Some("aggChange"), Some(seq)), "{change}");
    groups.apply(&change);
    assert_eq!(groups.groups.values().next(), Some(&json!({"n": 1})));
}

// ----------------------------------------------------------------- more of the pending slot of `agg`

/// A second `agg` that comes while the first waits for its permit waits in the frame queue: the first is
/// answered first, then the second, and a `ping` meanwhile gets its `pong` at once.
#[tokio::test]
async fn a_second_agg_waits_behind_a_pending_agg() {
    let server = serve().await;
    server.write_as(&alice(), json!([item("i1", "alice", 5), item("i2", "bob", 7)])).unwrap();
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(count_all("a1")).await;
    until("the first agg waits", || server.hub.sub_queries().waiting == 1).await;
    client.send(by_owner("a2")).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    assert_eq!(server.hub.sub_queries().waiting, 1, "the second agg waits in the frame queue, not for a permit");
    drop(permits);
    let first = client.next().await;
    assert_eq!((first["t"].as_str(), first["agg"].as_str()), (Some("aggSnapshot"), Some("a1")), "{first}");
    assert_eq!(first["groups"], json!([{"key": [], "values": {"n": 2}}]));
    let second = client.next().await;
    assert_eq!((second["t"].as_str(), second["agg"].as_str()), (Some("aggSnapshot"), Some("a2")), "{second}");
    assert_eq!(second["groups"].as_array().unwrap().len(), 2, "{second}");
}

/// A commit that comes while an `agg` waits for its permit is queued; the snapshot reads it (its `seq` is at or
/// above the commit's), so when the queued commit is handled after the answer it makes the aggregate dirty no
/// more: no `aggChange` and no query follow for it.
#[tokio::test]
async fn a_commit_that_the_snapshot_read_gives_no_agg_change() {
    let server = serve_live().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(count_all("a1")).await;
    until("the agg waits", || server.hub.sub_queries().waiting == 1).await;
    let seq = server.write_as(&alice(), json!([item("i1", "alice", 1)])).unwrap();
    until("the commit is queued", || server.hub.sub_queries().queued_commits == 1).await;
    drop(permits);
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "aggSnapshot", "{snapshot}");
    assert!(snapshot["seq"].as_u64().unwrap() >= seq, "{snapshot}");
    assert_eq!(snapshot["groups"], json!([{"key": [], "values": {"n": 1}}]));
    assert_eq!(read_until_quiet(&server, &mut client, seq).await, [json!({"t": "commit", "seq": seq})]);
    assert_eq!(server.hub.aggregate_queries(), 0, "the commit at or below the snapshot's seq made nothing dirty");
}

/// An `agg` that does not parse and whose id is over the limit gets `invalid_message` with no id: the server
/// never echoes an id that it would refuse. An id at the limit is echoed.
#[tokio::test]
async fn an_agg_that_does_not_parse_with_a_long_id_gets_no_id_back() {
    let server = serve().await;
    let (mut client, _) = connect_v(&server, 2, "alice").await;
    let frame = |id: &str| json!({"t": "agg", "id": id, "collection": "notes/items", "where": null, "measures": [{"fn": "count", "as": "n"}], "limit": 5});
    client.send(frame(&"x".repeat(129))).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer.get("id")), (Some("invalid_message"), None), "{answer}");
    let at_limit = "y".repeat(128);
    client.send(frame(&at_limit)).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("invalid_message"), Some(at_limit.as_str())), "{answer}");
}

/// The peak of the queries of `sub` and `agg` counts the queries of `agg`, and never passes the permits.
#[tokio::test]
async fn the_peak_of_sub_queries_counts_agg_and_stays_within_the_permits() {
    let config = HubConfig {
        limits: Limits { sub_queries: 1, aggregate_interval: Duration::from_secs(3600), ..Limits::default() },
        ..HubConfig::default()
    };
    let server = start_with_config(SCHEMA, no_hooks(), config).await;
    assert_eq!(server.hub.sub_queries().peak, 0);
    let mut clients = Vec::new();
    for user in ["alice", "bob", "alice"] {
        clients.push(connect_v(&server, 2, user).await.0);
    }
    let permits = server.hub.hold_sub_permits().await;
    for (index, client) in clients.iter_mut().enumerate() {
        client.send(count_all(&format!("a{index}"))).await;
    }
    until("every agg waits", || server.hub.sub_queries().waiting == 3).await;
    assert_eq!(server.hub.sub_queries().peak, 0, "no agg ran yet");
    drop(permits);
    for client in &mut clients {
        assert_eq!(client.next().await["t"], "aggSnapshot");
    }
    let counts = server.hub.sub_queries();
    assert_eq!((counts.peak, counts.waiting, counts.running), (1, 0, 0), "{counts:?}");
}
