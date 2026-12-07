//! The table of section 4 of the null design, each row as a rule on a real server: for a row where the field is
//! null the rule denies, and the rewritten rule of the table allows. Also the places that read a condition's
//! result outside the engine: a field read rule, a field write rule, a rule with `_exists` for a new row, a
//! live aggregate, the change feed and the delta.
use std::time::Duration;

use ferrobase_data::{Hooks, HooksFactory, NoHooks, QueryError, User, WriteError};
use ferrobase_sync::test_support::{Client, TestServer, start, start_with_aggregate_interval, test_id};
use serde_json::{Value, json};

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

/// One collection, `things`, whose fields can all be null. Each user creates; `rule` is the read rule and the update rule.
fn schema(rule: &str) -> String {
    schema_with(rule, rule)
}

/// `things` with the read rule `read` and the update rule `update`.
fn schema_with(read: &str, update: &str) -> String {
    format!(
        r#"{{"formatVersion":4,"collections":{{"things":{{"fields":{{
            "owner":{{"type":"text","required":false}},"locked":{{"type":"bool","required":false}},
            "state":{{"type":"text","required":false}},"a":{{"type":"text","required":false}},
            "b":{{"type":"text","required":false}},"title":{{"type":"text","required":false}}}},
            "indexes":[],"rules":{{"read":{read},"create":{{}},"update":{update},"delete":{{}}}}}}}}}}"#
    )
}

/// A server with the rule as the read rule and the update rule, and the row `t1`, where each field is null.
async fn serve(rule: &str) -> TestServer {
    serve_schema(&schema(rule)).await
}

/// A server where every row is readable and `rule` is the update rule: an update of a row that the user cannot read
/// is `not_found` (no existence oracle), so the update rule's own answer shows only on a readable row.
async fn serve_update(rule: &str) -> TestServer {
    serve_schema(&schema_with("{}", rule)).await
}

async fn serve_schema(schema: &str) -> TestServer {
    let server = start(schema, no_hooks()).await;
    server.write_as(&alice(), json!([{"op": "insert", "collection": "notes/things", "row": {"id": test_id("t1")}}])).unwrap();
    server
}

fn retitle() -> Value {
    json!([{"op": "update", "collection": "notes/things", "id": test_id("t1"), "set": {"title": "new"}}])
}

fn readable(server: &TestServer) -> Result<usize, QueryError> {
    server.rows_of(&alice(), "notes/things", &Value::Null).map(|rows| rows.len())
}

/// Each row of the table that changes: its name, the rule, and the rewritten rule, as the JSON that the builder compiles.
const TABLE: [(&str, &str, &str); 4] = [
    (
        "ne(row.owner, user.id)",
        r#"{"owner":{"_neq":{"_user":"id"}}}"#,
        r#"{"_or":[{"owner":{"_is_null":true}},{"owner":{"_neq":{"_user":"id"}}}]}"#,
    ),
    (
        "not(eq(row.locked, true))",
        r#"{"_not":{"locked":{"_eq":true}}}"#,
        r#"{"_or":[{"locked":{"_is_null":true}},{"locked":{"_eq":false}}]}"#,
    ),
    (
        "not(inList(row.state, ['done']))",
        r#"{"state":{"_nin":["done"]}}"#,
        r#"{"_or":[{"state":{"_is_null":true}},{"state":{"_nin":["done"]}}]}"#,
    ),
    (
        "eq(row.a, row.b), both null",
        r#"{"a":{"_eq":{"_field":"b"}}}"#,
        r#"{"_or":[{"a":{"_eq":{"_field":"b"}}},{"_and":[{"a":{"_is_null":true}},{"b":{"_is_null":true}}]}]}"#,
    ),
];

#[tokio::test]
async fn each_rule_of_section_4_denies_a_row_with_a_null_field_and_its_rewritten_form_allows() {
    for (name, rule, rewritten) in TABLE {
        let denied = serve(rule).await;
        assert_eq!(readable(&denied).unwrap(), 0, "{name}: the read rule");
        let error = denied.write_as(&alice(), retitle()).unwrap_err();
        assert!(matches!(error, WriteError::NotFound { .. }), "{name}: a row that the user cannot read: {error:?}");
        let error = serve_update(rule).await.write_as(&alice(), retitle()).unwrap_err();
        assert!(matches!(error, WriteError::RuleDenied { op: "update", .. }), "{name}: the update rule: {error:?}");
        let allowed = serve(rewritten).await;
        assert_eq!(readable(&allowed).unwrap(), 1, "{name}: the rewritten read rule");
        allowed.write_as(&alice(), retitle()).unwrap();
    }
}

/// The last row of the table: `eq(row.owner, user.id)` denies a row with a null owner, as before the change.
#[tokio::test]
async fn eq_with_the_user_denies_a_null_owner_as_before() {
    let rule = r#"{"owner":{"_eq":{"_user":"id"}}}"#;
    let server = serve(rule).await;
    assert_eq!(readable(&server).unwrap(), 0);
    assert!(matches!(server.write_as(&alice(), retitle()).unwrap_err(), WriteError::NotFound { .. }));
    let server = serve_update(rule).await;
    assert!(matches!(server.write_as(&alice(), retitle()).unwrap_err(), WriteError::RuleDenied { op: "update", .. }));
}

// ---- Helpers of the wire ----

fn insert(collection: &str, row: Value) -> Value {
    json!([{"op": "insert", "collection": format!("notes/{collection}"), "row": row}])
}

fn update(collection: &str, id: &str, set: Value) -> Value {
    json!([{"op": "update", "collection": format!("notes/{collection}"), "id": id, "set": set}])
}

/// Asserts that a `writeResult` is `ok: false` with the code `rule_denied`, and returns its message.
fn denied(result: &Value) -> String {
    assert_eq!((result["ok"].clone(), result["error"]["code"].clone()), (json!(false), json!("rule_denied")), "{result}");
    result["error"]["message"].as_str().expect("a message").to_string()
}

fn accepted(result: &Value) {
    assert_eq!(result["ok"], true, "{result}");
}

/// Sends a `sub` and returns its answer (the next frame).
async fn subscribe(client: &mut Client, id: &str, collection: &str, filter: Value) -> Value {
    client.send(json!({"t": "sub", "id": id, "collection": format!("notes/{collection}"), "where": filter})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    answer
}

/// The ids of the rows of a snapshot or a delta, in order.
fn row_ids(rows: &Value) -> Vec<String> {
    rows.as_array().expect("rows").iter().map(|row| row["id"].as_str().expect("an id").to_string()).collect()
}

// ---- A rule with `_exists` and an unknown part, for a new row (Review Focus 3) ----

const TASKS: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "tasks": {
            "fields": { "project": { "type": "text", "required": false }, "state": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": {},
                "create": { "_and": [
                    { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                    { "state": { "_neq": "done" } }
                ] },
                "update": {}, "delete": {}
            }
        }
    }
}"#;

#[tokio::test]
async fn a_rule_with_exists_and_an_unknown_part_denies_a_new_row_with_rule_denied() {
    let server = start(TASKS, no_hooks()).await;
    server.write_as(&alice(), insert("members", json!({"id": test_id("m1"), "project": "p1", "user": test_id("alice")}))).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let unknown = client.write("w1", insert("tasks", json!({"id": test_id("k1"), "project": "p1"}))).await;
    denied(&unknown);
    let open = client.write("w2", insert("tasks", json!({"id": test_id("k2"), "project": "p1", "state": "open"}))).await;
    accepted(&open);
}

// ---- A field write rule on a null field (Review Focus 5) ----

const DOCS: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "docs": {
            "fields": {
                "state": { "type": "text", "required": false },
                "title": { "type": "text", "required": false, "write": { "state": { "_neq": "locked" } } }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

#[tokio::test]
async fn a_field_write_rule_on_a_null_field_denies_a_change_of_the_field() {
    let server = start(DOCS, no_hooks()).await;
    server.write_as(&alice(), insert("docs", json!({"id": test_id("d1")}))).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let message = denied(&client.write("w1", update("docs", &test_id("d1"), json!({"title": "a"}))).await);
    assert!(message.contains("\"title\""), "{message}");
    accepted(&client.write("w2", update("docs", &test_id("d1"), json!({"state": "open"}))).await);
    accepted(&client.write("w3", update("docs", &test_id("d1"), json!({"title": "a"}))).await);
}

// ---- Filters on a field with a read rule (spec 9.9, Review Focus 4, spec 3.3) ----

/// `staff` of `field_read.rs`: `salary` is readable by the row's owner.
const STAFF: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "staff": {
            "fields": {
                "name": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "salary": { "type": "int", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// A server with the staff rows `s1` (alice, salary 10) and `s2` (bob, salary 100).
async fn serve_staff() -> TestServer {
    let server = start(STAFF, no_hooks()).await;
    let person = |id: &str, owner: &str, salary: i64| json!({"op": "insert", "collection": "notes/staff", "row": {"id": test_id(id), "name": id, "owner": test_id(owner), "salary": salary}});
    server.write_as(&alice(), json!([person("s1", "alice", 10), person("s2", "bob", 100)])).unwrap();
    server
}

#[tokio::test]
async fn a_filter_on_a_hidden_field_matches_only_with_is_null() {
    let server = serve_staff().await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let not_ten = subscribe(&mut bob, "s1", "staff", json!({"salary": {"_neq": 10}})).await;
    assert!(!row_ids(&not_ten["rows"]).contains(&test_id("s1")), "{not_ten}");
    let null = subscribe(&mut bob, "s2", "staff", json!({"salary": {"_is_null": true}})).await;
    assert_eq!(row_ids(&null["rows"]), [test_id("s1")], "{null}");
    assert!(null["rows"][0].get("salary").is_none(), "{null}");
    let mut alice_client = Client::connect(server.port, &test_id("alice")).await;
    let own = subscribe(&mut alice_client, "s1", "staff", json!({"salary": {"_neq": 5}})).await;
    assert!(row_ids(&own["rows"]).contains(&test_id("s1")), "{own}");
}

#[tokio::test]
async fn a_hidden_field_under_not_gives_no_row() {
    let server = serve_staff().await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    // Bob reads his own salary (s2: 100) and not alice's (s1): s1 is never sent, and s2 is sent where its value matches.
    let filters = [
        (json!({"_not": {"salary": {"_gt": 5}}}), vec![]),
        (json!({"salary": {"_nin": [1]}}), vec![test_id("s2")]),
        (json!({"_not": {"salary": {"_eq": 10}}}), vec![test_id("s2")]),
    ];
    for (index, (filter, expected)) in filters.into_iter().enumerate() {
        let snapshot = subscribe(&mut bob, &format!("s{index}"), "staff", filter.clone()).await;
        assert_eq!(row_ids(&snapshot["rows"]), expected, "{filter}: {snapshot}");
    }
}

/// `papers`: the row read rule is "the team is a"; `secret` is readable when the owner is not the user.
const PAPERS: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "papers": {
            "fields": {
                "owner": { "type": "text", "required": false },
                "team": { "type": "text", "required": false },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_neq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": { "read": { "team": { "_eq": "a" } }, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// Spec 3.3: a filter on a field with a read rule is outside the claim. The read rule of `secret` is unknown
/// for a null owner, so the value is hidden and `_is_null` matches the row; no row outside the row read rule
/// comes, and no hidden value is sent.
#[tokio::test]
async fn is_null_on_a_field_hidden_by_an_unknown_rule_matches_only_rows_of_the_read_rule() {
    let server = start(PAPERS, no_hooks()).await;
    let paper = |id: &str, team: &str, owner: Value, secret: &str| json!({"op": "insert", "collection": "notes/papers", "row": {"id": test_id(id), "team": team, "owner": owner, "secret": secret}});
    server
        .write_as(
            &alice(),
            json!([
                paper("r1", "a", Value::Null, "s1"),
                paper("r2", "b", Value::Null, "s2"),
                paper("r3", "a", json!(test_id("bob")), "s3")
            ]),
        )
        .unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let null = subscribe(&mut client, "s1", "papers", json!({"secret": {"_is_null": true}})).await;
    assert_eq!(row_ids(&null["rows"]), [test_id("r1")], "{null}");
    assert!(null["rows"][0].get("secret").is_none(), "{null}");
    let all = subscribe(&mut client, "s2", "papers", Value::Null).await;
    let mut expected = vec![test_id("r1"), test_id("r3")];
    expected.sort();
    assert_eq!(row_ids(&all["rows"]), expected, "{all}");
    for row in all["rows"].as_array().expect("rows") {
        let shown = row.get("secret").cloned();
        let wanted = if row["id"] == json!(test_id("r3")) { Some(json!("s3")) } else { None };
        assert_eq!(shown, wanted, "{row}");
    }
}

// ---- The bookings example of spec 3.3 ----

const BOOKINGS: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "bookings": {
            "fields": { "room": { "type": "text", "required": false }, "hour": { "type": "int", "required": false } },
            "indexes": [],
            "rules": {
                "read": {},
                "create": { "_not": { "_exists": { "_collection": "bookings", "_on": { "room": { "_field": "room" }, "hour": { "_field": "hour" } } } } },
                "update": {}, "delete": {}
            }
        }
    }
}"#;

#[tokio::test]
async fn a_second_booking_with_a_null_hour_is_denied() {
    let server = start(BOOKINGS, no_hooks()).await;
    server.write_as(&alice(), insert("bookings", json!({"id": test_id("b1"), "room": "A"}))).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    denied(&client.write("w1", insert("bookings", json!({"id": test_id("b2"), "room": "A"}))).await);
    accepted(&client.write("w2", insert("bookings", json!({"id": test_id("b3"), "room": "A", "hour": 9}))).await);
    denied(&client.write("w3", insert("bookings", json!({"id": test_id("b4"), "room": "A", "hour": 9}))).await);
}

// ---- A live aggregate (spec 9.8) ----

const ITEMS: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "items": {
            "fields": { "f": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "deps": {
            "fields": { "project": { "type": "text", "required": true }, "f": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

#[tokio::test]
async fn a_live_aggregate_counts_by_the_three_valued_filter() {
    let server = start_with_aggregate_interval(ITEMS, no_hooks(), Duration::ZERO).await;
    let item = |id: &str, f: Value| json!({"op": "insert", "collection": "notes/items", "row": {"id": test_id(id), "f": f}});
    server
        .write_as(
            &alice(),
            json!([
                item("i1", json!("x")),
                item("i2", json!("y")),
                item("i3", json!("y")),
                item("i4", Value::Null),
                item("i5", Value::Null)
            ]),
        )
        .unwrap();
    let not_x = json!({"_not": {"f": {"_eq": "x"}}});
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let rows = subscribe(&mut client, "s1", "items", not_x.clone()).await;
    assert_eq!(rows["rows"].as_array().expect("rows").len(), 2, "{rows}");
    let mut counter = Client::connect(server.port, &test_id("alice")).await;
    counter
        .send(json!({"t": "agg", "id": "a1", "collection": "notes/items", "where": not_x, "measures": [{"fn": "count", "as": "n"}]}))
        .await;
    let snapshot = counter.next().await;
    assert_eq!(snapshot["t"], "aggSnapshot", "{snapshot}");
    assert_eq!(snapshot["groups"], json!([{"key": [], "values": {"n": 2}}]), "{snapshot}");
    let seq = server.write_as(&alice(), update("items", &test_id("i4"), json!({"f": "z"}))).unwrap();
    let change = loop {
        let frame = counter.next().await;
        if frame["t"] == "aggChange" {
            break frame;
        }
        assert_eq!(frame, json!({"t": "commit", "seq": seq}));
    };
    assert_eq!(change["seq"].as_u64(), Some(seq), "{change}");
    assert_eq!(change["upserts"], json!([{"key": [], "values": {"n": 3}}]), "{change}");
}

// ---- The change feed and the delta (Review Focus 2) ----

/// The frames of the commit of `seq`: its `change` frames, in order, then its `commit` frame (not returned).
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

/// With `f <> 'x'` live on `collection`: the row `id` leaves the subscription when `f` becomes null (a
/// `delete`) and comes back when `f` is `"y"` again (an `insert`).
async fn leaves_and_comes_back(server: &TestServer, collection: &str, id: &str) {
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut client, "s1", collection, json!({"f": {"_neq": "x"}})).await;
    assert_eq!(row_ids(&snapshot["rows"]), [id.to_string()], "{snapshot}");
    let seq = server.write_as(&alice(), update(collection, id, json!({"f": null}))).unwrap();
    let left = changes_until_commit(&mut client, seq).await;
    assert_eq!(left, [json!({"t": "change", "sub": "s1", "seq": seq, "event": "delete", "id": id})], "{left:?}");
    let seq = server.write_as(&alice(), update(collection, id, json!({"f": "y"}))).unwrap();
    let back = changes_until_commit(&mut client, seq).await;
    assert_eq!(back.len(), 1, "{back:?}");
    assert_eq!((back[0]["event"].as_str(), back[0]["row"]["id"].as_str()), (Some("insert"), Some(id)), "{back:?}");
}

#[tokio::test]
async fn a_row_whose_field_becomes_null_leaves_a_live_subscription_and_comes_back() {
    let server = start(ITEMS, no_hooks()).await;
    server.write_as(&alice(), insert("items", json!({"id": test_id("i1"), "f": "y"}))).unwrap();
    leaves_and_comes_back(&server, "items", &test_id("i1")).await;
}

#[tokio::test]
async fn a_delta_after_a_reconnect_puts_a_row_whose_filter_became_unknown_in_deletes() {
    let server = start(ITEMS, no_hooks()).await;
    server.write_as(&alice(), insert("items", json!({"id": test_id("i1"), "f": "y"}))).unwrap();
    let (first, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let session = ready["session"].as_str().expect("a session").to_string();
    drop(first);
    let mut held = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut held, "s1", "items", json!({"f": {"_neq": "x"}})).await;
    assert_eq!(row_ids(&snapshot["rows"]), [test_id("i1")], "{snapshot}");
    let since = snapshot["seq"].as_u64().expect("a seq");
    drop(held);
    server.write_as(&alice(), update("items", &test_id("i1"), json!({"f": null}))).unwrap();
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/items", "where": {"f": {"_neq": "x"}}, "since": since})).await;
    let delta = client.next().await;
    assert_eq!(delta["t"], "delta", "{delta}");
    assert_eq!(delta["deletes"], json!([test_id("i1")]), "{delta}");
    assert_eq!(delta["rows"], json!([]), "{delta}");
}

/// C1 on a collection whose read rule has `_exists`: the path through the dependent rows.
#[tokio::test]
async fn the_same_for_a_dependent_collection() {
    let server = start(ITEMS, no_hooks()).await;
    server.write_as(&alice(), insert("members", json!({"id": test_id("m1"), "project": "p1", "user": test_id("alice")}))).unwrap();
    server.write_as(&alice(), insert("deps", json!({"id": test_id("d1"), "project": "p1", "f": "y"}))).unwrap();
    leaves_and_comes_back(&server, "deps", &test_id("d1")).await;
}

// ---- A rule that becomes unknown: the write paths, the read rule of a live row, and an aggregate ----

/// `things` with the fields `owner`, `team` and `title`, which can be null. Each user reads and creates; `update`
/// and `delete` are the rules of those operations.
fn owned(update: &str, delete: &str) -> String {
    format!(
        r#"{{"formatVersion":4,"collections":{{"things":{{"fields":{{
            "owner":{{"type":"text","required":false}},"team":{{"type":"text","required":false}},
            "title":{{"type":"text","required":false}}}},
            "indexes":[],"rules":{{"read":{{}},"create":{{}},"update":{update},"delete":{delete}}}}}}}}}"#
    )
}

const NOT_MINE: &str = r#"{"owner":{"_neq":{"_user":"id"}}}"#;

/// `NOT_MINE`, and another row of the same team: an `_exists` on the rule's own collection. An update checks it with
/// the row itself left out (`exclude`), so only the other row can match.
const NOT_MINE_IN_A_TEAM: &str =
    r#"{"_and":[{"_exists":{"_collection":"things","_on":{"team":{"_field":"team"}}}},{"owner":{"_neq":{"_user":"id"}}}]}"#;

/// The stored row is allowed (owner `bob`), and the new row is unknown (owner null): the update is denied.
async fn update_to_unknown_is_denied(rule: &str) {
    let server = start(&owned(rule, "{}"), no_hooks()).await;
    let thing = |id: &str| json!({"id": test_id(id), "owner": test_id("bob"), "team": "a"});
    server.write_as(&alice(), insert("things", thing("t1"))).unwrap();
    server.write_as(&alice(), insert("things", thing("t2"))).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    denied(&client.write("w1", update("things", &test_id("t1"), json!({"owner": null}))).await);
    // The stored row and a new row that is true are allowed: only the unknown new row is denied.
    accepted(&client.write("w2", update("things", &test_id("t1"), json!({"title": "new"}))).await);
}

#[tokio::test]
async fn an_update_whose_new_row_makes_a_pure_rule_unknown_is_denied() {
    update_to_unknown_is_denied(NOT_MINE).await;
}

#[tokio::test]
async fn an_update_whose_new_row_makes_a_rule_with_exists_unknown_is_denied() {
    update_to_unknown_is_denied(NOT_MINE_IN_A_TEAM).await;
}

/// A delete is judged on the stored row: unknown (owner null) is denied, and true (owner `bob`) is allowed.
#[tokio::test]
async fn a_delete_whose_rule_is_unknown_for_the_stored_row_is_denied() {
    let server = start(&owned("{}", NOT_MINE), no_hooks()).await;
    server.write_as(&alice(), insert("things", json!({"id": test_id("t1")}))).unwrap();
    server.write_as(&alice(), insert("things", json!({"id": test_id("t2"), "owner": test_id("bob")}))).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    denied(&client.write("w1", json!([{"op": "delete", "collection": "notes/things", "id": test_id("t1")}])).await);
    accepted(&client.write("w2", json!([{"op": "delete", "collection": "notes/things", "id": test_id("t2")}])).await);
}

/// `things` whose READ rule is `NOT_MINE`; each user writes.
fn read_not_mine() -> String {
    schema(NOT_MINE).replace(r#""update":{"owner":{"_neq":{"_user":"id"}}}"#, r#""update":{}"#)
}

/// A row leaves a live subscription with no filter when its read rule goes from true to unknown.
#[tokio::test]
async fn a_row_whose_read_rule_becomes_unknown_leaves_a_live_subscription() {
    let server = start(&read_not_mine(), no_hooks()).await;
    let id = test_id("t1");
    server.write_as(&alice(), insert("things", json!({"id": id, "owner": test_id("bob")}))).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut client, "s1", "things", Value::Null).await;
    assert_eq!(row_ids(&snapshot["rows"]), std::slice::from_ref(&id), "{snapshot}");
    let seq = server.write_as(&alice(), update("things", &id, json!({"owner": null}))).unwrap();
    let left = changes_until_commit(&mut client, seq).await;
    assert_eq!(left, [json!({"t": "change", "sub": "s1", "seq": seq, "event": "delete", "id": id})], "{left:?}");
}

/// The same after a resume: the delta puts the row whose read rule became unknown in `deletes`.
#[tokio::test]
async fn a_delta_puts_a_row_whose_read_rule_became_unknown_in_deletes() {
    let server = start(&read_not_mine(), no_hooks()).await;
    let id = test_id("t1");
    server.write_as(&alice(), insert("things", json!({"id": id, "owner": test_id("bob")}))).unwrap();
    let (first, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let session = ready["session"].as_str().expect("a session").to_string();
    drop(first);
    let mut held = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut held, "s1", "things", Value::Null).await;
    assert_eq!(row_ids(&snapshot["rows"]), std::slice::from_ref(&id), "{snapshot}");
    let since = snapshot["seq"].as_u64().expect("a seq");
    drop(held);
    server.write_as(&alice(), update("things", &id, json!({"owner": null}))).unwrap();
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/things", "where": null, "since": since})).await;
    let delta = client.next().await;
    assert_eq!(delta["t"], "delta", "{delta}");
    assert_eq!(delta["deletes"], json!([id]), "{delta}");
    assert_eq!(delta["rows"], json!([]), "{delta}");
}

/// A row leaves the count of a live aggregate when its condition goes from true to unknown ("y" to null). The count
/// is grouped by `f`, so that a row that stays counted by mistake makes a group of its own: the change then shows it.
#[tokio::test]
async fn a_row_whose_condition_becomes_unknown_leaves_a_live_count() {
    let server = start_with_aggregate_interval(ITEMS, no_hooks(), Duration::ZERO).await;
    let item = |id: &str, f: &str| json!({"op": "insert", "collection": "notes/items", "row": {"id": test_id(id), "f": f}});
    server.write_as(&alice(), json!([item("i1", "x"), item("i2", "y"), item("i3", "y")])).unwrap();
    let mut counter = Client::connect(server.port, &test_id("alice")).await;
    let not_x = json!({"_not": {"f": {"_eq": "x"}}});
    counter
        .send(json!({"t": "agg", "id": "a1", "collection": "notes/items", "where": not_x, "groupBy": ["f"], "measures": [{"fn": "count", "as": "n"}]}))
        .await;
    let snapshot = counter.next().await;
    assert_eq!(snapshot["groups"], json!([{"key": ["y"], "values": {"n": 2}}]), "{snapshot}");
    let seq = server.write_as(&alice(), update("items", &test_id("i3"), json!({"f": null}))).unwrap();
    let change = loop {
        let frame = counter.next().await;
        if frame["t"] == "aggChange" {
            break frame;
        }
        assert_eq!(frame, json!({"t": "commit", "seq": seq}));
    };
    assert_eq!(change["seq"].as_u64(), Some(seq), "{change}");
    assert_eq!(change["upserts"], json!([{"key": ["y"], "values": {"n": 1}}]), "{change}");
}
