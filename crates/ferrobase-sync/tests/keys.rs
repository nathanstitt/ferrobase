//! Key subscriptions on the wire (protocol 4, spec sections 8, 9 and 12): a `sub` with `keys`, the `keys`
//! message that changes its set of values, the `keyed` answer, the live feed of the set, the limits and
//! the errors. Each frame is asserted whole.
use std::time::Duration;

use ferrobase_data::{MAX_SNAPSHOT_ROWS, QueryError, User};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    protocol::{ClientMessage, ServerMessage},
    server::{MAX_CONNECTION_ROWS, MAX_SUBSCRIPTIONS},
    test_support::{Client, TestServer, start, start_with_config, test_id},
};
use serde_json::{Value, json};

/// `links`: every user reads every row; `hidden` is an indexed relation with a field read rule.
/// `teams`: every user reads every row. `items`: readable when not private or owned by the user; `team` is an
/// indexed relation, `loose` a relation with no index. `members`: a user reads the own rows. `tasks` is
/// dependent: a user reads a task of a team of which the user is a member; `team` is an indexed relation.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "teams": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "items": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "team": { "type": "relation", "target": "teams", "onDelete": "setNull", "required": false },
                "loose": { "type": "relation", "target": "teams", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["team"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "members": {
            "fields": {
                "team": { "type": "relation", "target": "teams", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "tasks": {
            "fields": {
                "team": { "type": "relation", "target": "teams", "onDelete": "cascade", "required": true },
                "title": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["team"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "team": { "_field": "team" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "links": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "hidden": { "type": "relation", "target": "teams", "onDelete": "setNull", "required": false,
                            "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [{ "fields": ["hidden"], "unique": false }],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const ITEMS: &str = "notes/items";
const TASKS: &str = "notes/tasks";

async fn serve() -> TestServer {
    start(SCHEMA).await
}

async fn serve_with(limits: Limits) -> TestServer {
    start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await
}

fn id(name: &str) -> String {
    test_id(name)
}

fn alice() -> User {
    ferrobase_data::test_user(id("alice"), "member")
}

fn team(name: &str) -> Value {
    json!({"op": "insert", "collection": "notes/teams", "row": {"id": id(name), "name": name}})
}

fn item(name: &str, team: &str, owner: &str, private: bool) -> Value {
    json!({"op": "insert", "collection": ITEMS, "row": {"id": id(name), "title": name, "owner": id(owner), "private": private, "team": id(team)}})
}

fn set(collection: &str, name: &str, set: Value) -> Value {
    json!({"op": "update", "collection": collection, "id": id(name), "set": set})
}

fn delete(collection: &str, name: &str) -> Value {
    json!({"op": "delete", "collection": collection, "id": id(name)})
}

/// A write of the setup, with full authority: the tests change rows that alice cannot read.
fn write(server: &TestServer, ops: Value) -> u64 {
    server.write_full(ops).unwrap()
}

/// The row `name` of `collection` as a new snapshot gives it to alice.
fn row(server: &TestServer, collection: &str, name: &str) -> Value {
    server
        .rows_of(&alice(), collection, &json!({"id": {"_eq": id(name)}}))
        .unwrap()
        .remove(&id(name))
        .unwrap_or_else(|| panic!("alice cannot read {name}"))
}

fn rows(server: &TestServer, collection: &str, names: &[&str]) -> Value {
    Value::Array(names.iter().map(|name| row(server, collection, name)).collect())
}

fn ids(names: &[&str]) -> Value {
    Value::Array(names.iter().map(|name| json!(id(name))).collect())
}

fn keys_sub(sub: &str, collection: &str, field: &str, values: &[&str]) -> Value {
    json!({"t": "sub", "id": sub, "collection": collection, "keys": {"field": field, "values": ids(values)}})
}

fn snapshot(sub: &str, rows: Value, seq: u64) -> Value {
    json!({"t": "snapshot", "sub": sub, "rows": rows, "seq": seq})
}

fn keyed(sub: &str, n: u64, seq: u64, values: &[&str], rows: Value) -> Value {
    json!({"t": "keyed", "sub": sub, "n": n, "seq": seq, "values": ids(values), "rows": rows, "full": true})
}

fn change(sub: &str, seq: u64, event: &str, row: Value) -> Value {
    json!({"t": "change", "sub": sub, "seq": seq, "event": event, "row": row})
}

fn gone(sub: &str, seq: u64, name: &str) -> Value {
    json!({"t": "change", "sub": sub, "seq": seq, "event": "delete", "id": id(name)})
}

fn commit(seq: u64) -> Value {
    json!({"t": "commit", "seq": seq})
}

fn failure(code: &str, message: &str, sub: &str) -> Value {
    json!({"t": "error", "code": code, "message": message, "id": sub})
}

/// The error that answers the `keys` frame `n` of `sub`.
fn keys_failure(code: &str, message: &str, sub: &str, n: u64) -> Value {
    json!({"t": "error", "code": code, "message": message, "id": sub, "n": n})
}

/// `frame` (an error) with its `limit`: which limit refused it.
fn limited(mut frame: Value, limit: &str) -> Value {
    frame["limit"] = json!(limit);
    frame
}

/// Waits (for an event, with a generous limit) until `done` is true.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// The client gets nothing before the answer to a `ping`.
async fn nothing_before_pong(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
}

/// Teams t1 to t3. Items of t1: i1 (alice's), i2 (bob's, private). Of t2: i3 (bob's). Of t3: i4. And i5 of no team.
fn fixture(server: &TestServer) -> u64 {
    write(
        server,
        json!([
            team("t1"),
            team("t2"),
            team("t3"),
            item("i1", "t1", "alice", false),
            item("i2", "t1", "bob", true),
            item("i3", "t2", "bob", false),
            item("i4", "t3", "bob", false),
            {"op": "insert", "collection": ITEMS, "row": {"id": id("i5"), "title": "i5", "owner": id("bob"), "private": false}}
        ]),
    )
}

// ---- The wire ----

#[test]
fn keys_sub_with_keys_and_keyed_have_the_json_of_the_spec() {
    let text = r#"{"t":"keys","sub":"k1","n":1,"add":["a2"],"since":58}"#;
    let ClientMessage::Keys { sub, n, add, remove, since } = serde_json::from_str(text).unwrap() else { panic!("not keys") };
    assert_eq!((sub.as_str(), n, add, remove, since), ("k1", 1, Some(vec!["a2".to_string()]), None, Some(58)));
    let text = r#"{"t":"sub","id":"k1","collection":"notes/authors","keys":{"field":"id","values":["a1"]},"since":57}"#;
    let ClientMessage::Sub { r#where, keys: Some(keys), since, .. } = serde_json::from_str(text).unwrap() else { panic!("not a key sub") };
    assert_eq!((r#where.is_none(), keys.field.as_str(), keys.values, since), (true, "id", vec!["a1".to_string()], Some(57)));
    // `where: null` is there; a missing `where` is not.
    let ClientMessage::Sub { r#where, .. } = serde_json::from_str(r#"{"t":"sub","id":"s","collection":"a/b","where":null}"#).unwrap()
    else {
        panic!("not a sub")
    };
    assert_eq!(r#where.map(|filter| filter.is_none()), Some(true));
    for bad in [
        r#"{"t":"keys","sub":"k","n":1,"add":[1]}"#,
        r#"{"t":"keys","sub":"k","n":-1,"add":[]}"#,
        r#"{"t":"keys","sub":"k","n":1,"add":null}"#,
        r#"{"t":"keys","sub":"k","n":1,"add":[],"x":1}"#,
        r#"{"t":"sub","id":"s","collection":"a/b","keys":{"field":"id","values":[],"x":1}}"#,
        r#"{"t":"sub","id":"s","collection":"a/b","keys":null}"#,
    ] {
        assert!(serde_json::from_str::<ClientMessage>(bad).is_err(), "{bad}");
    }
    let delta = ServerMessage::Keyed {
        sub: "k1".into(),
        n: 1,
        seq: 58,
        values: vec!["a2".into()],
        rows: Vec::new(),
        deletes: Some(Vec::new()),
        full: false,
        expanded: None,
    };
    assert_eq!(
        serde_json::to_string(&delta).unwrap(),
        r#"{"t":"keyed","sub":"k1","n":1,"seq":58,"values":["a2"],"rows":[],"deletes":[],"full":false}"#
    );
    let full = ServerMessage::Keyed {
        sub: "k1".into(),
        n: 2,
        seq: 59,
        values: Vec::new(),
        rows: Vec::new(),
        deletes: None,
        full: true,
        expanded: None,
    };
    assert_eq!(serde_json::to_string(&full).unwrap(), r#"{"t":"keyed","sub":"k1","n":2,"seq":59,"values":[],"rows":[],"full":true}"#);
}

// ---- The snapshot and the live feed ----

#[tokio::test]
async fn keys_a_sub_with_keys_gets_the_readable_rows_of_its_values_and_follows_rows_into_and_out_of_the_set() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    // t1 twice counts once; bob's private i2 is not readable.
    client.send(keys_sub("k", ITEMS, "team", &["t1", "t2", "t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1", "i3"]), seq));
    client.send(keys_sub("byid", ITEMS, "id", &["i5", "i2"])).await;
    assert_eq!(client.next().await, snapshot("byid", rows(&server, ITEMS, &["i5"]), seq));
    client.send(json!({"t": "unsub", "id": "byid"})).await;

    let seq = write(&server, json!([item("i6", "t1", "alice", false)]));
    assert_eq!(client.next().await, change("k", seq, "insert", row(&server, ITEMS, "i6")));
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([item("i7", "t3", "alice", false)]));
    assert_eq!(client.next().await, commit(seq), "a row of a value outside the set");
    let seq = write(&server, json!([set(ITEMS, "i4", json!({"team": id("t2")}))]));
    assert_eq!(client.next().await, change("k", seq, "insert", row(&server, ITEMS, "i4")), "a row moves into the set");
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"team": id("t3")}))]));
    assert_eq!(client.next().await, gone("k", seq, "i1"), "a row moves out of the set");
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([set(ITEMS, "i3", json!({"private": true}))]));
    assert_eq!(client.next().await, gone("k", seq, "i3"), "the user may no longer read the row");
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([set(ITEMS, "i2", json!({"private": false}))]));
    assert_eq!(client.next().await, change("k", seq, "insert", row(&server, ITEMS, "i2")), "the user may read the row now");
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([set(ITEMS, "i6", json!({"title": "six"}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i6")));
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([set(ITEMS, "i6", json!({"team": null}))]));
    assert_eq!(client.next().await, gone("k", seq, "i6"), "a null value is outside the set");
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([delete(ITEMS, "i2")]));
    assert_eq!(client.next().await, gone("k", seq, "i2"));
    assert_eq!(client.next().await, commit(seq));
}

#[tokio::test]
async fn keys_add_answers_keyed_with_the_rows_of_the_new_values_which_are_live_after_its_seq() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("k", ITEMS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq));
    // t1 is in the set already and t2 is given twice: only t2 is new.
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2", "t1", "t2"])})).await;
    assert_eq!(client.next().await, keyed("k", 1, seq, &["t2"], rows(&server, ITEMS, &["i3"])));
    let next = write(&server, json!([item("i6", "t2", "alice", false)]));
    assert_eq!(client.next().await, change("k", next, "insert", row(&server, ITEMS, "i6")));
    assert_eq!(client.next().await, commit(next));
    // No new value: a keyed with no values and no rows, so that the client's n gets its answer.
    client.send(json!({"t": "keys", "sub": "k", "n": 5, "add": ids(&["t1"])})).await;
    assert_eq!(client.next().await, keyed("k", 5, next, &[], json!([])));
    client.send(json!({"t": "keys", "sub": "k", "n": 6, "add": []})).await;
    assert_eq!(client.next().await, keyed("k", 6, next, &[], json!([])));
}

#[tokio::test]
async fn keys_remove_takes_effect_at_once_and_has_no_answer() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("k", ITEMS, "team", &["t1", "t2"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1", "i3"]), seq));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "remove": ids(&["t2", "t3"])})).await;
    nothing_before_pong(&mut client).await;
    let seq = write(&server, json!([set(ITEMS, "i3", json!({"title": "three"}))]));
    assert_eq!(client.next().await, commit(seq), "a row of a removed value");
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"team": id("t2")}))]));
    assert_eq!(client.next().await, gone("k", seq, "i1"), "a row that moves to a removed value leaves");
    assert_eq!(client.next().await, commit(seq));
    // Remove first, then add: a value in both is new again, and its rows come in the keyed.
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "remove": ids(&["t1"]), "add": ids(&["t2"])})).await;
    assert_eq!(client.next().await, keyed("k", 2, seq, &["t2"], rows(&server, ITEMS, &["i1", "i3"])));
    client.send(json!({"t": "keys", "sub": "k", "n": 3, "remove": ids(&["t2"]), "add": ids(&["t2"])})).await;
    assert_eq!(client.next().await, keyed("k", 3, seq, &["t2"], rows(&server, ITEMS, &["i1", "i3"])));
}

// ---- Commits at or below the seq of a keyed ----
//
// The commits of the wait come after the `keyed`. For a commit at or below its `seq` S, a row that the `keyed`
// holds gets no frame (the `keyed` gave the row as it was at S), and the new values are outside the set for
// every other row. A commit above S finds the new values in the set.

/// A key subscription of t1 and t3 (rows i1, i4, i6), then an `add` of t2 (rows i3) that waits for a permit.
/// i6 is bob's public item of t1; t4 is outside the set.
async fn add_waits(server: &TestServer) -> (Client, tokio::sync::OwnedSemaphorePermit) {
    fixture(server);
    let seq = write(server, json!([team("t4"), item("i6", "t1", "bob", false)]));
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("k", ITEMS, "team", &["t1", "t3"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(server, ITEMS, &["i1", "i4", "i6"]), seq));
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2"])})).await;
    until("the keys waits", || server.hub.sub_queries().waiting == 1).await;
    (client, permits)
}

fn one_sub_query() -> Limits {
    Limits { sub_queries: 1, ..Limits::default() }
}

/// A row that moves from a live value into the new value before S: the `keyed` holds it, and no frame follows.
#[tokio::test]
async fn keys_a_row_that_moves_into_the_new_value_before_the_keyed_seq_is_in_the_keyed_and_gets_no_frame() {
    let server = serve_with(one_sub_query()).await;
    let (mut client, permits) = add_waits(&server).await;
    let moved = write(&server, json!([set(ITEMS, "i1", json!({"team": id("t2")}))]));
    nothing_before_pong(&mut client).await;
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 1, moved, &["t2"], rows(&server, ITEMS, &["i1", "i3"])));
    assert_eq!(client.next().await, commit(moved));
}

/// A row of the new value that moves to a live value and back before S: the `keyed` holds it, and no
/// insert and no delete follow.
#[tokio::test]
async fn keys_a_row_that_leaves_the_new_value_and_comes_back_before_the_keyed_seq_gets_no_frame() {
    let server = serve_with(one_sub_query()).await;
    let (mut client, permits) = add_waits(&server).await;
    let away = write(&server, json!([set(ITEMS, "i3", json!({"team": id("t3")}))]));
    let back = write(&server, json!([set(ITEMS, "i3", json!({"team": id("t2")}))]));
    nothing_before_pong(&mut client).await;
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 1, back, &["t2"], rows(&server, ITEMS, &["i3"])));
    assert_eq!(client.next().await, commit(away));
    assert_eq!(client.next().await, commit(back));
}

/// A row that moves from a live value through the new value to a value outside the set before S: the
/// `keyed` does not hold it, and it gets its delete.
#[tokio::test]
async fn keys_a_row_that_moves_through_the_new_value_and_out_before_the_keyed_seq_gets_its_delete() {
    let server = serve_with(one_sub_query()).await;
    let (mut client, permits) = add_waits(&server).await;
    let into = write(&server, json!([set(ITEMS, "i1", json!({"team": id("t2")}))]));
    let out = write(&server, json!([set(ITEMS, "i1", json!({"team": id("t4")}))]));
    nothing_before_pong(&mut client).await;
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 1, out, &["t2"], rows(&server, ITEMS, &["i3"])));
    assert_eq!(client.next().await, gone("k", into, "i1"));
    assert_eq!(client.next().await, commit(into));
    assert_eq!(client.next().await, commit(out));
}

/// A row of the new value that the user cannot read and then can read again before S, and a row that moves
/// into the new value as it becomes unreadable and is readable again before S: the `keyed` holds both, and
/// no delete follows.
#[tokio::test]
async fn keys_a_row_of_the_new_value_that_is_unreadable_for_a_time_before_the_keyed_seq_gets_no_delete() {
    let server = serve_with(one_sub_query()).await;
    let (mut client, permits) = add_waits(&server).await;
    let hidden =
        write(&server, json!([set(ITEMS, "i3", json!({"private": true})), set(ITEMS, "i6", json!({"team": id("t2"), "private": true}))]));
    let shown = write(&server, json!([set(ITEMS, "i3", json!({"private": false})), set(ITEMS, "i6", json!({"private": false}))]));
    nothing_before_pong(&mut client).await;
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 1, shown, &["t2"], rows(&server, ITEMS, &["i3", "i6"])));
    assert_eq!(client.next().await, commit(hidden));
    assert_eq!(client.next().await, commit(shown));
}

/// A commit above S finds the new value in the set: the rows of the `keyed` get their normal frames again.
#[tokio::test]
async fn keys_a_commit_above_the_keyed_seq_gives_the_normal_frames() {
    let server = serve_with(one_sub_query()).await;
    let (mut client, permits) = add_waits(&server).await;
    let moved = write(&server, json!([set(ITEMS, "i1", json!({"team": id("t2")}))]));
    nothing_before_pong(&mut client).await;
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 1, moved, &["t2"], rows(&server, ITEMS, &["i1", "i3"])));
    assert_eq!(client.next().await, commit(moved));
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"title": "one"})), set(ITEMS, "i3", json!({"team": id("t4")}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i1")));
    assert_eq!(client.next().await, gone("k", seq, "i3"));
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([set(ITEMS, "i4", json!({"team": id("t2")}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i4")), "t2 is live");
    assert_eq!(client.next().await, commit(seq));
}

// ---- since: a delta of the new values ----

/// A `sub` with `keys` and `since`, and an `add` with `since`, get a delta when the session is resumed, or when
/// `since` is at or above the `seq` of this connection's `ready`; else the full answer.
#[tokio::test]
async fn keys_a_sub_with_keys_and_an_add_with_since_get_a_delta_when_the_conditions_hold() {
    let server = serve().await;
    fixture(&server);
    write(&server, json!([item("i8", "t2", "alice", false), item("i9", "t2", "alice", false)]));
    let n = server.database.seq().unwrap();
    // After N: i3 changes, i8 leaves t2, i9 is deleted, i1 (of t1) changes.
    write(
        &server,
        json!([
            set(ITEMS, "i3", json!({"title": "three"})),
            set(ITEMS, "i8", json!({"team": id("t3")})),
            delete(ITEMS, "i9"),
            set(ITEMS, "i1", json!({"title": "one"}))
        ]),
    );
    let seq = server.database.seq().unwrap();
    let (_first, ready) = Client::connect_resuming(server.port, &id("alice"), None).await;
    let session = ready["session"].as_str().unwrap().to_string();
    let (mut client, ready) = Client::connect_resuming(server.port, &id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], true);
    client.send(json!({"t": "sub", "id": "k", "collection": ITEMS, "keys": {"field": "team", "values": ids(&["t2"])}, "since": n})).await;
    // The changed rows outside the set (i8, i1) and the tombstone of i9 are deletes (spec section 20).
    assert_eq!(
        client.next().await,
        json!({"t": "delta", "sub": "k", "since": n, "seq": seq, "rows": rows(&server, ITEMS, &["i3"]), "deletes": ids(&["i1", "i8", "i9"])})
    );
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t1"]), "since": n})).await;
    assert_eq!(
        client.next().await,
        json!({"t": "keyed", "sub": "k", "n": 1, "seq": seq, "values": ids(&["t1"]), "rows": rows(&server, ITEMS, &["i1"]), "deletes": ids(&["i3", "i8", "i9"]), "full": false})
    );
    let next = write(&server, json!([set(ITEMS, "i1", json!({"title": "uno"}))]));
    assert_eq!(client.next().await, change("k", next, "update", row(&server, ITEMS, "i1")));
    assert_eq!(client.next().await, commit(next));

    // Not resumed: a since below the ready's seq gets the full answer; one at or above it a delta.
    let (mut fresh, ready) = Client::connect_resuming(server.port, &id("alice"), None).await;
    assert_eq!((ready["resumed"].as_bool(), ready["seq"].as_u64()), (Some(false), Some(next)));
    fresh
        .send(json!({"t": "sub", "id": "a", "collection": ITEMS, "keys": {"field": "team", "values": ids(&["t2"])}, "since": next - 1}))
        .await;
    assert_eq!(fresh.next().await, snapshot("a", rows(&server, ITEMS, &["i3"]), next));
    fresh.send(json!({"t": "sub", "id": "b", "collection": ITEMS, "keys": {"field": "team", "values": ids(&["t2"])}, "since": next})).await;
    assert_eq!(fresh.next().await, json!({"t": "delta", "sub": "b", "since": next, "seq": next, "rows": [], "deletes": []}));
    fresh.send(json!({"t": "keys", "sub": "b", "n": 1, "add": ids(&["t1"]), "since": next - 1})).await;
    assert_eq!(fresh.next().await, keyed("b", 1, next, &["t1"], rows(&server, ITEMS, &["i1"])));
    fresh.send(json!({"t": "keys", "sub": "b", "n": 2, "add": ids(&["t3"]), "since": next})).await;
    assert_eq!(
        fresh.next().await,
        json!({"t": "keyed", "sub": "b", "n": 2, "seq": next, "values": ids(&["t3"]), "rows": [], "deletes": [], "full": false})
    );
}

/// An `add` whose `since` is above the last commit that the connection has handled gets the full answer: a
/// commit still to be handled can have moved a row into the new value at or below `since`, and a delta from
/// `since` does not hold that row. Here the `add` of t2 with `since` S + 1 (the next commit) is taken while
/// the connection has handled S, and its query waits for a permit; then i1 moves from t1 (live) into t2 at
/// S + 1. The order is fixed by the code, not by timing: `keys` decides its answer when it takes the frame
/// (the pending query slot then holds it, and `ping` proves that it was taken), and the commit S + 1 comes
/// after it, so the connection handles it after the `keyed`. The `keyed` holds i1, and no delete of i1
/// follows. An `add` with a `since` at or below the last handled commit still gets a delta.
#[tokio::test]
async fn keys_an_add_with_a_since_above_the_last_handled_commit_gets_the_full_answer() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("k", ITEMS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq));
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2"]), "since": seq + 1})).await;
    nothing_before_pong(&mut client).await;
    let moved = write(&server, json!([set(ITEMS, "i1", json!({"team": id("t2")}))]));
    assert_eq!(moved, seq + 1);
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 1, moved, &["t2"], rows(&server, ITEMS, &["i1", "i3"])));
    assert_eq!(client.next().await, commit(moved), "no delete of i1");
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "add": ids(&["t3"]), "since": moved})).await;
    assert_eq!(
        client.next().await,
        json!({"t": "keyed", "sub": "k", "n": 2, "seq": moved, "values": ids(&["t3"]), "rows": [], "deletes": [], "full": false}),
        "a since at the last handled commit"
    );
}

// ---- A dependent collection ----

#[tokio::test]
async fn keys_a_key_subscription_of_a_dependent_collection_follows_its_rule_and_its_set() {
    let server = serve().await;
    let member = |name: &str, team: &str| json!({"op": "insert", "collection": "notes/members", "row": {"id": id(name), "team": id(team), "user": id("alice")}});
    let task =
        |name: &str, team: &str| json!({"op": "insert", "collection": TASKS, "row": {"id": id(name), "team": id(team), "title": name}});
    let seq = write(
        &server,
        json!([
            team("t1"),
            team("t2"),
            team("t3"),
            member("m1", "t1"),
            member("m2", "t2"),
            task("a1", "t1"),
            task("a2", "t2"),
            task("a3", "t3")
        ]),
    );
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("k", TASKS, "team", &["t1", "t3"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, TASKS, &["a1"]), seq));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2"])})).await;
    assert_eq!(client.next().await, keyed("k", 1, seq, &["t2"], rows(&server, TASKS, &["a2"])));
    let seq = write(&server, json!([member("m3", "t3")]));
    assert_eq!(client.next().await, change("k", seq, "insert", row(&server, TASKS, "a3")), "a dependency gives the row");
    assert_eq!(client.next().await, commit(seq));
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "remove": ids(&["t1"])})).await;
    nothing_before_pong(&mut client).await;
    let seq = write(&server, json!([set(TASKS, "a1", json!({"title": "one"}))]));
    assert_eq!(client.next().await, commit(seq), "a row of a removed value");
    let seq = write(&server, json!([set(TASKS, "a2", json!({"team": id("t1")}))]));
    assert_eq!(client.next().await, gone("k", seq, "a2"), "a row that moves out of the set");
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([set(TASKS, "a1", json!({"team": id("t3")}))]));
    assert_eq!(client.next().await, change("k", seq, "insert", row(&server, TASKS, "a1")), "a row that moves into the set");
    assert_eq!(client.next().await, commit(seq));
    let seq = write(&server, json!([delete("notes/members", "m3")]));
    assert_eq!(client.next().await, gone("k", seq, "a1"));
    assert_eq!(client.next().await, gone("k", seq, "a3"));
    assert_eq!(client.next().await, commit(seq));
}

// ---- The pending query slot ----

/// A `keys` takes the one pending query slot as a `sub` does: frames behind it wait in their order (a
/// `keys` with only `remove` too), a `ping` gets its `pong` at once, and the commits of the wait come after
/// the answer.
#[tokio::test]
async fn keys_a_keys_frame_waits_for_the_slot_and_the_connection_keeps_reading() {
    let server = serve_with(Limits { sub_queries: 1, ..Limits::default() }).await;
    fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(keys_sub("k", ITEMS, "team", &["t1"])).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2"])})).await;
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "remove": ids(&["t1"])})).await;
    nothing_before_pong(&mut client).await;
    let during = write(&server, json!([set(ITEMS, "i1", json!({"title": "one"}))]));
    // A commit in the connection's channel and a frame have no promised order (spec section 9.4): the
    // commit is in the connection's queue before the slot frees, so it goes before the queued frames.
    until("the commit is queued", || server.hub.sub_queries().queued_commits == 1).await;
    nothing_before_pong(&mut client).await;
    assert_eq!(server.hub.sub_queries().waiting, 1, "the keys waits in the queue of frames, not for a permit");
    drop(permits);
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), during));
    assert_eq!(client.next().await, commit(during));
    assert_eq!(client.next().await, keyed("k", 1, during, &["t2"], rows(&server, ITEMS, &["i3"])));
    // The remove came last: t1 is gone, t2 is live.
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"title": "uno"})), set(ITEMS, "i3", json!({"title": "three"}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i3")));
    assert_eq!(client.next().await, commit(seq));

    // The keys of an add waits for a permit; the connection answers a ping meanwhile; a commit of the wait at
    // or below the keyed's seq gives nothing for the new value, and a remove behind it waits its turn.
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "keys", "sub": "k", "n": 3, "add": ids(&["t3"])})).await;
    until("the keys waits", || server.hub.sub_queries().waiting == 1).await;
    client.send(json!({"t": "keys", "sub": "k", "n": 4, "remove": ids(&["t2"])})).await;
    nothing_before_pong(&mut client).await;
    let during = write(&server, json!([set(ITEMS, "i3", json!({"title": "tres"})), set(ITEMS, "i4", json!({"title": "four"}))]));
    until("the commit is queued", || server.hub.sub_queries().queued_commits == 1).await;
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 3, during, &["t3"], rows(&server, ITEMS, &["i4"])));
    assert_eq!(client.next().await, change("k", during, "update", row(&server, ITEMS, "i3")), "t2 was still in the set");
    assert_eq!(client.next().await, commit(during));
    let seq = write(&server, json!([set(ITEMS, "i3", json!({"title": "drei"})), set(ITEMS, "i4", json!({"title": "vier"}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i4")));
    assert_eq!(client.next().await, commit(seq));
}

/// Two `keys` behind one wait add the same value: the second finds it in the set, and its `keyed` has no values.
#[tokio::test]
async fn keys_a_second_add_of_the_same_value_behind_the_first_gets_a_keyed_with_no_values() {
    let server = serve_with(one_sub_query()).await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("k", ITEMS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq));
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2"])})).await;
    until("the keys waits", || server.hub.sub_queries().waiting == 1).await;
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "add": ids(&["t2"])})).await;
    nothing_before_pong(&mut client).await;
    drop(permits);
    assert_eq!(client.next().await, keyed("k", 1, seq, &["t2"], rows(&server, ITEMS, &["i3"])));
    assert_eq!(client.next().await, keyed("k", 2, seq, &[], json!([])));
}

// ---- Errors ----

/// Each refused `sub` gets its error with its id and keeps nothing.
#[tokio::test]
async fn keys_a_refused_sub_with_keys_gets_its_error_with_its_id() {
    let server = serve().await;
    fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    let base = json!({"t": "sub", "id": "s", "collection": ITEMS});
    let with = |extra: Value| {
        let mut frame = base.clone();
        for (key, value) in extra.as_object().unwrap() {
            frame[key] = value.clone();
        }
        frame
    };
    let keys = json!({"field": "team", "values": ids(&["t1"])});
    let pattern = "the key field must be a field name: ^[a-z][a-z0-9_]*$ and at most 64 bytes";
    let cases = [
        (with(json!({})), "invalid_message", "a sub needs where or keys"),
        (with(json!({"where": null, "keys": keys})), "invalid_message", "a sub has where or keys, not both"),
        (
            with(json!({"keys": keys, "orderBy": [{"field": "title", "direction": "asc", "nulls": "first"}]})),
            "invalid_message",
            "a sub with keys has no orderBy, limit or until",
        ),
        (with(json!({"keys": keys, "limit": 3})), "invalid_message", "a sub with keys has no orderBy, limit or until"),
        (with(json!({"keys": keys, "until": {"value": "a"}})), "invalid_message", "a sub with keys has no orderBy, limit or until"),
        (
            with(json!({"keys": keys, "expand": ["nope"]})),
            "invalid_expand",
            "invalid expand: the segment \"nope\" of the path \"nope\" names no relation (a back-relation is \"<collection>_via_<field>\", split at the last \"_via_\")",
        ),
        (with(json!({"keys": {"field": "team", "values": []}})), "invalid_keys", "a sub with keys needs at least one value"),
        (
            with(json!({"keys": {"field": "team", "values": [id("t1"), "not-a-ulid"]}})),
            "invalid_keys",
            "each value of the key field \"team\" must be a ULID",
        ),
        (with(json!({"keys": {"field": "Team<script>", "values": ids(&["t1"])}})), "invalid_keys", pattern),
        (with(json!({"keys": {"field": "a".repeat(65), "values": ids(&["t1"])}})), "invalid_keys", pattern),
        (with(json!({"keys": {"field": "nope", "values": ids(&["t1"])}})), "invalid_keys", "invalid key: unknown field \"nope\""),
        (
            with(json!({"keys": {"field": "title", "values": ids(&["t1"])}})),
            "invalid_keys",
            "invalid key: the field \"title\" cannot be a key: it is not a relation",
        ),
        (
            with(json!({"keys": {"field": "loose", "values": ids(&["t1"])}})),
            "invalid_keys",
            "invalid key: the field \"loose\" cannot be a key: it is not the first column of an index",
        ),
        (
            json!({"t": "sub", "id": "s", "collection": "notes/links", "keys": {"field": "hidden", "values": ids(&["t1"])}}),
            "invalid_keys",
            "invalid key: the field \"hidden\" cannot be a key: it has a field read rule",
        ),
    ];
    for (frame, code, message) in cases {
        client.send(frame.clone()).await;
        assert_eq!(client.next().await, failure(code, message, "s"), "{frame}");
    }
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"title": "one"}))]));
    assert_eq!(client.next().await, commit(seq), "nothing was kept");
}

/// Each refused `keys` gets its error with the subscription's id; the subscription stays live with the set
/// that it had, and a refused `add` joins nothing.
#[tokio::test]
async fn keys_a_refused_keys_gets_its_error_with_the_subscription_id_and_the_set_stays() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(json!({"t": "sub", "id": "w", "collection": ITEMS, "where": null})).await;
    assert_eq!(client.next().await["t"], "snapshot");
    client.send(keys_sub("k", ITEMS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq));
    client.send(json!({"t": "keys", "sub": "k", "n": 4, "add": []})).await;
    assert_eq!(client.next().await, keyed("k", 4, seq, &[], json!([])));
    let cases = [
        (json!({"t": "keys", "sub": "x", "n": 9, "add": []}), "invalid_message", "no key subscription \"x\"", "x", 9),
        (json!({"t": "keys", "sub": "w", "n": 9, "add": []}), "invalid_message", "no key subscription \"w\"", "w", 9),
        (json!({"t": "keys", "sub": "k", "n": 4, "add": ids(&["t2"])}), "invalid_message", "n must be larger than 4", "k", 4),
        (json!({"t": "keys", "sub": "k", "n": 9}), "invalid_message", "keys needs add or remove", "k", 9),
        (json!({"t": "keys", "sub": "k", "n": 10, "remove": ids(&["t1"]), "since": seq}), "invalid_message", "since needs add", "k", 10),
        (
            json!({"t": "keys", "sub": "k", "n": 11, "remove": ids(&["t1"]), "add": [id("t2"), "bad"]}),
            "invalid_keys",
            "each value of the key field \"team\" must be a ULID",
            "k",
            11,
        ),
        (
            json!({"t": "keys", "sub": "k", "n": 12, "remove": ["bad"]}),
            "invalid_keys",
            "each value of the key field \"team\" must be a ULID",
            "k",
            12,
        ),
    ];
    for (frame, code, message, sub, n) in cases {
        client.send(frame.clone()).await;
        assert_eq!(client.next().await, keys_failure(code, message, sub, n), "{frame}");
    }
    // The set is still {t1}: the refused frames removed nothing and added nothing.
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"title": "one"})), set(ITEMS, "i3", json!({"title": "three"}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i1")));
    assert_eq!(client.next().await, change("w", seq, "update", row(&server, ITEMS, "i1")));
    assert_eq!(client.next().await, change("w", seq, "update", row(&server, ITEMS, "i3")));
    assert_eq!(client.next().await, commit(seq));
}

/// A `keys` frame that does not parse, one over the rate and one before `hello` are answered with the
/// subscription's id; a `keys` whose `sub` is longer than the id limit gets no id.
#[tokio::test]
async fn keys_the_frame_level_refusals_of_a_keys_frame_carry_its_sub() {
    let server = serve_with(Limits { rate_per_second: 0, rate_burst: 5, ..Limits::default() }).await;
    let mut early = Client::connect_raw(server.port).await;
    early.send(json!({"t": "keys", "sub": "k", "n": 1, "add": []})).await;
    assert_eq!(early.next().await, keys_failure("not_ready", "send hello first", "k", 1));
    let mut client = Client::connect(server.port, &id("alice")).await;
    let text = r#"{"t":"keys","sub":"k","n":1,"add":[1]}"#;
    let message = serde_json::from_str::<ClientMessage>(text).unwrap_err().to_string();
    client.send_text(text.to_string()).await;
    assert_eq!(client.next().await, keys_failure("invalid_message", &message, "k", 1));
    let text = r#"{"sub":"k","n":1,"add":[1],"t":"keys"}"#;
    let message = serde_json::from_str::<ClientMessage>(text).unwrap_err().to_string();
    client.send_text(text.to_string()).await;
    assert_eq!(client.next().await, keys_failure("invalid_message", &message, "k", 1), "the sub and the n before the t");
    // An `n` that is not a number of the frame's type is not echoed.
    let text = r#"{"t":"keys","sub":"k","n":-1,"add":[]}"#;
    let message = serde_json::from_str::<ClientMessage>(text).unwrap_err().to_string();
    client.send_text(text.to_string()).await;
    assert_eq!(client.next().await, failure("invalid_message", &message, "k"));
    client.send(json!({"t": "keys", "sub": "s".repeat(129), "n": 1, "add": []})).await;
    assert_eq!(client.next().await, json!({"t": "error", "code": "invalid_message", "message": "an id has at most 128 bytes", "n": 1}));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": []})).await;
    assert_eq!(
        client.next().await,
        keys_failure("rate_limited", "the connection sent more messages than its rate allows; send fewer", "k", 1)
    );
}

/// A `keys` whose query fails with a storage error gets `storage` with the subscription's id; the connection
/// stays open, and the subscription stays live with its set.
#[tokio::test]
async fn keys_a_storage_error_of_an_add_is_storage_with_the_subscription_id_and_the_set_stays() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("k", ITEMS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq));
    // Text that is not UTF-8, written outside capture.
    server
        .database
        .with_writer(|conn| conn.execute("UPDATE notes_items SET title = CAST(x'ff' AS TEXT) WHERE id = ?1", [id("i3")]))
        .unwrap()
        .unwrap();
    // Fix A: the raw change raised the number; its commit has no change, so the client gets only its marker.
    assert_eq!(client.next().await, commit(server.database.seq().unwrap()));
    let message = server.rows_of(&alice(), ITEMS, &json!({"team": {"_eq": id("t2")}})).unwrap_err().to_string();
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2"])})).await;
    assert_eq!(client.next().await, keys_failure("storage", &message, "k", 1));
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"title": "one"})), set(ITEMS, "i4", json!({"title": "four"}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i1")));
    assert_eq!(client.next().await, commit(seq));
    // A frame that removes t1 and adds t2: the add fails with `storage`, and the remove stays.
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "remove": ids(&["t1"]), "add": ids(&["t2"])})).await;
    assert_eq!(client.next().await, keys_failure("storage", &message, "k", 2));
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"title": "uno"}))]));
    assert_eq!(client.next().await, commit(seq), "t1 left the set: i1 gets no change");
    // The set holds t3 only after an add of t3: the remove of t1 was kept, and t2 joined nothing.
    client.send(json!({"t": "keys", "sub": "k", "n": 3, "add": ids(&["t3"])})).await;
    assert_eq!(client.next().await, keyed("k", 3, seq, &["t3"], rows(&server, ITEMS, &["i4"])));
}

// ---- Limits ----

#[tokio::test]
async fn keys_the_limits_of_a_set_count_each_value_once_and_a_refused_add_changes_nothing() {
    let value = |index: usize| id(&format!("v{index}"));
    // Three values of 26 bytes: 78 bytes.
    let server = serve_with(Limits { key_values: 3, key_set_bytes: 80, ..Limits::default() }).await;
    // No commit comes: the number is the one that the raw SQL of the start left.
    let start = server.database.seq().unwrap();
    let mut client = Client::connect(server.port, &id("alice")).await;
    let sub =
        |sub: &str, values: Vec<String>| json!({"t": "sub", "id": sub, "collection": ITEMS, "keys": {"field": "team", "values": values}});
    client.send(sub("big", vec![value(1), value(2), value(3), value(4)])).await;
    assert_eq!(client.next().await, limited(failure("invalid_keys", "a key subscription holds at most 3 values", "big"), "set"));
    client.send(sub("k", vec![value(1), value(2), value(1), value(3)])).await;
    assert_eq!(client.next().await, snapshot("k", json!([]), start));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": [value(4), value(1)]})).await;
    assert_eq!(client.next().await, limited(keys_failure("invalid_keys", "a key subscription holds at most 3 values", "k", 1), "set"));
    // The limit counts the set after the remove.
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "remove": [value(3)], "add": [value(4), value(4)]})).await;
    assert_eq!(
        client.next().await,
        json!({"t": "keyed", "sub": "k", "n": 2, "seq": start, "values": [value(4)], "rows": [], "full": true})
    );

    let server = serve_with(Limits { key_set_bytes: 60, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(sub("big", vec![value(1), value(2), value(3)])).await;
    assert_eq!(client.next().await, limited(failure("invalid_keys", "a key subscription holds at most 60 bytes of values", "big"), "set"));
    client.send(sub("k", vec![value(1), value(2), value(2)])).await;
    assert_eq!(client.next().await, snapshot("k", json!([]), server.database.seq().unwrap()));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": [value(3)]})).await;
    assert_eq!(
        client.next().await,
        limited(keys_failure("invalid_keys", "a key subscription holds at most 60 bytes of values", "k", 1), "set")
    );
}

#[test]
fn keys_the_default_limits_are_those_of_the_spec() {
    let limits = Limits::default();
    assert_eq!((limits.key_values, limits.key_set_bytes, limits.snapshot_rows), (10_000, 1_048_576, MAX_SNAPSHOT_ROWS));
    assert_eq!((ferrobase_sync::limits::MAX_KEY_VALUES, ferrobase_sync::limits::MAX_KEY_SET_BYTES), (10_000, 1_048_576));
    assert_eq!((limits.connection_key_values, ferrobase_sync::limits::MAX_CONNECTION_KEY_VALUES), (100_000, 100_000));
}

/// The message of a `keys` frame whose `add` or `remove` lists more values than a set holds.
const LIST_MESSAGE: &str = "a keys frame lists at most 10000 values in add and at most 10000 in remove";

/// `count` ULIDs that name no row.
fn other_values(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|index| id(&format!("{prefix}{index}"))).collect()
}

/// Each list of a `keys` frame is bounded by `Limits::key_values` before any work: a longer list is
/// `invalid_keys`, and nothing changes (the remove is not applied, and the `n` is not taken). This is the
/// frame of 10 000 adds that are in the set and 26 000 removes, which fits in one frame.
#[tokio::test]
async fn keys_a_keys_frame_with_a_list_longer_than_a_set_is_refused_before_any_work() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    let mut values = vec![id("t1")];
    values.extend(other_values("v", 9_999));
    client.send(json!({"t": "sub", "id": "k", "collection": ITEMS, "keys": {"field": "team", "values": values}})).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq));
    let mut remove = vec![id("t1")];
    remove.extend(other_values("w", 25_999));
    let frame = json!({"t": "keys", "sub": "k", "n": 1, "add": values, "remove": remove});
    assert!(frame.to_string().len() <= ferrobase_sync::limits::MAX_FRAME_BYTES, "the frame fits");
    client.send(frame).await;
    assert_eq!(client.next().await, limited(keys_failure("invalid_keys", LIST_MESSAGE, "k", 1), "set"));
    let long_add = other_values("x", 10_001);
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": long_add})).await;
    assert_eq!(client.next().await, limited(keys_failure("invalid_keys", LIST_MESSAGE, "k", 1), "set"));
    // t1 is still in the set, and the n 1 is free.
    let seq = write(&server, json!([set(ITEMS, "i1", json!({"title": "one"}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i1")));
    assert_eq!(client.next().await, commit(seq));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "remove": ids(&["t1"])})).await;
    nothing_before_pong(&mut client).await;
}

/// A frame at the bound is handled: 10 000 adds that are all in the set, and 10 000 removes of which one
/// (t1) is in the set. The value that the frame removes and adds again is new, and gets its rows.
#[tokio::test]
async fn keys_a_keys_frame_with_lists_at_the_bound_is_handled() {
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    let mut values = vec![id("t1")];
    values.extend(other_values("v", 9_999));
    client.send(json!({"t": "sub", "id": "k", "collection": ITEMS, "keys": {"field": "team", "values": values}})).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq));
    let mut remove = vec![id("t1")];
    remove.extend(other_values("w", 9_999));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": values, "remove": remove})).await;
    assert_eq!(client.next().await, keyed("k", 1, seq, &["t1"], rows(&server, ITEMS, &["i1"])));
}

/// The key values of all key subscriptions of a connection are at most `Limits::connection_key_values`. A
/// `sub` or an `add` that would pass it is `invalid_keys` (the `keys` with its `n`), and keeps nothing; a
/// `remove` and an `unsub` free their values at once. A value with no rows counts too.
#[tokio::test]
async fn keys_the_key_values_of_a_connection_are_bounded() {
    let server = serve_with(Limits { key_values: 4, connection_key_values: 5, ..Limits::default() }).await;
    // No commit comes: the number is the one that the raw SQL of the start left.
    let start = server.database.seq().unwrap();
    let mut client = Client::connect(server.port, &id("alice")).await;
    let message = "the key subscriptions of a connection hold at most 5 values; send unsub or remove values first";
    let sub =
        |sub: &str, values: Vec<String>| json!({"t": "sub", "id": sub, "collection": ITEMS, "keys": {"field": "team", "values": values}});
    client.send(sub("a", other_values("a", 3))).await;
    assert_eq!(client.next().await, snapshot("a", json!([]), start));
    client.send(sub("b", other_values("b", 3))).await;
    assert_eq!(client.next().await, limited(failure("invalid_keys", message, "b"), "connection"));
    client.send(sub("b", other_values("b", 2))).await;
    assert_eq!(client.next().await, snapshot("b", json!([]), start));
    client.send(json!({"t": "keys", "sub": "a", "n": 1, "add": other_values("c", 1)})).await;
    assert_eq!(client.next().await, limited(keys_failure("invalid_keys", message, "a", 1), "connection"));
    // The count is of the sets after the remove.
    client.send(json!({"t": "keys", "sub": "a", "n": 2, "remove": other_values("a", 1), "add": other_values("c", 1)})).await;
    assert_eq!(
        client.next().await,
        json!({"t": "keyed", "sub": "a", "n": 2, "seq": start, "values": other_values("c", 1), "rows": [], "full": true})
    );
    client.send(json!({"t": "keys", "sub": "b", "n": 1, "remove": other_values("b", 1)})).await;
    client.send(sub("e", other_values("e", 1))).await;
    assert_eq!(client.next().await, snapshot("e", json!([]), start));
    client.send(sub("f", other_values("f", 1))).await;
    assert_eq!(client.next().await, limited(failure("invalid_keys", message, "f"), "connection"));
    client.send(json!({"t": "unsub", "id": "b"})).await;
    client.send(sub("f", other_values("f", 1))).await;
    assert_eq!(client.next().await, snapshot("f", json!([]), start));
}

/// An answer above `MAX_SNAPSHOT_ROWS` is `too_many_rows`: for a `sub` nothing is kept; for an `add` the
/// subscription stays live with its set, and the value joins nothing.
#[tokio::test]
async fn keys_an_answer_above_the_snapshot_rows_is_too_many_rows_and_the_set_stays() {
    let server = serve().await;
    let seq = fixture(&server);
    let many: Vec<Value> = (0..=MAX_SNAPSHOT_ROWS).map(|i| item(&format!("m{i:05}"), "t3", "alice", false)).collect();
    write(&server, Value::Array(many));
    let message = QueryError::TooManyRows { limit: MAX_SNAPSHOT_ROWS }.to_string();
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("big", ITEMS, "team", &["t3"])).await;
    assert_eq!(client.next().await, limited(failure("too_many_rows", &message, "big"), "answer"));
    client.send(keys_sub("k", ITEMS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, ITEMS, &["i1"]), seq + 1));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t3", "t2"])})).await;
    assert_eq!(client.next().await, limited(keys_failure("too_many_rows", &message, "k", 1), "answer"));
    let seq = write(
        &server,
        json!([
            set(ITEMS, "i1", json!({"title": "one"})),
            set(ITEMS, "i3", json!({"title": "three"})),
            set(ITEMS, "m00000", json!({"title": "m"}))
        ]),
    );
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "i1")));
    assert_eq!(client.next().await, commit(seq));
}

/// The rows of a `keyed` count against `MAX_CONNECTION_ROWS`: an `add` whose rows would pass it is
/// `too_many_rows` with the subscription's id, and the subscription stays live with its set.
#[tokio::test]
async fn keys_the_rows_of_a_keyed_count_against_the_connection_rows() {
    assert_eq!(MAX_CONNECTION_ROWS, 100_000);
    let server = serve().await;
    write(&server, json!([team("t1"), team("t2"), team("t3"), team("t4"), team("t5")]));
    let items = |team: &str, count: usize| -> Value {
        Value::Array((0..count).map(|i| item(&format!("{team}x{i:05}"), team, "alice", false)).collect())
    };
    write(&server, items("t1", 10_000));
    write(&server, items("t2", 9_999));
    write(&server, items("t3", 2));
    let seq = write(&server, items("t4", 1));
    let mut client = Client::connect(server.port, &id("alice")).await;
    for i in 0..9 {
        client.send(keys_sub(&format!("s{i}"), ITEMS, "team", &["t1"])).await;
        assert_eq!(client.next().await["rows"].as_array().map(Vec::len), Some(10_000));
    }
    client.send(keys_sub("k", ITEMS, "team", &["t2"])).await;
    assert_eq!(client.next().await["rows"].as_array().map(Vec::len), Some(9_999));
    // 99 999 rows are held: an add of 2 rows does not fit, an add of 1 row does.
    let message = "the subscriptions of a connection hold at most 100000 snapshot rows; send unsub for one first";
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t3"])})).await;
    assert_eq!(client.next().await, limited(keys_failure("too_many_rows", message, "k", 1), "connection"));
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "add": ids(&["t4"])})).await;
    assert_eq!(client.next().await, keyed("k", 2, seq, &["t4"], rows(&server, ITEMS, &["t4x00000"])));
    // The connection holds the limit: an add is refused before its query; the set stays.
    client.send(json!({"t": "keys", "sub": "k", "n": 3, "add": ids(&["t5"])})).await;
    assert_eq!(client.next().await, limited(keys_failure("too_many_rows", message, "k", 3), "connection"));
    // A valid frame applies its remove first, and the row limit counts the rows after it (spec section 9.4):
    // the remove of t4 frees 1 row, so the add of t5 (no row) is answered.
    client.send(json!({"t": "keys", "sub": "k", "n": 4, "remove": ids(&["t4"]), "add": ids(&["t5"])})).await;
    assert_eq!(client.next().await, keyed("k", 4, seq, &["t5"], json!([])));
    // 99 999 rows: the add of t3 (2 rows) is refused after its query; its remove of t5 stays applied.
    client.send(json!({"t": "keys", "sub": "k", "n": 5, "remove": ids(&["t5"]), "add": ids(&["t3"])})).await;
    assert_eq!(client.next().await, limited(keys_failure("too_many_rows", message, "k", 5), "connection"));
    client.send(json!({"t": "keys", "sub": "k", "n": 6, "add": ids(&["t4", "t5"])})).await;
    assert_eq!(client.next().await, keyed("k", 6, seq, &["t4", "t5"], rows(&server, ITEMS, &["t4x00000"])));
    // 100 000 rows: the add is refused before its query; its remove of t5 stays applied as well.
    client.send(json!({"t": "keys", "sub": "k", "n": 7, "remove": ids(&["t5"]), "add": ids(&["t3"])})).await;
    assert_eq!(client.next().await, limited(keys_failure("too_many_rows", message, "k", 7), "connection"));
    // A key sub on a connection at its row limit is refused before its query.
    client.send(keys_sub("over", ITEMS, "team", &["t5"])).await;
    assert_eq!(client.next().await, limited(failure("too_many_rows", message, "over"), "connection"));
    let seq = write(
        &server,
        json!([
            set(ITEMS, "t3x00000", json!({"title": "x"})),
            set(ITEMS, "t4x00000", json!({"title": "y"})),
            item("t5x00000", "t5", "alice", false)
        ]),
    );
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, ITEMS, "t4x00000")), "t3 joined nothing, t5 left");
    assert_eq!(client.next().await, commit(seq));
}

/// Key subscriptions count against `MAX_SUBSCRIPTIONS` as any subscription does.
#[tokio::test]
async fn keys_key_subscriptions_count_against_the_subscriptions_of_a_connection() {
    assert_eq!(MAX_SUBSCRIPTIONS, 100);
    let server = serve().await;
    let seq = fixture(&server);
    let mut client = Client::connect(server.port, &id("alice")).await;
    for index in 0..MAX_SUBSCRIPTIONS {
        let sub = format!("k{index}");
        client.send(keys_sub(&sub, ITEMS, "team", &["t1"])).await;
        assert_eq!(client.next().await, snapshot(&sub, rows(&server, ITEMS, &["i1"]), seq));
    }
    client.send(keys_sub("over", ITEMS, "team", &["t1"])).await;
    let message = "a connection holds at most 100 subscriptions; send unsub for one first";
    assert_eq!(client.next().await, failure("too_many_subscriptions", message, "over"));
    client.send(json!({"t": "unsub", "id": "k0"})).await;
    client.send(keys_sub("over", ITEMS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("over", rows(&server, ITEMS, &["i1"]), seq));
}

/// A key subscription of a dependent collection holds at most `Limits::snapshot_rows` rows: a `sub` above it
/// is `too_many_rows` (the answer's limit) and keeps nothing; an `add` that would take the subscription above it is
/// `too_many_rows` with the subscription's id, the subscription stays live with its set, and the values
/// join nothing.
#[tokio::test]
async fn keys_a_dependent_key_subscription_above_its_rows_is_too_many_rows_and_the_set_stays() {
    let server = serve_with(Limits { snapshot_rows: 2, ..Limits::default() }).await;
    let member = |name: &str, team: &str| json!({"op": "insert", "collection": "notes/members", "row": {"id": id(name), "team": id(team), "user": id("alice")}});
    let task =
        |name: &str, team: &str| json!({"op": "insert", "collection": TASKS, "row": {"id": id(name), "team": id(team), "title": name}});
    let seq = write(
        &server,
        json!([
            team("t1"),
            team("t2"),
            team("t3"),
            member("m1", "t1"),
            member("m2", "t2"),
            member("m3", "t3"),
            task("a1", "t1"),
            task("a2", "t2"),
            task("a3", "t2"),
            task("a4", "t3")
        ]),
    );
    let message = QueryError::TooManyRows { limit: 2 }.to_string();
    let mut client = Client::connect(server.port, &id("alice")).await;
    client.send(keys_sub("big", TASKS, "team", &["t1", "t2"])).await;
    // A snapshot above the limit: the database refuses the answer, as at the production limit.
    assert_eq!(client.next().await, limited(failure("too_many_rows", &message, "big"), "answer"));
    client.send(keys_sub("k", TASKS, "team", &["t1"])).await;
    assert_eq!(client.next().await, snapshot("k", rows(&server, TASKS, &["a1"]), seq));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": ids(&["t2"])})).await;
    assert_eq!(client.next().await, limited(keys_failure("too_many_rows", &message, "k", 1), "subscription"));
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "add": ids(&["t3"])})).await;
    assert_eq!(client.next().await, keyed("k", 2, seq, &["t3"], rows(&server, TASKS, &["a4"])));
    let seq = write(&server, json!([set(TASKS, "a1", json!({"title": "one"})), set(TASKS, "a2", json!({"title": "two"}))]));
    assert_eq!(client.next().await, change("k", seq, "update", row(&server, TASKS, "a1")), "t2 did not join");
    assert_eq!(client.next().await, commit(seq));
}

/// A removed value frees the rows of the answer that added it, from the subscription and from the
/// connection: the same value added and removed again and again never reaches `MAX_CONNECTION_ROWS`, for a
/// full `keyed` and for a delta `keyed` (`full: false`).
#[tokio::test]
async fn keys_a_removed_value_frees_the_rows_of_its_answer() {
    const ROWS: usize = 2_000;
    let cycles = MAX_CONNECTION_ROWS / ROWS + 2;
    let server = serve_with(Limits { rate_burst: 1_000, ..Limits::default() }).await;
    write(&server, json!([team("t1"), team("t2")]));
    let (mut client, ready) = Client::connect_resuming(server.port, &id("alice"), None).await;
    let since = ready["seq"].as_u64().unwrap();
    // The rows are written after the ready's seq, so that a delta from it holds them all.
    let seq = write(&server, Value::Array((0..ROWS).map(|i| item(&format!("r{i:05}"), "t1", "alice", false)).collect()));
    assert_eq!(client.next().await, commit(seq));
    client.send(keys_sub("k", ITEMS, "team", &["t2"])).await;
    assert_eq!(client.next().await["t"], "snapshot");
    let mut n = 0;
    for full in [true, false] {
        for _ in 0..cycles {
            n += 1;
            let mut add = json!({"t": "keys", "sub": "k", "n": n, "add": ids(&["t1"])});
            if !full {
                add["since"] = json!(since);
            }
            client.send(add).await;
            let answer = client.next().await;
            assert_eq!(
                (answer["t"].as_str(), answer["full"].as_bool(), answer["rows"].as_array().map(Vec::len)),
                (Some("keyed"), Some(full), Some(ROWS)),
                "{}",
                answer["message"]
            );
            n += 1;
            client.send(json!({"t": "keys", "sub": "k", "n": n, "remove": ids(&["t1"])})).await;
        }
    }
    nothing_before_pong(&mut client).await;
}
