//! Field read rules on the wire: snapshots and change frames carry only the fields that the subscriber
//! may read, a filter sees a hidden field as null, and a write that changes only a hidden field sends
//! nothing to a subscriber who cannot read it.
use std::{collections::BTreeSet, time::Duration};

use ferrobase_data::{Hooks, HooksFactory, NoHooks, User};
use ferrobase_sync::test_support::{Client, TestServer, start, test_id};
use serde_json::{Value, json};

/// `staff`: every row is readable and writable. `salary` is readable by the row's owner; `grade` by an
/// admin. `docs` is dependent: a doc is readable by a member of its project, and its `secret` by its owner.
const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "staff": {
            "fields": {
                "name": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "salary": { "type": "int", "required": false, "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } },
                "grade": { "type": "int", "required": false, "read": { "eq": [{ "user": "role" }, { "value": "admin" }] } }
            },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "eq": [{ "field": "user" }, { "user": "id" }] }, "create": { "and": [] }, "update": null, "delete": null }
        },
        "docs": {
            "fields": {
                "project": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "secret": { "type": "text", "required": false, "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } }
            },
            "indexes": [],
            "rules": {
                "read": { "exists": { "collection": "members", "where": [[{ "other": "project" }, { "field": "project" }], [{ "other": "user" }, { "user": "id" }]] } },
                "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] }
            }
        }
    }
}"#;

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn carol() -> User {
    User { id: test_id("carol").into(), role: "admin".into() }
}

/// A server with the admin `carol`, and the staff rows `s1` (alice, salary 10) and `s2` (bob, salary 100).
async fn serve() -> TestServer {
    let server = start(SCHEMA, no_hooks()).await;
    server.add_user_with_role(&test_id("carol"), "admin");
    server
        .write_as(&carol(), json!([person(&test_id("s1"), &test_id("alice"), 10), person(&test_id("s2"), &test_id("bob"), 100)]))
        .unwrap();
    server
}

fn person(id: &str, owner: &str, salary: i64) -> Value {
    json!({"op": "insert", "collection": "notes/staff", "row": {"id": id, "name": format!("name {id}"), "owner": owner, "salary": salary, "grade": 3}})
}

fn update(collection: &str, id: &str, set: Value) -> Value {
    json!([{"op": "update", "collection": format!("notes/{collection}"), "id": id, "set": set}])
}

async fn subscribe(client: &mut Client, id: &str, collection: &str, filter: Value) -> Value {
    client.send(json!({"t": "sub", "id": id, "collection": format!("notes/{collection}"), "where": filter})).await;
    client.next().await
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

fn keys(row: &Value) -> BTreeSet<&str> {
    row.as_object().expect("a row is an object").keys().map(String::as_str).collect()
}

fn set<'a>(names: &[&'a str]) -> BTreeSet<&'a str> {
    names.iter().copied().collect()
}

#[tokio::test]
async fn a_snapshot_has_the_hidden_keys_of_no_row() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut alice, "s", "staff", Value::Null).await;
    let rows = snapshot["rows"].as_array().unwrap();
    assert_eq!(keys(&rows[0]), set(&["id", "name", "owner", "salary", "_version"]), "{snapshot}");
    assert_eq!(keys(&rows[1]), set(&["id", "name", "owner", "_version"]), "{snapshot}");
    let mut admin = Client::connect(server.port, &test_id("carol")).await;
    let snapshot = subscribe(&mut admin, "s", "staff", Value::Null).await;
    assert_eq!(keys(&snapshot["rows"][0]), set(&["id", "name", "owner", "grade", "_version"]), "{snapshot}");
}

#[tokio::test]
async fn a_write_of_a_hidden_field_only_sends_nothing_to_who_cannot_read_it_and_an_update_to_who_can() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let mut admin = Client::connect(server.port, &test_id("carol")).await;
    for client in [&mut alice, &mut bob, &mut admin] {
        assert_eq!(subscribe(client, "s", "staff", Value::Null).await["t"], "snapshot");
    }
    let seq = server.write_as(&carol(), update("staff", &test_id("s1"), json!({"salary": 99}))).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!((frames[0]["event"].clone(), frames[0]["row"]["salary"].clone()), (json!("update"), json!(99)));
    assert_eq!(keys(&frames[0]["row"]), set(&["id", "name", "owner", "salary", "_version"]));
    assert_eq!(changes_until_commit(&mut bob, seq).await, Vec::<Value>::new(), "bob cannot read the salary");
    assert_eq!(changes_until_commit(&mut admin, seq).await, Vec::<Value>::new(), "nor can the admin");

    let seq = server.write_as(&carol(), update("staff", &test_id("s1"), json!({"grade": 4}))).unwrap();
    let frames = changes_until_commit(&mut admin, seq).await;
    assert_eq!((frames.len(), frames[0]["row"]["grade"].clone()), (1, json!(4)), "{frames:?}");
    assert_eq!(changes_until_commit(&mut alice, seq).await, Vec::<Value>::new());
    assert_eq!(changes_until_commit(&mut bob, seq).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_change_of_owner_moves_the_key_from_one_row_to_the_other() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    for client in [&mut alice, &mut bob] {
        assert_eq!(subscribe(client, "s", "staff", Value::Null).await["t"], "snapshot");
    }
    let seq = server.write_as(&carol(), update("staff", &test_id("s1"), json!({"owner": test_id("bob")}))).unwrap();
    let to_alice = changes_until_commit(&mut alice, seq).await;
    let to_bob = changes_until_commit(&mut bob, seq).await;
    assert_eq!(to_alice.len(), 1);
    assert_eq!(to_alice[0]["event"], "update");
    assert_eq!(keys(&to_alice[0]["row"]), set(&["id", "name", "owner", "_version"]), "alice loses the salary");
    assert_eq!(to_bob.len(), 1);
    assert_eq!(to_bob[0]["event"], "update");
    assert_eq!(keys(&to_bob[0]["row"]), set(&["id", "name", "owner", "salary", "_version"]), "bob gains it");
    assert_eq!(to_bob[0]["row"]["salary"], 10);
}

#[tokio::test]
async fn a_filter_on_a_hidden_field_sees_null_and_a_change_of_the_hidden_value_sends_nothing() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut alice, "s", "staff", json!({"gt": [{"field": "salary"}, {"value": 50}]})).await;
    assert_eq!(snapshot["rows"], json!([]), "s2's salary is over 50 but hidden: {snapshot}");
    let nulls = subscribe(&mut alice, "n", "staff", json!({"eq": [{"field": "salary"}, {"value": null}]})).await;
    assert_eq!(nulls["rows"].as_array().unwrap().len(), 1, "{nulls}");
    assert_eq!(nulls["rows"][0]["id"], test_id("s2"));

    let seq = server.write_as(&carol(), update("staff", &test_id("s2"), json!({"salary": 10}))).unwrap();
    assert_eq!(changes_until_commit(&mut alice, seq).await, Vec::<Value>::new());
    let seq = server.write_as(&carol(), update("staff", &test_id("s2"), json!({"salary": 1000}))).unwrap();
    assert_eq!(changes_until_commit(&mut alice, seq).await, Vec::<Value>::new());
    alice.expect_none(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn a_row_enters_and_leaves_a_filter_on_a_field_whose_visibility_changes() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = subscribe(&mut alice, "s", "staff", json!({"gt": [{"field": "salary"}, {"value": 50}]})).await;
    assert_eq!(snapshot["rows"], json!([]));
    let seq = server.write_as(&carol(), update("staff", &test_id("s2"), json!({"owner": test_id("alice")}))).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!((frames[0]["event"].clone(), frames[0]["row"]["salary"].clone()), (json!("insert"), json!(100)));
    let seq = server.write_as(&carol(), update("staff", &test_id("s2"), json!({"owner": test_id("bob")}))).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!(frames, [json!({"t": "change", "sub": "s", "seq": seq, "event": "delete", "id": test_id("s2")})]);
}

#[tokio::test]
async fn a_delete_frame_has_the_id_only() {
    let server = serve().await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(subscribe(&mut bob, "s", "staff", Value::Null).await["t"], "snapshot");
    let seq = server.write_as(&carol(), json!([{"op": "delete", "collection": "notes/staff", "id": test_id("s1")}])).unwrap();
    let frames = changes_until_commit(&mut bob, seq).await;
    assert_eq!(frames, [json!({"t": "change", "sub": "s", "seq": seq, "event": "delete", "id": test_id("s1")})]);
}

#[tokio::test]
async fn a_filter_on_a_statically_hidden_field_is_refused_and_names_the_field_only() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let refused = subscribe(&mut alice, "s", "staff", json!({"eq": [{"field": "grade"}, {"value": 3}]})).await;
    assert_eq!(
        (refused["t"].clone(), refused["code"].clone(), refused["id"].clone()),
        (json!("error"), json!("invalid_expression"), json!("s"))
    );
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("\"grade\"") && !message.contains('3') && !message.contains(&test_id("s1")), "{message}");
    let mut admin = Client::connect(server.port, &test_id("carol")).await;
    let snapshot = subscribe(&mut admin, "s", "staff", json!({"eq": [{"field": "grade"}, {"value": 3}]})).await;
    assert_eq!(snapshot["rows"].as_array().unwrap().len(), 2, "{snapshot}");
}

#[tokio::test]
async fn a_client_filter_with_a_masked_node_is_an_invalid_expression() {
    let server = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let masked = json!({"eq": [{"masked": {"field": "salary", "rule": {"and": []}}}, {"value": 100}]});
    let refused = subscribe(&mut alice, "s", "staff", masked).await;
    assert_eq!((refused["code"].clone(), refused["id"].clone()), (json!("invalid_expression"), json!("s")), "{refused}");
}

#[tokio::test]
async fn a_dependent_collection_projects_its_snapshot_and_its_diff_and_a_hidden_change_sends_nothing() {
    let server = serve().await;
    let member = |id: &str, user: &str| json!({"op": "insert", "collection": "notes/members", "row": {"id": id, "project": test_id("p"), "user": user}});
    let doc = |id: &str, owner: &str| json!({"op": "insert", "collection": "notes/docs", "row": {"id": id, "project": test_id("p"), "owner": owner, "secret": format!("secret {id}")}});
    server
        .write_as(
            &carol(),
            json!([
                member(&test_id("m1"), &test_id("alice")),
                member(&test_id("m2"), &test_id("bob")),
                doc(&test_id("d1"), &test_id("alice"))
            ]),
        )
        .unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let mine = subscribe(&mut alice, "d", "docs", Value::Null).await;
    assert_eq!(keys(&mine["rows"][0]), set(&["id", "project", "owner", "secret", "_version"]), "{mine}");
    let theirs = subscribe(&mut bob, "d", "docs", Value::Null).await;
    assert_eq!(keys(&theirs["rows"][0]), set(&["id", "project", "owner", "_version"]), "{theirs}");

    let seq = server.write_as(&carol(), update("docs", &test_id("d1"), json!({"secret": "new"}))).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!((frames.len(), frames[0]["event"].clone(), frames[0]["row"]["secret"].clone()), (1, json!("update"), json!("new")));
    assert_eq!(changes_until_commit(&mut bob, seq).await, Vec::<Value>::new(), "bob cannot read the secret");

    let seq = server.write_as(&carol(), json!([doc(&test_id("d2"), &test_id("bob"))])).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!(keys(&frames[0]["row"]), set(&["id", "project", "owner", "_version"]), "{frames:?}");
    let frames = changes_until_commit(&mut bob, seq).await;
    assert_eq!(keys(&frames[0]["row"]), set(&["id", "project", "owner", "secret", "_version"]), "{frames:?}");

    let seq = server.write_as(&carol(), update("docs", &test_id("d1"), json!({"owner": test_id("bob")}))).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!((frames[0]["event"].clone(), keys(&frames[0]["row"])), (json!("update"), set(&["id", "project", "owner", "_version"])));
    let frames = changes_until_commit(&mut bob, seq).await;
    assert_eq!(frames[0]["row"]["secret"], "new", "{frames:?}");
}

/// A dependent collection's feed runs `query_ids` with the subscription's filter: a filter on a field
/// whose rule reads the row sees the hidden value as null, in the snapshot and in each change.
#[tokio::test]
async fn a_dependent_collection_with_a_filter_on_a_row_dependent_hidden_field_sees_null_for_it() {
    let server = serve().await;
    let member = |id: &str, user: &str| json!({"op": "insert", "collection": "notes/members", "row": {"id": id, "project": test_id("p"), "user": user}});
    let doc = |id: &str, owner: &str, secret: Value| json!({"op": "insert", "collection": "notes/docs", "row": {"id": id, "project": test_id("p"), "owner": owner, "secret": secret}});
    server
        .write_as(
            &carol(),
            json!([
                member(&test_id("m1"), &test_id("alice")),
                doc(&test_id("d1"), &test_id("alice"), json!("a")),
                doc(&test_id("d2"), &test_id("bob"), json!("b"))
            ]),
        )
        .unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    // null, then 99 texts: a large filter that matches a null secret
    let mut literals = vec![json!({"value": null})];
    literals.extend((0..99).map(|i| json!({"value": format!("t{i}")})));
    let filter = json!({"in": [{"field": "secret"}, literals]});
    let snapshot = subscribe(&mut alice, "d", "docs", filter).await;
    let ids = |rows: &Value| rows.as_array().unwrap().iter().map(|row| row["id"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&snapshot["rows"]), [json!(test_id("d2"))], "d1's secret is alice's and not null; d2's is hidden: {snapshot}");

    // a change of the hidden value alone sends nothing
    let seq = server.write_as(&carol(), update("docs", &test_id("d2"), json!({"secret": "t1"}))).unwrap();
    assert_eq!(changes_until_commit(&mut alice, seq).await, Vec::<Value>::new());
    // a new doc of alice's with a null secret matches
    let seq = server.write_as(&carol(), json!([doc(&test_id("d3"), &test_id("alice"), Value::Null)])).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!(
        (frames.len(), frames[0]["event"].clone(), frames[0]["row"]["id"].clone()),
        (1, json!("insert"), json!(test_id("d3"))),
        "{frames:?}"
    );
    // d2 becomes alice's: its secret is visible and is not null, so it leaves the filter
    let seq = server.write_as(&carol(), update("docs", &test_id("d2"), json!({"owner": test_id("alice"), "secret": "z"}))).unwrap();
    let frames = changes_until_commit(&mut alice, seq).await;
    assert_eq!(
        (frames.len(), frames[0]["event"].clone(), frames[0]["id"].clone()),
        (1, json!("delete"), json!(test_id("d2"))),
        "{frames:?}"
    );
}
