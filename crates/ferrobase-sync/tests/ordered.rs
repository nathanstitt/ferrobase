//! Ordered and limited subscriptions on the wire (spec section 6 and section 15, "Window feed" and
//! "Limits of queries"). A window is the range of the first order term's value up to a fixed end value,
//! ties included: after the snapshot, a row that enters the range is an `insert`, a row that leaves it is
//! a `delete`, a row that changes inside it is an `update`, and the server never sends a fill row.
use ferrobase_data::{MAX_SNAPSHOT_ROWS, User};
use ferrobase_sync::{
    server::MAX_CONNECTION_ROWS,
    test_support::{Client, TestServer, start, test_id},
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestRunner},
};
use serde_json::{Value, json};

/// `notes`: readable when not private or owned by the user. `secret` is readable by the row's owner;
/// `grade` by an admin only (hidden from a member in every row); `data` is a json field. `tasks` is
/// dependent: a member of its project reads it. `twins` has the fields of `notes` that the property test
/// writes, and the read rule of `notes` OR an `exists`: a `members` row whose `project` is the row's owner
/// and whose `user` is the reader (the owner shares the private rows), so it is dependent.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "done": { "type": "bool", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "int", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "grade": { "type": "int", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } },
                "data": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "twins": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "int", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }, { "_exists": { "_collection": "members", "_on": { "project": { "_field": "owner" }, "user": { "_user": "id" } } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "tasks": {
            "fields": {
                "project": { "type": "text", "required": true },
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "done": { "type": "bool", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

const NOTES: &str = "notes/notes";
const TASKS: &str = "notes/tasks";

async fn serve() -> TestServer {
    start(SCHEMA).await
}

fn user(id: &str) -> User {
    ferrobase_data::test_user(id, "member")
}

fn alice() -> User {
    user(&test_id("alice"))
}

/// A public note of alice's with a title and a rank.
fn note(id: &str, title: Value, rank: i64) -> Value {
    json!({"op": "insert", "collection": NOTES, "row": {"id": id, "title": title, "rank": rank, "owner": test_id("alice"), "private": false}})
}

fn task(id: &str, project: &str, title: &str) -> Value {
    json!({"op": "insert", "collection": TASKS, "row": {"id": id, "project": project, "title": title, "rank": 0}})
}

fn member(id: &str, project: &str, who: &str) -> Value {
    json!({"op": "insert", "collection": "notes/members", "row": {"id": id, "project": project, "user": who}})
}

fn update(collection: &str, id: &str, set: Value) -> Value {
    json!([{"op": "update", "collection": collection, "id": id, "set": set}])
}

fn delete(collection: &str, id: &str) -> Value {
    json!([{"op": "delete", "collection": collection, "id": id}])
}

fn asc_last(field: &str) -> Value {
    json!([{"field": field, "direction": "asc", "nulls": "last"}])
}

/// Sends a `sub` of `collection` with `where: null` and the keys of `extra`, and returns the answer.
async fn sub(client: &mut Client, id: &str, collection: &str, extra: Value) -> Value {
    let mut frame = json!({"t": "sub", "id": id, "collection": collection, "where": null});
    for (key, value) in extra.as_object().expect("extra is an object") {
        frame[key] = value.clone();
    }
    client.send(frame).await;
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

/// The row `id` of `address` as a new snapshot gives it to `who`.
fn row(server: &TestServer, who: &User, address: &str, id: &str) -> Value {
    server.rows_of(who, address, &Value::Null).unwrap().remove(id).unwrap_or_else(|| panic!("{who:?} cannot read {id}"))
}

fn rows(server: &TestServer, who: &User, address: &str, ids: &[String]) -> Value {
    Value::Array(ids.iter().map(|id| row(server, who, address, id)).collect())
}

fn insert(server: &TestServer, who: &User, address: &str, sub: &str, seq: u64, id: &str) -> Value {
    json!({"t": "change", "sub": sub, "seq": seq, "event": "insert", "row": row(server, who, address, id)})
}

fn changed(server: &TestServer, who: &User, address: &str, sub: &str, seq: u64, id: &str) -> Value {
    json!({"t": "change", "sub": sub, "seq": seq, "event": "update", "row": row(server, who, address, id)})
}

fn deleted(sub: &str, seq: u64, id: &str) -> Value {
    json!({"t": "change", "sub": sub, "seq": seq, "event": "delete", "id": id})
}

fn write(server: &TestServer, ops: Value) -> u64 {
    server.write_as(&alice(), ops).unwrap()
}

// ---- The window feed, in memory ----

#[tokio::test]
async fn a_window_of_limit_3_follows_inserts_moves_updates_deletes_and_ties_and_never_fills() {
    let server = serve().await;
    let written = write(
        &server,
        json!([
            note(&test_id("n1"), json!("a"), 1),
            note(&test_id("n2"), json!("b"), 2),
            note(&test_id("n3"), json!("c"), 3),
            note(&test_id("n4"), json!("d"), 4),
            note(&test_id("n5"), json!("e"), 5)
        ]),
    );
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut client, "w", NOTES, json!({"orderBy": asc_last("title"), "limit": 3})).await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &alice(), NOTES, &[test_id("n1"), test_id("n2"), test_id("n3")]), "seq": written, "until": {"value": "c"}})
    );
    let a = alice();
    // An insert before the end.
    let seq = write(&server, json!([note(&test_id("n6"), json!("bb"), 6)]));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &a, NOTES, "w", seq, &test_id("n6"))]);
    // An insert after the end, and one with a null title (nulls last): nothing.
    let seq = write(&server, json!([note(&test_id("n7"), json!("z"), 7), note(&test_id("n8"), Value::Null, 8)]));
    assert_eq!(changes_until_commit(&mut client, seq).await, Vec::<Value>::new());
    // A move into the window, and a move out of it.
    let seq = write(&server, update(NOTES, &test_id("n4"), json!({"title": "a2"})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &a, NOTES, "w", seq, &test_id("n4"))]);
    let seq = write(&server, update(NOTES, &test_id("n1"), json!({"title": "x"})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("n1"))]);
    // An update inside, and one of a row outside.
    let seq = write(&server, update(NOTES, &test_id("n2"), json!({"rank": 20})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [changed(&server, &a, NOTES, "w", seq, &test_id("n2"))]);
    let seq = write(&server, update(NOTES, &test_id("n5"), json!({"rank": 50})));
    assert_eq!(changes_until_commit(&mut client, seq).await, Vec::<Value>::new());
    // A delete inside: a delete, and no fill row.
    let seq = write(&server, delete(NOTES, &test_id("n3")));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("n3"))]);
    // An insert of a tie of the end value.
    let seq = write(&server, json!([note(&test_id("n9"), json!("c"), 9)]));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &a, NOTES, "w", seq, &test_id("n9"))]);
    // The window is the range up to "c": it grew past its limit.
    let expected = server.window_rows_of(&a, NOTES, &Value::Null, &asc_last("title"), Some(&json!("c"))).unwrap();
    assert_eq!(expected.len(), 4);
}

#[tokio::test]
async fn a_row_leaves_the_window_when_it_stops_matching_the_filter_or_the_read_rule() {
    let server = serve().await;
    let written = write(
        &server,
        json!([note(&test_id("n1"), json!("a"), 1), note(&test_id("n2"), json!("b"), 2), note(&test_id("n3"), json!("c"), 3)]),
    );
    let bob = user(&test_id("bob"));
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let filter = json!({"rank": {"_neq": 99}});
    let snapshot = sub(&mut client, "w", NOTES, json!({"where": filter, "orderBy": asc_last("title"), "limit": 2})).await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &bob, NOTES, &[test_id("n1"), test_id("n2")]), "seq": written, "until": {"value": "b"}})
    );
    let seq = write(&server, update(NOTES, &test_id("n2"), json!({"private": true})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("n2"))], "the read rule");
    let seq = write(&server, update(NOTES, &test_id("n2"), json!({"private": false})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &bob, NOTES, "w", seq, &test_id("n2"))]);
    let seq = write(&server, update(NOTES, &test_id("n1"), json!({"rank": 99})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("n1"))], "the filter");
}

#[tokio::test]
async fn a_window_with_fewer_rows_than_its_limit_has_no_until_and_takes_every_later_row() {
    let server = serve().await;
    let written = write(&server, json!([note(&test_id("n1"), json!("a"), 1), note(&test_id("n2"), json!("b"), 2)]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut client, "w", NOTES, json!({"orderBy": asc_last("title"), "limit": 3})).await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &alice(), NOTES, &[test_id("n1"), test_id("n2")]), "seq": written})
    );
    for (id, title) in [(test_id("n3"), json!("zzz")), (test_id("n4"), Value::Null), (test_id("n5"), json!("0"))] {
        let seq = write(&server, json!([note(&id, title, 0)]));
        assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &alice(), NOTES, "w", seq, &id)]);
    }
}

#[tokio::test]
async fn an_until_given_gives_the_window_of_the_limit_that_made_it() {
    let server = serve().await;
    let written = write(
        &server,
        json!([
            note(&test_id("n1"), json!("a"), 1),
            note(&test_id("n2"), json!("b"), 2),
            note(&test_id("n3"), json!("c"), 3),
            note(&test_id("n4"), json!("d"), 4)
        ]),
    );
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let order = json!([{"field": "rank", "direction": "desc", "nulls": "first"}]);
    let by_limit = sub(&mut client, "l", NOTES, json!({"orderBy": order, "limit": 2})).await;
    assert_eq!(
        by_limit,
        json!({"t": "snapshot", "sub": "l", "rows": rows(&server, &alice(), NOTES, &[test_id("n4"), test_id("n3")]), "seq": written, "until": {"value": 3}})
    );
    let by_until = sub(&mut client, "u", NOTES, json!({"orderBy": order, "until": {"value": 3}})).await;
    assert_eq!(by_until, json!({"t": "snapshot", "sub": "u", "rows": by_limit["rows"], "seq": written, "until": {"value": 3}}));
    // A null rank sorts first in this order: it enters both windows; a rank below the end enters none.
    let seq = write(&server, json!([note(&test_id("n5"), json!("e"), 0)]));
    assert_eq!(changes_until_commit(&mut client, seq).await, Vec::<Value>::new());
    let seq = write(&server, update(NOTES, &test_id("n5"), json!({"rank": null})));
    let mut frames = changes_until_commit(&mut client, seq).await;
    frames.sort_by_key(|frame| frame["sub"].as_str().map(str::to_string));
    assert_eq!(
        frames,
        [insert(&server, &alice(), NOTES, "l", seq, &test_id("n5")), insert(&server, &alice(), NOTES, "u", seq, &test_id("n5"))]
    );
}

#[tokio::test]
async fn a_window_on_a_bool_first_term_follows_commits_in_memory() {
    let server = serve().await;
    let flagged = |id: &str, done: Value| json!({"op": "insert", "collection": NOTES, "row": {"id": id, "done": done, "owner": test_id("alice"), "private": false}});
    let written = write(
        &server,
        json!([
            flagged(&test_id("n1"), json!(false)),
            flagged(&test_id("n2"), json!(true)),
            flagged(&test_id("n3"), Value::Null),
            flagged(&test_id("n4"), json!(false))
        ]),
    );
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut client, "w", NOTES, json!({"orderBy": asc_last("done"), "limit": 1})).await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &alice(), NOTES, &[test_id("n1"), test_id("n4")]), "seq": written, "until": {"value": false}})
    );
    let seq = write(&server, update(NOTES, &test_id("n2"), json!({"done": false})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &alice(), NOTES, "w", seq, &test_id("n2"))]);
    let seq = write(&server, update(NOTES, &test_id("n1"), json!({"done": null})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("n1"))]);
}

#[tokio::test]
async fn a_sub_with_no_order_works_as_before_and_its_snapshot_has_no_until() {
    let server = serve().await;
    let written = write(&server, json!([note(&test_id("n2"), json!("a"), 1), note(&test_id("n1"), json!("b"), 2)]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut client, "s", NOTES, json!({})).await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "s", "rows": rows(&server, &alice(), NOTES, &[test_id("n1"), test_id("n2")]), "seq": written})
    );
    let seq = write(&server, json!([note(&test_id("n3"), json!("z"), 3)]));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &alice(), NOTES, "s", seq, &test_id("n3"))]);
}

// ---- Hidden fields ----

#[tokio::test]
async fn a_hidden_field_sorts_as_null_for_one_user_and_by_value_for_another() {
    let server = serve().await;
    let secret = |id: &str, owner: &str, value: i64| json!({"op": "insert", "collection": NOTES, "row": {"id": id, "owner": owner, "private": false, "secret": value}});
    let written = write(
        &server,
        json!([
            secret(&test_id("n1"), &test_id("alice"), 10),
            secret(&test_id("n2"), &test_id("bob"), 20),
            secret(&test_id("n3"), &test_id("alice"), 30),
            secret(&test_id("n4"), &test_id("bob"), 40)
        ]),
    );
    let (a, b) = (alice(), user(&test_id("bob")));
    let mut alice_client = Client::connect(server.port, &test_id("alice")).await;
    let mut bob_client = Client::connect(server.port, &test_id("bob")).await;
    let all = sub(&mut alice_client, "all", NOTES, json!({"orderBy": asc_last("secret")})).await;
    assert_eq!(
        all,
        json!({"t": "snapshot", "sub": "all", "rows": rows(&server, &a, NOTES, &[test_id("n1"), test_id("n3"), test_id("n2"), test_id("n4")]), "seq": written})
    );
    let all = sub(&mut bob_client, "all", NOTES, json!({"orderBy": asc_last("secret")})).await;
    assert_eq!(
        all,
        json!({"t": "snapshot", "sub": "all", "rows": rows(&server, &b, NOTES, &[test_id("n2"), test_id("n4"), test_id("n1"), test_id("n3")]), "seq": written})
    );
    let first = json!([{"field": "secret", "direction": "asc", "nulls": "first"}]);
    let w = sub(&mut alice_client, "w", NOTES, json!({"orderBy": asc_last("secret"), "limit": 2})).await;
    assert_eq!(
        w,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &a, NOTES, &[test_id("n1"), test_id("n3")]), "seq": written, "until": {"value": 30}})
    );
    // For bob, alice's secrets are null: the end value is null, never a hidden value.
    let w = sub(&mut bob_client, "w", NOTES, json!({"orderBy": first, "limit": 1})).await;
    assert_eq!(
        w,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &b, NOTES, &[test_id("n1"), test_id("n3")]), "seq": written, "until": {"value": null}})
    );
    // A change of a value hidden from bob sends bob nothing, also where it moves the row in alice's order.
    let seq = write(&server, update(NOTES, &test_id("n1"), json!({"secret": 50})));
    assert_eq!(changes_until_commit(&mut bob_client, seq).await, Vec::<Value>::new());
    let mut frames = changes_until_commit(&mut alice_client, seq).await;
    frames.sort_by_key(|frame| frame["sub"].as_str().map(str::to_string));
    assert_eq!(frames, [changed(&server, &a, NOTES, "all", seq, &test_id("n1")), deleted("w", seq, &test_id("n1"))]);
    // The row becomes bob's: its secret is visible to bob, not null, and leaves bob's window of nulls.
    let seq = write(&server, update(NOTES, &test_id("n1"), json!({"owner": test_id("bob")})));
    let mut frames = changes_until_commit(&mut bob_client, seq).await;
    frames.sort_by_key(|frame| frame["sub"].as_str().map(str::to_string));
    assert_eq!(frames, [changed(&server, &b, NOTES, "all", seq, &test_id("n1")), deleted("w", seq, &test_id("n1"))]);
}

// ---- The window feed of a dependent collection ----

#[tokio::test]
async fn a_dependent_window_follows_the_same_rules_through_its_re_query() {
    let server = serve().await;
    let written = write(
        &server,
        json!([
            member(&test_id("m1"), &test_id("p1"), &test_id("alice")),
            task(&test_id("t1"), &test_id("p1"), "a"),
            task(&test_id("t2"), &test_id("p1"), "b"),
            task(&test_id("t3"), &test_id("p1"), "c"),
            task(&test_id("t4"), &test_id("p1"), "d"),
            task(&test_id("t5"), &test_id("p2"), "a")
        ]),
    );
    let a = alice();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut client, "w", TASKS, json!({"orderBy": asc_last("title"), "limit": 3})).await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &a, TASKS, &[test_id("t1"), test_id("t2"), test_id("t3")]), "seq": written, "until": {"value": "c"}})
    );
    let seq = write(&server, json!([task(&test_id("t6"), &test_id("p1"), "bb")]));
    assert_eq!(
        changes_until_commit(&mut client, seq).await,
        [insert(&server, &a, TASKS, "w", seq, &test_id("t6"))],
        "insert before the end"
    );
    let seq = write(&server, json!([task(&test_id("t7"), &test_id("p1"), "z")]));
    assert_eq!(changes_until_commit(&mut client, seq).await, Vec::<Value>::new(), "insert after the end");
    let seq = write(&server, update(TASKS, &test_id("t4"), json!({"title": "a"})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &a, TASKS, "w", seq, &test_id("t4"))], "move in");
    let seq = write(&server, update(TASKS, &test_id("t1"), json!({"title": "y"})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("t1"))], "move out");
    let seq = write(&server, update(TASKS, &test_id("t2"), json!({"rank": 5})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [changed(&server, &a, TASKS, "w", seq, &test_id("t2"))], "update inside");
    let seq = write(&server, delete(TASKS, &test_id("t3")));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("t3"))], "delete inside, no fill");
    let seq = write(&server, json!([task(&test_id("t8"), &test_id("p1"), "c")]));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &a, TASKS, "w", seq, &test_id("t8"))], "a tie of the end");
    // A change of the rule's dependency: the full re-query keeps the range.
    let seq = write(&server, json!([member(&test_id("m2"), &test_id("p2"), &test_id("alice"))]));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &a, TASKS, "w", seq, &test_id("t5"))], "the rule lets t5 in");
    let seq = write(&server, delete("notes/members", &test_id("m2")));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("t5"))], "the rule takes t5 out");
}

#[tokio::test]
async fn a_dependent_window_on_a_bool_first_term_is_re_queried_without_an_error() {
    let server = serve().await;
    let flagged =
        |id: &str, done: Value| json!({"op": "insert", "collection": TASKS, "row": {"id": id, "project": test_id("p1"), "done": done}});
    let written = write(
        &server,
        json!([
            member(&test_id("m1"), &test_id("p1"), &test_id("alice")),
            flagged(&test_id("t1"), json!(false)),
            flagged(&test_id("t2"), json!(true)),
            flagged(&test_id("t3"), Value::Null)
        ]),
    );
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let order = json!([{"field": "done", "direction": "desc", "nulls": "last"}]);
    let snapshot = sub(&mut client, "w", TASKS, json!({"orderBy": order, "limit": 1})).await;
    assert_eq!(
        snapshot,
        json!({"t": "snapshot", "sub": "w", "rows": rows(&server, &alice(), TASKS, &[test_id("t2")]), "seq": written, "until": {"value": true}})
    );
    let seq = write(&server, update(TASKS, &test_id("t1"), json!({"done": true})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [insert(&server, &alice(), TASKS, "w", seq, &test_id("t1"))]);
    let seq = write(&server, json!([member(&test_id("m2"), &test_id("p9"), &test_id("alice"))]));
    assert_eq!(changes_until_commit(&mut client, seq).await, Vec::<Value>::new(), "a full re-query");
    let seq = write(&server, update(TASKS, &test_id("t2"), json!({"done": false})));
    assert_eq!(changes_until_commit(&mut client, seq).await, [deleted("w", seq, &test_id("t2"))]);
}

// ---- Limits of queries ----

fn refused(id: &str, code: &str, message: &str) -> Value {
    json!({"t": "error", "code": code, "message": message, "id": id})
}

/// A `too_many_rows` refusal or end of `id`, which names its `limit`.
fn too_many_rows(id: &str, message: &str, limit: &str) -> Value {
    json!({"t": "error", "code": "too_many_rows", "message": message, "id": id, "limit": limit})
}

#[tokio::test]
async fn each_cause_of_invalid_order_is_refused_with_the_sub_id_and_nothing_is_kept() {
    let server = serve().await;
    write(&server, json!([note(&test_id("n1"), json!("a"), 1)]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let term = |field: &str| json!({"field": field, "direction": "asc", "nulls": "last"});
    let cases = [
        (json!({"limit": 3}), "limit needs orderBy"),
        (json!({"until": {"value": "a"}}), "until needs orderBy"),
        (json!({"orderBy": asc_last("title"), "limit": 3, "until": {"value": "a"}}), "a sub has limit or until, not both"),
        (json!({"orderBy": [], "limit": 3}), "invalid order: an order needs at least one term"),
        (json!({"orderBy": asc_last("title"), "limit": 0}), "invalid order: the limit 0 is out of range; it must be 1 to 1000"),
        (json!({"orderBy": asc_last("title"), "limit": 1001}), "invalid order: the limit 1001 is out of range; it must be 1 to 1000"),
        (json!({"orderBy": [term("title"), term("rank"), term("done"), term("id")]}), "invalid order: an order has at most 3 terms"),
        (json!({"orderBy": asc_last("data")}), "invalid order: field \"data\" is a json field; it cannot order rows"),
        (json!({"orderBy": asc_last("nope")}), "invalid order: unknown field \"nope\" in the order"),
        (json!({"orderBy": asc_last("grade")}), "invalid order: field \"grade\" is not readable for this user; an order cannot name it"),
        (json!({"orderBy": [term("title"), term("title")]}), "invalid order: field \"title\" is in the order twice"),
        (json!({"orderBy": asc_last("title"), "until": {"value": 3}}), "invalid order: the until value does not fit the field \"title\""),
        (
            json!({"orderBy": asc_last("owner"), "until": {"value": null}}),
            "invalid order: the until value does not fit the field \"owner\"",
        ),
        (json!({"orderBy": asc_last("done"), "until": {"value": 1}}), "invalid order: the until value does not fit the field \"done\""),
    ];
    for (extra, message) in cases {
        let answer = sub(&mut client, "s", NOTES, extra.clone()).await;
        assert_eq!(answer, refused("s", "invalid_order", message), "{extra}");
    }
    // Nothing was kept: the id is free, and a commit sends only its marker.
    let seq = write(&server, json!([note(&test_id("n2"), json!("b"), 2)]));
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    let snapshot = sub(&mut client, "s", NOTES, json!({"orderBy": asc_last("title"), "limit": 1})).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
}

#[tokio::test]
async fn a_sub_that_does_not_fit_the_message_shape_is_invalid_message() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for extra in [
        json!({"orderBy": asc_last("title"), "limit": -1}),
        json!({"orderBy": asc_last("title"), "limit": 2.5}),
        json!({"orderBy": asc_last("title"), "until": {"value": [1]}}),
        json!({"orderBy": asc_last("title"), "until": {"value": "a", "x": 1}}),
        json!({"orderBy": asc_last("title"), "until": {}}),
        json!({"orderBy": asc_last("title"), "until": "a"}),
        json!({"orderBy": [{"field": "title", "direction": "up", "nulls": "last"}]}),
        json!({"order_by": asc_last("title")}),
        // A null end is `{"value": null}`; an explicit null in place of the key is not an absent key.
        json!({"orderBy": asc_last("title"), "until": null}),
        json!({"orderBy": asc_last("title"), "limit": null}),
    ] {
        let answer = sub(&mut client, "s", NOTES, extra.clone()).await;
        assert_eq!(
            (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
            (Some("error"), Some("invalid_message"), Some("s")),
            "{extra}: {answer}"
        );
    }
}

fn many(server: &TestServer, from: usize, count: usize, title: &str) {
    let ops: Vec<Value> = (from..from + count).map(|i| note(&test_id(&format!("m{i:05}")), json!(title), 0)).collect();
    write(server, Value::Array(ops));
}

#[tokio::test]
async fn a_snapshot_above_the_row_limit_and_a_tie_that_passes_it_are_too_many_rows() {
    let server = serve().await;
    many(&server, 0, MAX_SNAPSHOT_ROWS, "t");
    let written = write(&server, json!([note(&test_id("a1"), json!("a"), 0)]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let message = "the result has more than 10000 rows; a filter or a limit must narrow it";
    assert_eq!(sub(&mut client, "plain", NOTES, json!({})).await, too_many_rows("plain", message, "answer"));
    let one = sub(&mut client, "one", NOTES, json!({"orderBy": asc_last("title"), "limit": 1})).await;
    // A full query of the collection has too many rows: the expected row comes from the window query.
    let window = server.window_rows_of(&alice(), NOTES, &Value::Null, &asc_last("title"), Some(&json!("a"))).unwrap();
    assert_eq!(window.len(), 1);
    assert_eq!(one, json!({"t": "snapshot", "sub": "one", "rows": window, "seq": written, "until": {"value": "a"}}));
    assert_eq!(
        sub(&mut client, "tie", NOTES, json!({"orderBy": asc_last("title"), "limit": 2})).await,
        too_many_rows("tie", message, "answer")
    );
}

#[tokio::test]
async fn the_subscriptions_of_a_connection_hold_at_most_the_connection_rows_and_unsub_and_an_end_free_them() {
    assert_eq!(MAX_CONNECTION_ROWS, 100_000);
    let server = serve().await;
    many(&server, 0, MAX_SNAPSHOT_ROWS, "t");
    let tasks: Vec<Value> = std::iter::once(member(&test_id("m1"), &test_id("p1"), &test_id("alice")))
        .chain((0..MAX_SNAPSHOT_ROWS).map(|i| task(&test_id(&format!("t{i:05}")), &test_id("p1"), "t")))
        .collect();
    write(&server, Value::Array(tasks));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    // Nine subscriptions of the same 10 000 notes: overlapping rows count for each subscription.
    for i in 0..9 {
        let snapshot = sub(&mut client, &format!("s{i}"), NOTES, json!({})).await;
        assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(MAX_SNAPSHOT_ROWS), "s{i}");
    }
    let dependent = sub(&mut client, "dep", TASKS, json!({})).await;
    assert_eq!(dependent["rows"].as_array().map(Vec::len), Some(MAX_SNAPSHOT_ROWS));
    // 100 000 rows are held: one row more is refused, and nothing is kept.
    let message = "the subscriptions of a connection hold at most 100000 snapshot rows; send unsub for one first";
    let small = json!({"orderBy": asc_last("title"), "limit": 1, "where": {"id": {"_eq": test_id("m00000")}}});
    assert_eq!(sub(&mut client, "x", NOTES, small.clone()).await, too_many_rows("x", message, "connection"));
    // At the limit, a sub is refused before its query runs: also one whose snapshot has no row.
    let none = json!({"where": {"id": {"_eq": test_id("nothing")}}});
    assert_eq!(sub(&mut client, "empty", NOTES, none).await, too_many_rows("empty", message, "connection"));
    // A dependent subscription that grows past the snapshot limit ends, and frees its count.
    let seq = write(&server, json!([task(&test_id("t99999"), &test_id("p1"), "t")]));
    let mut ended = None;
    loop {
        let frame = client.next().await;
        if frame["t"] == "commit" {
            assert_eq!(frame["seq"], seq);
            break;
        }
        if frame["t"] == "error" {
            ended = Some(frame);
        }
    }
    assert_eq!(
        ended,
        Some(too_many_rows("dep", "the result has more than 10000 rows; a filter or a limit must narrow it", "subscription"))
    );
    let snapshot = sub(&mut client, "x", NOTES, small.clone()).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    // 90 001 rows: 10 000 more do not fit, until an unsub frees 10 000.
    assert_eq!(sub(&mut client, "big", NOTES, json!({})).await, too_many_rows("big", message, "connection"));
    client.send(json!({"t": "unsub", "id": "s0"})).await;
    let snapshot = sub(&mut client, "big", NOTES, json!({})).await;
    assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(MAX_SNAPSHOT_ROWS));
    client.expect_nothing_before_pong().await;
}

// ---- The property: the client's window equals a fresh window query with the same end ----

/// A change of the rows of the subscribed collection, or `Share`: the owner `owner` shares (or stops
/// sharing) the private rows of `twins` with `reader`, by a `members` row. `Share` changes no row of the
/// subscribed collection, so a dependent window takes a full re-query.
#[derive(Debug, Clone)]
enum Change {
    Insert { id: usize, title: Option<usize>, owner: usize, private: bool, secret: Option<i64> },
    Title { id: usize, title: Option<usize> },
    Private { id: usize, private: bool },
    Owner { id: usize, owner: usize },
    Secret { id: usize, secret: Option<i64> },
    Delete { id: usize },
    Share { owner: usize, reader: usize, on: bool },
}

const TITLES: [&str; 4] = ["a", "b", "c", "d"];
/// The names of the owners; their ids are `test_id` of the names.
const OWNERS: [&str; 2] = ["alice", "bob"];
const IDS: usize = 8;
const TWINS: &str = "notes/twins";

fn change() -> impl Strategy<Value = Change> {
    let title = proptest::option::of(0..TITLES.len());
    let secret = proptest::option::of(0i64..4);
    prop_oneof![
        (0..IDS, title.clone(), 0..OWNERS.len(), any::<bool>(), secret.clone())
            .prop_map(|(id, title, owner, private, secret)| Change::Insert { id, title, owner, private, secret }),
        (0..IDS, title).prop_map(|(id, title)| Change::Title { id, title }),
        (0..IDS, any::<bool>()).prop_map(|(id, private)| Change::Private { id, private }),
        (0..IDS, 0..OWNERS.len()).prop_map(|(id, owner)| Change::Owner { id, owner }),
        (0..IDS, secret).prop_map(|(id, secret)| Change::Secret { id, secret }),
        (0..IDS).prop_map(|id| Change::Delete { id }),
        (0..OWNERS.len(), 0..OWNERS.len(), any::<bool>()).prop_map(|(owner, reader, on)| Change::Share { owner, reader, on }),
    ]
}

/// The op of a change of the rows of `collection` (`notes` or `twins`).
fn op(collection: &str, change: &Change) -> Value {
    let id = |id: &usize| test_id(&format!("p{id}"));
    let title = |title: &Option<usize>| title.map_or(Value::Null, |t| json!(TITLES[t]));
    match change {
        Change::Insert { id: i, title: t, owner, private, secret } => json!({"op": "insert", "collection": collection,
            "row": {"id": id(i), "title": title(t), "owner": test_id(OWNERS[*owner]), "private": private, "secret": secret}}),
        Change::Title { id: i, title: t } => json!({"op": "update", "collection": collection, "id": id(i), "set": {"title": title(t)}}),
        Change::Private { id: i, private } => json!({"op": "update", "collection": collection, "id": id(i), "set": {"private": private}}),
        Change::Owner { id: i, owner } => {
            json!({"op": "update", "collection": collection, "id": id(i), "set": {"owner": test_id(OWNERS[*owner])}})
        }
        Change::Secret { id: i, secret } => json!({"op": "update", "collection": collection, "id": id(i), "set": {"secret": secret}}),
        Change::Delete { id: i } => json!({"op": "delete", "collection": collection, "id": id(i)}),
        Change::Share { owner, reader, on: true } => json!({"op": "insert", "collection": "notes/members",
            "row": {"id": test_id(&format!("m{owner}{reader}")), "project": test_id(OWNERS[*owner]), "user": test_id(OWNERS[*reader])}}),
        Change::Share { owner, reader, on: false } => {
            json!({"op": "delete", "collection": "notes/members", "id": test_id(&format!("m{owner}{reader}"))})
        }
    }
}

/// The end of the window: a `limit`, or an `until` that the client gives (an index into the values of the
/// first term's field; `None` is a null end).
#[derive(Debug, Clone)]
enum End {
    Limit(usize),
    Until(Option<usize>),
}

#[derive(Debug, Clone)]
struct Case {
    /// `notes` (followed in memory) or `twins` (dependent: followed by id and full re-queries).
    collection: &'static str,
    /// A fixed client filter, or none.
    filter: Value,
    initial: Vec<Change>,
    /// The first term: (field, direction, nulls); a second term on `rank` orders the frame only.
    field: &'static str,
    descending: bool,
    nulls_first: bool,
    end: End,
    changes: Vec<Change>,
}

/// The value of index `index` of the first term's field, for an `until`; `None` is null. `private` cannot
/// be null (the field is required), so its null end is `false`.
fn until_value(field: &str, index: Option<usize>) -> Value {
    match (field, index) {
        ("title", Some(i)) => json!(TITLES[i % TITLES.len()]),
        ("secret", Some(i)) => json!(i % 4),
        ("private", Some(i)) => json!(i % 2 == 1),
        ("private", None) => json!(false),
        _ => Value::Null,
    }
}

fn case() -> impl Strategy<Value = Case> {
    let end = prop_oneof![(1usize..5).prop_map(End::Limit), proptest::option::of(0usize..4).prop_map(End::Until)];
    let filter = prop_oneof![
        Just(Value::Null),
        Just(json!({"private": {"_eq": false}})),
        Just(json!({"owner": {"_neq": test_id("bob")}})),
        Just(json!({"title": {"_neq": "b"}})),
    ];
    (
        prop_oneof![Just(NOTES), Just(TWINS)],
        filter,
        proptest::collection::vec(change(), 0..10),
        prop_oneof![Just("title"), Just("secret"), Just("private")],
        any::<bool>(),
        any::<bool>(),
        end,
        proptest::collection::vec(change(), 1..12),
    )
        .prop_map(|(collection, filter, initial, field, descending, nulls_first, end, changes)| Case {
            collection,
            filter,
            initial,
            field,
            descending,
            nulls_first,
            end,
            changes,
        })
}

fn by_id(rows: &[Value]) -> std::collections::BTreeMap<String, Value> {
    rows.iter().map(|row| (row["id"].as_str().unwrap().to_string(), row.clone())).collect()
}

async fn run(case: Case) {
    let server = serve().await;
    let collection = case.collection;
    for change in &case.initial {
        // A write that fails (an update of a missing row, an insert of a held id) changes nothing.
        let _ = server.write_as(&alice(), json!([op(collection, change)]));
    }
    let order = json!([
        {"field": case.field, "direction": if case.descending { "desc" } else { "asc" }, "nulls": if case.nulls_first { "first" } else { "last" }},
        {"field": "rank", "direction": "asc", "nulls": "last"}
    ]);
    let extent = match &case.end {
        End::Limit(limit) => json!({"orderBy": order, "where": case.filter, "limit": limit}),
        End::Until(index) => json!({"orderBy": order, "where": case.filter, "until": {"value": until_value(case.field, *index)}}),
    };
    let mut clients = Vec::new();
    for name in OWNERS {
        let mut client = Client::connect(server.port, &test_id(name)).await;
        let snapshot = sub(&mut client, "w", collection, extent.clone()).await;
        assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
        let until = snapshot.get("until").map(|until| until["value"].clone());
        if let End::Until(index) = &case.end {
            assert_eq!(until, Some(until_value(case.field, *index)), "the snapshot carries the until that the sub gave");
        }
        let expected = server.window_rows_of(&user(&test_id(name)), collection, &case.filter, &order, until.as_ref()).unwrap();
        assert_eq!(snapshot["rows"], Value::Array(expected), "the snapshot's rows are the window, in order");
        let held = by_id(snapshot["rows"].as_array().unwrap());
        clients.push((name, client, until, held));
    }
    for change in &case.changes {
        let before = server.database.seq().unwrap();
        let Ok(seq) = server.write_as(&alice(), json!([op(collection, change)])) else { continue };
        // An update to the stored values is no change: no commit, and no frame comes for it.
        if seq == before {
            continue;
        }
        for (name, client, until, held) in &mut clients {
            for frame in changes_until_commit(client, seq).await {
                match frame["event"].as_str() {
                    Some("insert") => {
                        assert!(held.insert(frame["row"]["id"].as_str().unwrap().to_string(), frame["row"].clone()).is_none(), "{frame}");
                    }
                    Some("update") => {
                        assert!(held.insert(frame["row"]["id"].as_str().unwrap().to_string(), frame["row"].clone()).is_some(), "{frame}");
                    }
                    Some("delete") => assert!(held.remove(frame["id"].as_str().unwrap()).is_some(), "{frame}"),
                    _ => panic!("{frame}"),
                }
            }
            let expected = by_id(&server.window_rows_of(&user(&test_id(name)), collection, &case.filter, &order, until.as_ref()).unwrap());
            let strip = |rows: &std::collections::BTreeMap<String, Value>| -> std::collections::BTreeMap<String, Value> {
                rows.iter()
                    .map(|(id, row)| {
                        let mut row = row.clone();
                        row.as_object_mut().unwrap().remove("_version");
                        (id.clone(), row)
                    })
                    .collect()
            };
            // A write of hidden content alone sends nothing, so the held `_version` can be older.
            assert_eq!(strip(held), strip(&expected), "{name} after seq {seq}, until {until:?}");
        }
    }
}

#[test]
fn a_client_window_equals_a_fresh_window_query_with_the_same_end_after_each_commit() {
    let config = Config {
        cases: 200,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    TestRunner::new(config)
        .run(&case(), |case| {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(run(case));
            Ok(())
        })
        .unwrap();
}
