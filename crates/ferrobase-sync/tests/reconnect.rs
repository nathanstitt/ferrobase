//! Reconnect by sequence number on the wire (spec section 8, and section 15, "Fallbacks"). A resumed
//! connection that sends `sub` with `since: N` gets a `delta` (the rows changed after N that match, and
//! deletes), when the server can give one, else a `snapshot`. After either, the live feed continues from
//! its `seq` with no gap and no repeat.
use ferrobase_data::{MAX_DELTA_ENTRIES, User};
use ferrobase_sync::{
    protocol::{ClientMessage, ServerMessage},
    server::MAX_CONNECTION_ROWS,
    test_support::{Client, Held, TEST_SCHEMA_VERSION, TestServer, start, test_id},
};
use serde_json::{Value, json};

/// `notes`: readable when not private or owned by the user; `secret` is readable by the row's owner.
/// `tasks` is dependent: a member of its project reads it.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "int", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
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
        "tasks": {
            "fields": { "project": { "type": "text", "required": true }, "title": { "type": "text", "required": false } },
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

fn note(id: &str, title: &str, owner: &str, private: bool) -> Value {
    json!({"op": "insert", "collection": NOTES, "row": {"id": id, "title": title, "owner": owner, "private": private, "secret": 7}})
}

fn update(id: &str, set: Value) -> Value {
    json!({"op": "update", "collection": NOTES, "id": id, "set": set})
}

fn delete(id: &str) -> Value {
    json!({"op": "delete", "collection": NOTES, "id": id})
}

/// A write of the setup, with full authority: the tests change rows that alice cannot read.
fn write(server: &TestServer, ops: Value) -> u64 {
    server.write_full(ops).unwrap()
}

/// Sends a `sub` of `collection` with `where: null` and the keys of `extra`, and returns the answer: the
/// first frame for this id. The `change` and `commit` frames of the other subscriptions before it are dropped.
async fn sub(client: &mut Client, id: &str, collection: &str, extra: Value) -> Value {
    let mut frame = json!({"t": "sub", "id": id, "collection": collection, "where": null});
    for (key, value) in extra.as_object().expect("extra is an object") {
        frame[key] = value.clone();
    }
    client.send(frame).await;
    loop {
        let answer = client.next().await;
        if answer["sub"] == id || answer["id"] == id {
            return answer;
        }
        assert!(answer["t"] == "change" || answer["t"] == "commit", "{answer}");
    }
}

/// The session of a first connection of `who`.
async fn session_of(server: &TestServer, who: &str) -> String {
    let (_client, ready) = Client::connect_resuming(server.port, who, None).await;
    ready["session"].as_str().unwrap().to_string()
}

/// A resumed connection of `who`: `ready.resumed` is true.
async fn resumed(server: &TestServer, who: &str, session: &str) -> Client {
    let (client, ready) = Client::connect_resuming(server.port, who, Some(session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    client
}

/// The rows of `address` for `who`, as a new snapshot gives them, by id.
fn rows_now(server: &TestServer, who: &User, address: &str) -> std::collections::BTreeMap<String, Value> {
    server.rows_of(who, address, &Value::Null).unwrap()
}

fn row(server: &TestServer, who: &User, id: &str) -> Value {
    rows_now(server, who, NOTES).remove(id).unwrap_or_else(|| panic!("{who:?} cannot read {id}"))
}

// ---- The wire ----

#[test]
fn sub_with_since_and_delta_have_the_json_of_the_spec() {
    let text = r#"{"t":"sub","id":"s9","collection":"notes/notes","where":null,"orderBy":[{"field":"title","direction":"asc","nulls":"first"}],"until":{"value":"e"},"since":57}"#;
    let ClientMessage::Sub { since, until, .. } = serde_json::from_str(text).unwrap() else { panic!("not a sub") };
    assert_eq!(since, Some(57));
    assert!(until.is_some());
    let plain: ClientMessage = serde_json::from_str(r#"{"t":"sub","id":"s","collection":"notes/notes","where":null}"#).unwrap();
    assert!(matches!(plain, ClientMessage::Sub { since: None, .. }));
    let row: ferrobase_data::Row =
        serde_json::from_value(json!({"id": test_id("n4"), "title": "c", "private": false, "owner": test_id("bob"), "_version": 2}))
            .unwrap();
    let delta = ServerMessage::Delta {
        sub: "s9".into(),
        since: 57,
        seq: 63,
        rows: vec![row],
        deletes: vec![test_id("n2").into(), test_id("n8").into()],
        expanded: None,
    };
    assert_eq!(
        serde_json::to_string(&delta).unwrap(),
        format!(
            r#"{{"t":"delta","sub":"s9","since":57,"seq":63,"rows":[{{"_version":2,"id":"{}","owner":"{}","private":false,"title":"c"}}],"deletes":["{}","{}"]}}"#,
            test_id("n4"),
            test_id("bob"),
            test_id("n2"),
            test_id("n8")
        )
    );
}

#[tokio::test]
async fn a_since_that_is_not_an_unsigned_integer_is_invalid_message() {
    let server = serve().await;
    let session = session_of(&server, &test_id("alice")).await;
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    for since in [json!(-1), json!(1.5), json!("3"), Value::Null, json!(18_446_744_073_709_551_616.0_f64), json!({"seq": 1})] {
        let answer = sub(&mut client, "s", NOTES, json!({"since": since})).await;
        assert_eq!(
            (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
            (Some("error"), Some("invalid_message"), Some("s")),
            "{since}: {answer}"
        );
    }
}

// ---- A stop that was not clean (spec section 8.10) ----

/// A client that held a snapshot of `notes` and its session, and a server that has one more commit after it: the
/// `since` of the client is then below the `seq` of a new `ready`, so only a resumed connection gets a delta.
async fn held_before_a_stop(server: &TestServer) -> (String, u64) {
    write(server, json!([note(&test_id("n1"), "a", &test_id("alice"), false)]));
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let session = ready["session"].as_str().unwrap().to_string();
    let snapshot = sub(&mut client, "s", NOTES, json!({})).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    let since = snapshot["seq"].as_u64().unwrap();
    drop(client);
    write(server, json!([note(&test_id("n2"), "b", &test_id("alice"), false)]));
    (session, since)
}

#[tokio::test]
async fn a_client_of_a_server_that_did_not_stop_in_order_is_not_resumed_and_takes_snapshots() {
    let server = serve().await;
    let (session, since) = held_before_a_stop(&server).await;
    let server = server.restart_unclean(TEST_SCHEMA_VERSION).await;
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], false, "{ready}");
    assert_ne!(ready["session"], json!(session), "{ready}");
    let answer = sub(&mut client, "s", NOTES, json!({"since": since})).await;
    is_snapshot_of_now(&server, &answer, NOTES);

    // The twin: a server that stopped in order resumes the client, and the same `sub` gets a delta.
    let server = serve().await;
    let (session, since) = held_before_a_stop(&server).await;
    let server = server.restart(TEST_SCHEMA_VERSION, None).await;
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    let answer = sub(&mut client, "s", NOTES, json!({"since": since})).await;
    assert_eq!(answer["t"], "delta", "{answer}");
}

// ---- The delta, then the live feed ----

#[tokio::test]
async fn a_resumed_sub_with_since_gets_a_delta_and_then_the_feed_continues_with_no_gap_and_no_repeat() {
    let server = serve().await;
    let (a, b) = (alice(), user(&test_id("bob")));
    write(
        &server,
        json!([
            note(&test_id("n1"), "a", &test_id("alice"), false),
            note(&test_id("n2"), "b", &test_id("bob"), false),
            note(&test_id("n3"), "c", &test_id("bob"), false)
        ]),
    );
    let session = session_of(&server, &test_id("alice")).await;
    // The client held a snapshot at N.
    let mut first = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    let snapshot = sub(&mut first, "s", NOTES, json!({})).await;
    held.apply(&snapshot);
    let n = snapshot["seq"].as_u64().unwrap();
    drop(first);
    // While it is away: n1 changes, n2 becomes private to bob, n3 goes, n4 comes; and a write of bob's hidden field.
    write(
        &server,
        json!([update(&test_id("n1"), json!({"title": "a2"})), update(&test_id("n2"), json!({"private": true})), delete(&test_id("n3"))]),
    );
    write(&server, json!([note(&test_id("n4"), "d", &test_id("alice"), false), update(&test_id("n2"), json!({"secret": 8}))]));
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    held.reconnect();
    // Commits after the reconnect and before the sub is handled: at or below the delta's seq they give no change.
    let racing = server.write_as(&b, json!([note(&test_id("n5"), "e", &test_id("bob"), false)])).unwrap();
    client.send(json!({"t": "sub", "id": "s", "collection": NOTES, "where": null, "since": n})).await;
    // The connection handles the racing commit before or after the sub: its marker can come first.
    let delta = loop {
        let frame = client.next().await;
        if frame["t"] != "commit" {
            break frame;
        }
        assert_eq!(frame, json!({"t": "commit", "seq": racing}));
        held.apply(&frame);
    };
    assert_eq!(delta["t"], "delta", "{delta}");
    let seq = delta["seq"].as_u64().unwrap();
    assert!(seq >= racing - 1, "{delta}");
    let mut expected_rows = vec![row(&server, &a, &test_id("n1")), row(&server, &a, &test_id("n4"))];
    let mut expected_deletes = vec![json!(test_id("n2")), json!(test_id("n3"))];
    if seq >= racing {
        expected_rows.push(row(&server, &a, &test_id("n5")));
    }
    expected_deletes.sort_by_key(|id| id.as_str().map(str::to_string));
    assert_eq!(delta, json!({"t": "delta", "sub": "s", "since": n, "seq": seq, "rows": expected_rows, "deletes": expected_deletes}));
    held.apply(&delta);
    let last = write(&server, json!([update(&test_id("n4"), json!({"title": "d2"})), note(&test_id("n6"), "f", &test_id("alice"), false)]));
    let frames = client.apply_until_commit(&mut held, last).await;
    for frame in &frames {
        if frame["t"] == "change" {
            assert!(frame["seq"].as_u64().unwrap() > seq, "a change at or below the delta's seq: {frame}");
        }
    }
    let changes: Vec<&Value> = frames.iter().filter(|frame| frame["t"] == "change").collect();
    let wanted = if seq >= racing { 2 } else { 3 };
    assert_eq!(changes.len(), wanted, "n5 once (from the delta or from the feed), then n4 and n6: {frames:?}");
    assert_eq!(held.subs["s"], rows_now(&server, &a, NOTES));
    assert_eq!((held.unknown_updates, held.unknown_deletes), (0, 0));
    client.expect_nothing_before_pong().await;
}

/// An id that is deleted and inserted again keeps a rising `_version` (spec section 11.4): a client that
/// applies "the higher `_version` wins" takes the new row. A live subscription sees the delete and then the
/// insert with a higher version; a delta over the delete and the insert gives the new row with that version.
#[tokio::test]
async fn an_id_that_is_deleted_and_inserted_again_comes_with_a_higher_version_live_and_in_a_delta() {
    let server = serve().await;
    let n1 = test_id("n1");
    let alice_id = test_id("alice");
    write(&server, json!([note(&n1, "a", &alice_id, false)]));
    write(&server, json!([update(&n1, json!({"title": "a2"}))]));
    let session = session_of(&server, &alice_id).await;
    let mut client = Client::connect(server.port, &alice_id).await;
    let snapshot = sub(&mut client, "s", NOTES, json!({})).await;
    assert_eq!(snapshot["rows"][0]["_version"], 2, "{snapshot}");
    let n = snapshot["seq"].as_u64().unwrap();
    let mut held = Held::default();
    held.apply(&snapshot);
    let deleted = write(&server, json!([delete(&n1)]));
    let inserted = write(&server, json!([note(&n1, "b", &alice_id, false)]));
    let row_now = row(&server, &alice(), &n1);
    assert_eq!(row_now["_version"], 3, "{row_now}");
    let frames = client.apply_until_commit(&mut held, inserted).await;
    assert_eq!(
        frames,
        [
            json!({"t": "change", "sub": "s", "seq": deleted, "event": "delete", "id": n1}),
            json!({"t": "commit", "seq": deleted}),
            json!({"t": "change", "sub": "s", "seq": inserted, "event": "insert", "row": row_now}),
            json!({"t": "commit", "seq": inserted}),
        ]
    );
    assert_eq!(held.subs["s"], rows_now(&server, &alice(), NOTES));
    drop(client);
    // A delete and an insert in one commit: the row goes on from 3.
    let both = write(&server, json!([delete(&n1), note(&n1, "c", &alice_id, false)]));
    let row_now = row(&server, &alice(), &n1);
    assert_eq!(row_now["_version"], 4, "{row_now}");
    // A client that held the row at version 2 resumes from `n`: the delta has the new row.
    let mut client = resumed(&server, &alice_id, &session).await;
    let delta = sub(&mut client, "s", NOTES, json!({"since": n})).await;
    assert_eq!(delta, json!({"t": "delta", "sub": "s", "since": n, "seq": both, "rows": [row_now], "deletes": []}));
}

#[tokio::test]
async fn a_delta_row_is_projected_and_a_row_the_user_cannot_read_is_an_id_in_deletes() {
    let server = serve().await;
    let (a, b) = (alice(), user(&test_id("bob")));
    write(&server, json!([note(&test_id("n1"), "a", &test_id("alice"), false)]));
    let n = server.database.seq().unwrap();
    let session = session_of(&server, &test_id("bob")).await;
    write(&server, json!([update(&test_id("n1"), json!({"secret": 9})), note(&test_id("p1"), "private", &test_id("alice"), true)]));
    let mut client = resumed(&server, &test_id("bob"), &session).await;
    let delta = sub(&mut client, "s", NOTES, json!({"since": n})).await;
    assert_eq!(
        delta,
        json!({"t": "delta", "sub": "s", "since": n, "seq": n + 1, "rows": [row(&server, &b, &test_id("n1"))], "deletes": [test_id("p1")]})
    );
    assert!(delta["rows"][0].get("secret").is_none(), "{delta}");
    assert_eq!(row(&server, &a, &test_id("n1"))["secret"], 9, "the owner reads it");
}

#[tokio::test]
async fn a_window_with_until_and_since_gets_a_delta_of_its_range() {
    let server = serve().await;
    write(
        &server,
        json!([
            note(&test_id("a"), "a", &test_id("alice"), false),
            note(&test_id("b"), "b", &test_id("alice"), false),
            note(&test_id("d"), "d", &test_id("alice"), false)
        ]),
    );
    let order = json!([{"field": "title", "direction": "asc", "nulls": "last"}]);
    let mut first = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut first, "w", NOTES, json!({"orderBy": order, "limit": 2})).await;
    assert_eq!(snapshot["until"], json!({"value": "b"}));
    let n = snapshot["seq"].as_u64().unwrap();
    let session = session_of(&server, &test_id("alice")).await;
    // a leaves the range, d enters it, c is new inside it, e is new after it.
    write(
        &server,
        json!([
            update(&test_id("a"), json!({"title": "z"})),
            update(&test_id("d"), json!({"title": "a0"})),
            note(&test_id("c"), "b", &test_id("alice"), false),
            note(&test_id("e"), "x", &test_id("alice"), false)
        ]),
    );
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    let delta = sub(&mut client, "w", NOTES, json!({"orderBy": order, "until": {"value": "b"}, "since": n})).await;
    let a = alice();
    assert_eq!(
        delta,
        json!({"t": "delta", "sub": "w", "since": n, "seq": n + 1, "rows": [row(&server, &a, &test_id("c")), row(&server, &a, &test_id("d"))], "deletes": [test_id("a"), test_id("e")]})
    );
    // The live window keeps the range: an insert after the end gives nothing, one inside is an insert.
    let seq = write(&server, json!([note(&test_id("f"), "y", &test_id("alice"), false)]));
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    let seq = write(&server, json!([note(&test_id("g"), "a", &test_id("alice"), false)]));
    assert_eq!(
        client.next().await,
        json!({"t": "change", "sub": "w", "seq": seq, "event": "insert", "row": row(&server, &a, &test_id("g"))})
    );
    // An open window (no until) takes a delta of the filter alone.
    let open = sub(&mut client, "o", NOTES, json!({"orderBy": order, "since": n})).await;
    assert_eq!(open["t"], "delta", "{open}");
    assert_eq!(open["deletes"], json!([]));
}

// ---- The fallbacks: each gives a snapshot ----

/// Writes 3 notes, takes the session, and returns it with N, the seq after one more commit.
async fn history(server: &TestServer) -> (String, u64) {
    write(server, json!([note(&test_id("n1"), "a", &test_id("alice"), false), note(&test_id("n2"), "b", &test_id("alice"), false)]));
    let n = write(server, json!([note(&test_id("n3"), "c", &test_id("alice"), false)]));
    write(server, json!([delete(&test_id("n1"))]));
    (session_of(server, &test_id("alice")).await, n)
}

fn is_snapshot_of_now(server: &TestServer, answer: &Value, address: &str) {
    assert_eq!(answer["t"], "snapshot", "{answer}");
    let rows: Vec<Value> = rows_now(server, &alice(), address).into_values().collect();
    assert_eq!(answer["rows"], Value::Array(rows), "{answer}");
    assert_eq!(answer["seq"], server.database.seq().unwrap());
}

/// A connection that is not resumed ignores a `since` below the `seq` of its `ready`.
#[tokio::test]
async fn a_connection_that_is_not_resumed_ignores_every_since_below_its_ready() {
    let server = serve().await;
    let (session, n) = history(&server).await;
    for resume in [None, Some("00000000000000000000000000000000"), Some(&session[..31])] {
        let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), resume).await;
        assert_eq!(ready["resumed"], false);
        for id in ["s1", "s2"] {
            let answer = sub(&mut client, id, NOTES, json!({"since": n})).await;
            is_snapshot_of_now(&server, &answer, NOTES);
        }
    }
    // Another user with the session of alice is not resumed either.
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("bob"), Some(&session)).await;
    assert_eq!(ready["resumed"], false);
    assert_eq!(sub(&mut client, "s", NOTES, json!({"since": n})).await["t"], "snapshot");
}

/// Spec section 12: on a connection that is not resumed, a `since` at or above the `seq` of its `ready` came
/// from a frame of this connection, so it gets a delta; a `since` below it gets a snapshot.
#[tokio::test]
async fn a_connection_that_is_not_resumed_gives_a_delta_from_a_since_at_or_above_the_seq_of_its_ready() {
    let server = serve().await;
    let (_, n) = history(&server).await;
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let ready_seq = ready["seq"].as_u64().unwrap();
    assert_eq!((ready["resumed"].as_bool(), ready_seq), (Some(false), n + 1));
    let below = sub(&mut client, "below", NOTES, json!({"since": ready_seq - 1})).await;
    is_snapshot_of_now(&server, &below, NOTES);
    let at = sub(&mut client, "at", NOTES, json!({"since": ready_seq})).await;
    assert_eq!(at, json!({"t": "delta", "sub": "at", "since": ready_seq, "seq": ready_seq, "rows": [], "deletes": []}));
    let seq = write(&server, json!([note(&test_id("n7"), "g", &test_id("alice"), false)]));
    let change = json!({"t": "change", "sub": "at", "seq": seq, "event": "insert", "row": row(&server, &alice(), &test_id("n7"))});
    let below_change = json!({"t": "change", "sub": "below", "seq": seq, "event": "insert", "row": row(&server, &alice(), &test_id("n7"))});
    assert_eq!(client.next().await, change);
    assert_eq!(client.next().await, below_change);
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}));
    let above = sub(&mut client, "above", NOTES, json!({"since": seq})).await;
    assert_eq!(above, json!({"t": "delta", "sub": "above", "since": seq, "seq": seq, "rows": [], "deletes": []}));
    let between = sub(&mut client, "between", NOTES, json!({"since": ready_seq})).await;
    assert_eq!(
        between,
        json!({"t": "delta", "sub": "between", "since": ready_seq, "seq": seq, "rows": [row(&server, &alice(), &test_id("n7"))], "deletes": []})
    );
}

#[tokio::test]
async fn a_since_below_the_horizon_gets_a_snapshot() {
    let server = serve().await;
    let (session, n) = history(&server).await;
    server.database.raise_horizon().unwrap();
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    let answer = sub(&mut client, "s", NOTES, json!({"since": n})).await;
    is_snapshot_of_now(&server, &answer, NOTES);
    let at = sub(&mut client, "t", NOTES, json!({"since": server.database.horizon().unwrap()})).await;
    assert_eq!(at["t"], "delta", "{at}");
}

#[tokio::test]
async fn a_since_above_the_current_number_gets_a_snapshot() {
    let server = serve().await;
    let (session, _) = history(&server).await;
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    let seq = server.database.seq().unwrap();
    for since in [seq + 1, u64::MAX] {
        let answer = sub(&mut client, &format!("s{since}"), NOTES, json!({"since": since})).await;
        is_snapshot_of_now(&server, &answer, NOTES);
    }
}

#[tokio::test]
async fn a_dependent_collection_gets_a_snapshot_and_its_feed_works() {
    let server = serve().await;
    let member = json!({"op": "insert", "collection": "notes/members", "row": {"id": test_id("m1"), "project": test_id("p1"), "user": test_id("alice")}});
    let task = |id: &str| json!({"op": "insert", "collection": TASKS, "row": {"id": id, "project": test_id("p1"), "title": id}});
    write(&server, json!([member, task(&test_id("t1"))]));
    let n = write(&server, json!([task(&test_id("t2"))]));
    let session = session_of(&server, &test_id("alice")).await;
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    let answer = sub(&mut client, "s", TASKS, json!({"since": n})).await;
    is_snapshot_of_now(&server, &answer, TASKS);
    let seq = write(&server, json!([task(&test_id("t3"))]));
    let change = client.next().await;
    assert_eq!((change["t"].as_str(), change["event"].as_str(), change["seq"].as_u64()), (Some("change"), Some("insert"), Some(seq)));
}

#[tokio::test]
async fn a_delta_of_more_than_10000_entries_gets_a_snapshot() {
    let server = serve().await;
    // The start's raw SQL moved the number and the horizon: `since` starts there, so the snapshot below comes from the
    // size of the delta and not from the horizon.
    let base = server.database.seq().unwrap();
    assert_eq!(server.database.horizon().unwrap(), base);
    let session = session_of(&server, &test_id("alice")).await;
    let many: Vec<Value> = (0..=MAX_DELTA_ENTRIES).map(|i| note(&test_id(&format!("m{i:05}")), "t", &test_id("bob"), true)).collect();
    write(&server, Value::Array(many));
    // Bob's private rows: alice reads none of them, but each is a delete of the delta.
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    let answer = sub(&mut client, "s", NOTES, json!({"since": base})).await;
    assert_eq!(answer, json!({"t": "snapshot", "sub": "s", "rows": [], "seq": base + 1}));
    write(&server, json!([delete(&test_id("m00000"))]));
    // 10 000 entries are a delta.
    let delta = sub(&mut client, "d", NOTES, json!({"since": base + 1})).await;
    assert_eq!(delta, json!({"t": "delta", "sub": "d", "since": base + 1, "seq": base + 2, "rows": [], "deletes": [test_id("m00000")]}));
}

#[tokio::test]
async fn a_window_sent_with_limit_and_since_gets_a_snapshot() {
    let server = serve().await;
    let (session, n) = history(&server).await;
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    let order = json!([{"field": "title", "direction": "asc", "nulls": "last"}]);
    let answer = sub(&mut client, "w", NOTES, json!({"orderBy": order, "limit": 1, "since": n})).await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    assert_eq!(answer["until"], json!({"value": "b"}));
}

#[tokio::test]
async fn a_refused_sub_with_since_keeps_nothing_and_its_errors_are_those_of_a_snapshot() {
    let server = serve().await;
    let (session, n) = history(&server).await;
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    let order = json!([{"field": "title", "direction": "asc", "nulls": "last"}]);
    let answer = sub(&mut client, "w", NOTES, json!({"orderBy": order, "until": {"value": 3}, "since": n})).await;
    assert_eq!(
        answer,
        json!({"t": "error", "code": "invalid_order", "message": "invalid order: the until value does not fit the field \"title\"", "id": "w"})
    );
    let bad = sub(&mut client, "f", NOTES, json!({"where": {"nope": {"_eq": 1}}, "since": n})).await;
    assert_eq!((bad["code"].as_str(), bad["id"].as_str()), (Some("invalid_expression"), Some("f")));
    let seq = write(&server, json!([note(&test_id("n9"), "z", &test_id("alice"), false)]));
    assert_eq!(client.next().await, json!({"t": "commit", "seq": seq}), "nothing was kept");
}

// ---- The rows of a delta count against the connection's limit ----

#[tokio::test]
async fn the_rows_of_a_delta_count_against_the_connection_rows_and_unsub_frees_them() {
    assert_eq!(MAX_CONNECTION_ROWS, 100_000);
    let server = serve().await;
    let many: Vec<Value> = (0..10_000).map(|i| note(&test_id(&format!("m{i:05}")), "t", &test_id("alice"), false)).collect();
    write(&server, Value::Array(many));
    let n = server.database.seq().unwrap();
    let session = session_of(&server, &test_id("alice")).await;
    let mut client = resumed(&server, &test_id("alice"), &session).await;
    for i in 0..9 {
        let snapshot = sub(&mut client, &format!("s{i}"), NOTES, json!({})).await;
        assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(10_000));
    }
    let most = sub(&mut client, "most", NOTES, json!({"where": {"id": {"_neq": test_id("m00000")}}})).await;
    assert_eq!(most["rows"].as_array().map(Vec::len), Some(9_999));
    // 99 999 rows are held. A delta of 2 rows does not fit; a delta of 1 row does.
    write(&server, json!([note(&test_id("x1"), "x", &test_id("alice"), false)]));
    write(&server, json!([note(&test_id("x2"), "x", &test_id("alice"), false)]));
    let message = "the subscriptions of a connection hold at most 100000 snapshot rows; send unsub for one first";
    assert_eq!(
        sub(&mut client, "two", NOTES, json!({"since": n})).await,
        json!({"t": "error", "code": "too_many_rows", "message": message, "id": "two", "limit": "connection"})
    );
    let one = sub(&mut client, "one", NOTES, json!({"since": n + 1})).await;
    assert_eq!((one["t"].as_str(), one["rows"].as_array().map(Vec::len)), (Some("delta"), Some(1)));
    // The connection holds 100 000 rows: a sub is refused before its query.
    let none = sub(&mut client, "none", NOTES, json!({"since": n + 2})).await;
    assert_eq!((none["code"].as_str(), none["limit"].as_str()), (Some("too_many_rows"), Some("connection")), "{none}");
    client.send(json!({"t": "unsub", "id": "one"})).await;
    let again = sub(&mut client, "again", NOTES, json!({"since": n + 1})).await;
    assert_eq!(again["t"], "delta", "{again}");
}

// ---- Cuts that the property test reaches by chance, forced here ----

/// A cut between the `change` frames of a commit and its `commit` frame: the client's number stays at its last
/// complete commit (the snapshot's), so the resumed `sub` gets a delta with both rows of the cut commit; then a
/// cut while a resumed `sub` is unanswered: the next resumed `sub` with the same number gets the same delta.
#[tokio::test]
async fn a_cut_inside_a_commit_and_a_cut_during_a_sub_resume_with_a_delta_of_what_was_cut() {
    let server = serve().await;
    let a = alice();
    write(&server, json!([note(&test_id("n1"), "a", &test_id("alice"), false)]));
    let session = session_of(&server, &test_id("alice")).await;
    let mut first = resumed(&server, &test_id("alice"), &session).await;
    let mut held = Held::default();
    let snapshot = sub(&mut first, "s", NOTES, json!({})).await;
    held.apply(&snapshot);
    let n = snapshot["seq"].as_u64().unwrap();
    let cut =
        write(&server, json!([note(&test_id("n2"), "b", &test_id("alice"), false), note(&test_id("n3"), "c", &test_id("bob"), false)]));
    let change = first.next().await;
    assert_eq!((change["t"].as_str(), change["seq"].as_u64()), (Some("change"), Some(cut)), "{change}");
    held.apply(&change);
    drop(first);
    assert_eq!(held.applied("s"), Some(n), "the cut commit's frame did not come: the number is the snapshot's");

    // The resumed `sub` is cut before its answer.
    let mut second = resumed(&server, &test_id("alice"), &session).await;
    second.send(json!({"t": "sub", "id": "s", "collection": NOTES, "where": null, "since": n})).await;
    drop(second);

    let mut client = resumed(&server, &test_id("alice"), &session).await;
    held.reconnect();
    let delta = sub(&mut client, "s", NOTES, json!({"since": n})).await;
    assert_eq!(delta["t"], "delta", "{delta}");
    assert_eq!(delta["rows"], json!([row(&server, &a, &test_id("n2")), row(&server, &a, &test_id("n3"))]), "{delta}");
    held.apply(&delta);
    assert_eq!(held.subs["s"], rows_now(&server, &a, NOTES));
}

/// A client that holds the snapshot of `NOTES` in `held` while raw SQL changes the title of `n1` (the row keeps its
/// `_seq`), and then, with `commit_after`, a commit of a new note. It applies each frame until its socket closes, as a
/// client does, and returns the server, the session and the close code.
async fn across_a_raw_change(commit_after: bool, held: &mut Held) -> (TestServer, String, Option<u16>) {
    let server = serve().await;
    write(&server, json!([note(&test_id("n1"), "a", &test_id("alice"), false)]));
    let session = session_of(&server, &test_id("alice")).await;
    let mut first = resumed(&server, &test_id("alice"), &session).await;
    let snapshot = sub(&mut first, "s", NOTES, json!({})).await;
    held.apply(&snapshot);
    server
        .database
        .with_writer(|conn| conn.execute("UPDATE notes_notes SET title = 'raw' WHERE id = ?1", [test_id("n1")]))
        .unwrap()
        .unwrap();
    if commit_after {
        write(&server, json!([note(&test_id("n2"), "b", &test_id("alice"), false)]));
    }
    let code = loop {
        match first.next_or_close().await {
            Ok(frame) => held.apply(&frame),
            Err(code) => break code,
        }
    };
    (server, session, code)
}

/// Fix A: a raw change (rows keep their `_seq`) gives a connected client no frame: the raise closes its socket with 1012
/// `data_changed`, before any later commit can reach it. Its number stays below the horizon that the raise set, so at
/// its next connect its `since` gets a snapshot with the new row, not an empty delta that would keep the old row for
/// good. The twin has a commit after the raw change: it does not reach the closed socket, so the number of the client
/// does not pass the horizon while it holds the old row.
#[tokio::test]
async fn a_client_connected_across_a_raw_change_gets_a_snapshot_at_its_next_connect() {
    for commit_after in [false, true] {
        let mut held = Held::default();
        let (server, session, code) = across_a_raw_change(commit_after, &mut held).await;
        assert_eq!(code, Some(1012), "commit after: {commit_after}");
        let since = held.applied("s").unwrap();
        assert!(since < server.database.horizon().unwrap(), "commit after: {commit_after}: {since} is below the horizon");

        let mut client = resumed(&server, &test_id("alice"), &session).await;
        held.reconnect();
        let answer = sub(&mut client, "s", NOTES, json!({"since": since})).await;
        is_snapshot_of_now(&server, &answer, NOTES);
        held.apply(&answer);
        assert_eq!(held.subs["s"], rows_now(&server, &alice(), NOTES), "commit after: {commit_after}");
        assert_eq!(held.subs["s"][&test_id("n1")]["title"], "raw", "commit after: {commit_after}");
    }
}
