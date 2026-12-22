//! Expand as a prefetch on the wire (spec 2b, Part B, sections 8, 10 and 12): the JSON of `sub` with `expand`
//! and of the frames with `expanded`; each refusal of a path; the `expanded` of a `snapshot` (the nodes in
//! breadth-first order, the cap of a back node, the rules of each node's collection, a window, the left-out
//! rule), of a `delta`, of a `keyed` and of a `change` (an insert, an update of a link field, a row that enters
//! by an update, the bound of rows for each commit, the switch `Limits::prefetch` and a feed with no free
//! permit); the rows of `expanded` do not count against the rows of a connection. The example of spec section
//! 8 goes over the wire as written.
//!
//! The tests run on tokio's current-thread runtime: `TestServer::write_as` blocks that thread until the
//! commit. No test waits for a time.
//!
//! Ids are ULIDs: the tests name a row or a user by a short name, `write` stores `test_id` of each name in an id
//! or a link field, and `sub_of`, `frames_until_commit` and `next_named` give the frames with each test id back
//! as its name.
use ferrobase_data::{ExpandLimits, MAX_BACK_RELATION_ROWS, MAX_EXPAND_PATH_BYTES, MAX_SNAPSHOT_ROWS, Row, RowId, User, is_ulid, test_id};
use ferrobase_sync::{
    limits::{HubConfig, Limits, MAX_PREFETCH_ROWS},
    protocol::{ClientMessage, Event, ExpandedNode, ServerMessage},
    server::MAX_CONNECTION_ROWS,
    test_support::{Client, TestServer, start, start_with_back_relation_rows, start_with_config},
};
use futures_util::FutureExt;
use serde_json::{Value, json};

/// Package `notes`:
/// - `authors`: a user reads an author that is not private, and the own one (`user`); `secret` only the
///   author's own user reads.
/// - `notes`: a user reads a note that is not private, and the own ones (`owner`). `author` points to
///   `authors`; `secret_author` too, but only the owner reads it, so no expand may go through it.
/// - `comments`: as `notes`. `note` points to `notes` and has an index; `loose` points to `notes` and has no
///   index; `author` points to `authors` and has an index.
/// - `tasks` is dependent: a user reads the tasks of a project that a `members` row of the user names. Its
///   `author` points to `authors` and has an index.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "authors": {
            "fields": {
                "name": { "type": "text", "required": false },
                "user": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "user": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "user": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "secret_author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false,
                                   "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false },
                "loose": { "type": "relation", "target": "notes", "onDelete": "setNull", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "body": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true }
            },
            "indexes": [{ "fields": ["note"], "unique": false }, { "fields": ["author"], "unique": false }],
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
            "fields": {
                "project": { "type": "text", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

const NOTES: &str = "notes/notes";

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

/// The fields whose value is a row id or a user id.
const ID_FIELDS: [&str; 9] = ["id", "owner", "user", "author", "note", "parent", "label", "secret_author", "loose"];

/// `ops` with the short name in each id field of an op, of its `row` and of its `set` replaced by its `test_id`.
fn named(ops: Value) -> Value {
    fn ids_of(object: &mut serde_json::Map<String, Value>) {
        for (key, value) in object.iter_mut() {
            if let (true, Some(name)) = (ID_FIELDS.contains(&key.as_str()), value.as_str()) {
                *value = Value::String(test_id(name));
            }
        }
    }
    let mut ops = ops;
    for op in ops.as_array_mut().expect("ops are a list") {
        let op = op.as_object_mut().expect("an op is an object");
        ids_of(op);
        for part in ["row", "set"] {
            if let Some(Value::Object(row)) = op.get_mut(part) {
                ids_of(row);
            }
        }
    }
    ops
}

/// The name that `test_id` made `text` of, or `None` when `text` is not a test id.
fn test_name(text: &str) -> Option<String> {
    let hex = text.strip_prefix('0').filter(|hex| is_ulid(text) && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .filter_map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .take_while(|byte| *byte != 0)
        .collect();
    let name = String::from_utf8(bytes).ok().filter(|name| !name.is_empty())?;
    (test_id(&name) == text).then_some(name)
}

/// `value` with each test id (a ULID that `test_id` makes of a name) replaced by its name.
fn unnamed(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(test_name(&text).unwrap_or(text)),
        Value::Array(items) => Value::Array(items.into_iter().map(unnamed).collect()),
        Value::Object(object) => Value::Object(object.into_iter().map(|(key, value)| (key, unnamed(value))).collect()),
        other => other,
    }
}

/// Writes `ops` as `user`, with the names of their id fields as test ids (`named`).
fn write(server: &TestServer, user: &User, ops: Value) -> Result<u64, ferrobase_data::WriteError> {
    server.write_as(user, named(ops))
}

fn insert(collection: &str, row: Value) -> Value {
    json!({"op": "insert", "collection": format!("notes/{collection}"), "row": row})
}

fn author(id: &str, name: &str, user: &str, private: bool) -> Value {
    insert("authors", json!({"id": id, "name": name, "user": user, "private": private, "secret": format!("s-{id}")}))
}

fn note(id: &str, title: &str, owner: &str, private: bool, author: Option<&str>) -> Value {
    insert("notes", json!({"id": id, "title": title, "owner": owner, "private": private, "author": author, "secret_author": author}))
}

fn comment(id: &str, note: &str, author: Option<&str>, owner: &str, private: bool) -> Value {
    insert("comments", json!({"id": id, "note": note, "author": author, "body": format!("b-{id}"), "owner": owner, "private": private}))
}

/// Authors `alice` (public) and `bob` (public) and `carol` (private, of bob); notes `n1` (alice's, by
/// alice), `n2` (bob's, by bob), `n3` (bob's, private, by carol); comments of `n1`: `c1` (by bob), `c2`
/// (by carol, bob's), `c3` (private, bob's, by bob); `c4` of `n2` (by alice).
fn fill(server: &TestServer) -> u64 {
    write(
        server,
        &alice(),
        json!([
            author("alice", "Alice", "alice", false),
            author("bob", "Bob", "bob", false),
            author("carol", "Carol", "bob", true),
            note("n1", "a", "alice", false, Some("alice")),
            note("n2", "b", "bob", false, Some("bob")),
            note("n3", "c", "bob", true, Some("carol")),
            comment("c1", "n1", Some("bob"), "alice", false),
            comment("c2", "n1", Some("carol"), "bob", false),
            comment("c3", "n1", Some("bob"), "bob", true),
            comment("c4", "n2", Some("alice"), "alice", false),
        ]),
    )
    .unwrap()
}

async fn serve() -> TestServer {
    start(SCHEMA).await
}

/// Sends a `sub` of `collection` with `where: null` and the keys of `extra`, and returns the first frame
/// for this id. The `change` and `commit` frames before it are dropped.
async fn sub_of(client: &mut Client, id: &str, collection: &str, extra: Value) -> Value {
    unnamed(sub_raw(client, id, collection, extra).await)
}

/// As `sub_of`, with the ids of the frame as they came.
async fn sub_raw(client: &mut Client, id: &str, collection: &str, extra: Value) -> Value {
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

async fn sub(client: &mut Client, id: &str, expand: Value) -> Value {
    sub_of(client, id, NOTES, json!({"expand": expand})).await
}

/// The frames up to and with the `commit` frame of `seq`.
async fn frames_until_commit(client: &mut Client, seq: u64) -> Vec<Value> {
    frames_raw(client, seq).await.into_iter().map(unnamed).collect()
}

/// As `frames_until_commit`, with the ids of the frames as they came.
async fn frames_raw(client: &mut Client, seq: u64) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = client.next().await;
        let done = frame["t"] == "commit" && frame["seq"] == seq;
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

fn row_of(value: Value) -> Row {
    serde_json::from_value(value).unwrap()
}

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
}

async fn serve_with(limits: Limits) -> TestServer {
    start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await
}

/// The next frame, with each test id as its name.
async fn next_named(client: &mut Client) -> Value {
    unnamed(client.next().await)
}

/// The row `name` of `collection` as a fresh query gives it to `user`, with each test id as its name.
fn row_as(server: &TestServer, user: &User, collection: &str, name: &str) -> Value {
    let rows = server.rows_of(user, &format!("notes/{collection}"), &json!({"id": {"_eq": test_id(name)}})).unwrap();
    unnamed(rows.into_values().next().unwrap_or_else(|| panic!("{} does not read {collection} {name}", user.id)))
}

fn rows_as(server: &TestServer, user: &User, collection: &str, names: &[&str]) -> Value {
    Value::Array(names.iter().map(|name| row_as(server, user, collection, name)).collect())
}

/// An entry of `expanded` of a forward node.
fn forward(path: &str, collection: &str, rows: Value) -> Value {
    json!({"path": path, "collection": format!("notes/{collection}"), "rows": rows})
}

/// An entry of `expanded` of a back node.
fn back(path: &str, collection: &str, rows: Value, capped: &[&str]) -> Value {
    json!({"path": path, "collection": format!("notes/{collection}"), "rows": rows, "capped": capped})
}

fn commit(seq: u64) -> Value {
    json!({"t": "commit", "seq": seq})
}

fn update(collection: &str, id: &str, set: Value) -> Value {
    json!({"op": "update", "collection": format!("notes/{collection}"), "id": id, "set": set})
}

// ---------------------------------------------------------------------------------------------- the JSON

#[test]
fn the_default_limits_of_the_prefetch_are_those_of_the_spec() {
    let limits = Limits::default();
    assert_eq!(limits.expand, ExpandLimits::default());
    assert_eq!(limits.expand.back_relation_rows, MAX_BACK_RELATION_ROWS);
    // A node has at most `snapshot_rows` rows: 10 000 in production, the test's own limit in a test.
    assert_eq!(limits.expand_limits(), ExpandLimits { node_rows: MAX_SNAPSHOT_ROWS, ..ExpandLimits::default() });
    let small = Limits { snapshot_rows: 7, ..Limits::default() };
    assert_eq!(small.expand_limits(), ExpandLimits { node_rows: 7, ..ExpandLimits::default() });
    assert_eq!((limits.prefetch, limits.prefetch_rows, MAX_PREFETCH_ROWS), (true, 100, 100));
}

#[test]
fn sub_with_expand_parses_from_the_json_of_the_spec() {
    let text = r#"{"t":"sub","id":"s4","collection":"notes/notes","where":{"private":{"_eq":false}},"expand":["author","comments_via_note","comments_via_note.author"]}"#;
    let ClientMessage::Sub { id, expand, .. } = serde_json::from_str(text).unwrap() else { panic!("not a sub") };
    assert_eq!(id, "s4");
    assert_eq!(expand, Some(vec!["author".to_string(), "comments_via_note".to_string(), "comments_via_note.author".to_string()]));
    let plain = serde_json::from_str::<ClientMessage>(r#"{"t":"sub","id":"s","collection":"notes/notes","where":null}"#).unwrap();
    assert!(matches!(plain, ClientMessage::Sub { expand: None, .. }));
    // An empty list parses: the server refuses it with `invalid_expand` (no path).
    let empty =
        serde_json::from_str::<ClientMessage>(r#"{"t":"sub","id":"s","collection":"notes/notes","where":null,"expand":[]}"#).unwrap();
    assert!(matches!(empty, ClientMessage::Sub { expand: Some(paths), .. } if paths.is_empty()));
    // An explicit null is refused (leave the key out), as is a value that is not a list of strings.
    for bad in ["null", r#""author""#, "[1]", "[null]", "{}"] {
        let text = format!(r#"{{"t":"sub","id":"s","collection":"notes/notes","where":null,"expand":{bad}}}"#);
        assert!(serde_json::from_str::<ClientMessage>(&text).is_err(), "{bad}");
    }
}

#[test]
fn snapshot_change_and_delta_with_expanded_serialize_to_the_json_of_the_spec() {
    let node = |path: &str, collection: &str, rows: Vec<Value>, capped: Option<Vec<&str>>| ExpandedNode {
        path: path.into(),
        collection: collection.into(),
        rows: rows.into_iter().map(row_of).collect(),
        capped: capped.map(|ids| ids.into_iter().map(RowId::from).collect()),
    };
    let snapshot = ServerMessage::Snapshot {
        sub: "s4".into(),
        rows: vec![row_of(json!({"id": "n1", "title": "a", "private": false, "owner": "u1", "author": "a1", "_version": 1}))],
        seq: 57,
        until: None,
        expanded: Some(vec![
            node("author", "notes/authors", vec![json!({"id": "a1", "name": "Alice", "user": "u1", "_version": 3})], None),
            node("comments_via_note", "notes/comments", vec![json!({"id": "c1", "note": "n1", "body": "hi", "_version": 1})], Some(vec![])),
        ]),
        ignored: Vec::new(),
    };
    // The spec's example, with the keys of each row in the order that the server sends them (by name).
    assert_eq!(
        serde_json::to_string(&snapshot).unwrap(),
        concat!(
            r#"{"t":"snapshot","sub":"s4","rows":[{"_version":1,"author":"a1","id":"n1","owner":"u1","private":false,"title":"a"}],"seq":57,"#,
            r#""expanded":[{"path":"author","collection":"notes/authors","rows":[{"_version":3,"id":"a1","name":"Alice","user":"u1"}]},"#,
            r#"{"path":"comments_via_note","collection":"notes/comments","rows":[{"_version":1,"body":"hi","id":"c1","note":"n1"}],"capped":[]}]}"#
        )
    );
    let plain = ServerMessage::Snapshot { sub: "s1".into(), rows: Vec::new(), seq: 3, until: None, expanded: None, ignored: Vec::new() };
    assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"t":"snapshot","sub":"s1","rows":[],"seq":3}"#);

    let insert = ServerMessage::Change {
        sub: "s4".into(),
        seq: 58,
        event: Event::Insert,
        row: Some(row_of(json!({"id": "n2", "title": "b", "private": false, "owner": "u2", "author": "a2", "_version": 1}))),
        id: None,
        expanded: Some(vec![
            node("author", "notes/authors", vec![json!({"id": "a2", "name": "Bob", "user": "u2", "_version": 1})], None),
            node("comments_via_note", "notes/comments", vec![], Some(vec![])),
        ]),
    };
    assert_eq!(
        serde_json::to_string(&insert).unwrap(),
        concat!(
            r#"{"t":"change","sub":"s4","seq":58,"event":"insert","row":{"_version":1,"author":"a2","id":"n2","owner":"u2","private":false,"title":"b"},"#,
            r#""expanded":[{"path":"author","collection":"notes/authors","rows":[{"_version":1,"id":"a2","name":"Bob","user":"u2"}]},"#,
            r#"{"path":"comments_via_note","collection":"notes/comments","rows":[],"capped":[]}]}"#
        )
    );
    let own = ServerMessage::Change { sub: "s1".into(), seq: 3, event: Event::Delete, row: None, id: Some("n1".into()), expanded: None };
    assert_eq!(serde_json::to_string(&own).unwrap(), r#"{"t":"change","sub":"s1","seq":3,"event":"delete","id":"n1"}"#);
    let delta = ServerMessage::Delta {
        sub: "s4".into(),
        since: 56,
        seq: 57,
        rows: Vec::new(),
        deletes: vec!["n9".into()],
        expanded: Some(vec![node("author", "notes/authors", vec![], None)]),
    };
    assert_eq!(
        serde_json::to_string(&delta).unwrap(),
        r#"{"t":"delta","sub":"s4","since":56,"seq":57,"rows":[],"deletes":["n9"],"expanded":[{"path":"author","collection":"notes/authors","rows":[]}]}"#
    );
    let plain = ServerMessage::Delta { sub: "s1".into(), since: 2, seq: 3, rows: Vec::new(), deletes: Vec::new(), expanded: None };
    assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"t":"delta","sub":"s1","since":2,"seq":3,"rows":[],"deletes":[]}"#);
}

/// Package `notes` of the example of spec section 8: `notes.author` to `authors`, `comments.note` to `notes`
/// (indexed). Every user reads every author and comment, and the notes that are not private and the own ones.
const EXAMPLE: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "authors": {
            "fields": { "name": { "type": "text", "required": false }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "private": { "type": "bool", "required": true },
                "owner": { "type": "text", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false },
                "body": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The example of spec section 8, from the `sub` to the last `commit`, frame by frame: the ids are test ids of
/// the example's names, and the sequence numbers start at the `ready` of the connection (57 in the spec).
#[tokio::test]
async fn the_example_of_spec_section_8_goes_over_the_wire_as_written() {
    let server = start(EXAMPLE).await;
    let update =
        |collection: &str, id: &str, set: Value| json!({"op": "update", "collection": format!("notes/{collection}"), "id": id, "set": set});
    write(
        &server,
        &alice(),
        json!([
            insert("authors", json!({"id": "a1", "name": "A", "user": "u1"})),
            insert("authors", json!({"id": "a2", "name": "Bob", "user": "u2"})),
            insert("notes", json!({"id": "n1", "title": "a", "private": false, "owner": "u1", "author": "a1"})),
            insert("comments", json!({"id": "c1", "note": "n1", "body": "hi"})),
        ]),
    )
    .unwrap();
    write(&server, &alice(), json!([update("authors", "a1", json!({"name": "Al"}))])).unwrap();
    let s = write(&server, &alice(), json!([update("authors", "a1", json!({"name": "Alice"}))])).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client
        .send(json!({"t":"sub","id":"s4","collection":"notes/notes","where":{"private":{"_eq":false}},"expand":["author","comments_via_note"]}))
        .await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t":"snapshot","sub":"s4","seq":s,"rows":[{"id":"n1","title":"a","private":false,"owner":"u1","author":"a1","_version":1}],"expanded":[{"path":"author","collection":"notes/authors","rows":[{"id":"a1","name":"Alice","user":"u1","_version":3}]},{"path":"comments_via_note","collection":"notes/comments","rows":[{"id":"c1","note":"n1","body":"hi","_version":1}],"capped":[]}]})
    );
    client.send(json!({"t":"sub","id":"k1","collection":"notes/authors","keys":{"field":"id","values":[test_id("a1")]},"since":s})).await;
    assert_eq!(next_named(&mut client).await, json!({"t":"delta","sub":"k1","since":s,"seq":s,"rows":[],"deletes":[]}));
    client
        .send(json!({"t":"sub","id":"k2","collection":"notes/comments","keys":{"field":"note","values":[test_id("n1")]},"since":s}))
        .await;
    assert_eq!(next_named(&mut client).await, json!({"t":"delta","sub":"k2","since":s,"seq":s,"rows":[],"deletes":[]}));
    let next = write(
        &server,
        &alice(),
        json!([insert("notes", json!({"id": "n2", "title": "b", "private": false, "owner": "u2", "author": "a2"}))]),
    )
    .unwrap();
    assert_eq!(
        frames_until_commit(&mut client, next).await,
        [
            json!({"t":"change","sub":"s4","seq":next,"event":"insert","row":{"id":"n2","title":"b","private":false,"owner":"u2","author":"a2","_version":1},"expanded":[{"path":"author","collection":"notes/authors","rows":[{"id":"a2","name":"Bob","user":"u2","_version":1}]},{"path":"comments_via_note","collection":"notes/comments","rows":[],"capped":[]}]}),
            json!({"t":"commit","seq":next}),
        ]
    );
    client.send(json!({"t":"keys","sub":"k1","n":1,"add":[test_id("a2")],"since":next})).await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t":"keyed","sub":"k1","n":1,"seq":next,"values":["a2"],"rows":[],"deletes":[],"full":false})
    );
    let last = write(&server, &alice(), json!([update("authors", "a2", json!({"name": "Bob B."}))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, last).await,
        [
            json!({"t":"change","sub":"k1","seq":last,"event":"update","row":{"id":"a2","name":"Bob B.","user":"u2","_version":2}}),
            json!({"t":"commit","seq":last}),
        ]
    );
}

#[tokio::test]
async fn an_explicit_null_expand_is_invalid_message_with_the_id() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let answer = sub(&mut client, "s1", Value::Null).await;
    assert_eq!(
        (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
        (Some("error"), Some("invalid_message"), Some("s1"))
    );
}

// ---------------------------------------------------------------------------------------------- refusals

#[tokio::test]
async fn each_refused_path_is_invalid_expand_with_the_id_and_keeps_nothing() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let seventeen: Vec<&str> = std::iter::repeat_n("author", 17).collect();
    let long = "x".repeat(MAX_EXPAND_PATH_BYTES + 1);
    let cases = [
        (json!([]), "expand needs at least one path".to_string()),
        (json!(seventeen), "expand has more than 16 paths".to_string()),
        (json!([""]), "the path \"\" has an empty segment".to_string()),
        (json!(["author..name"]), "the path \"author..name\" has an empty segment".to_string()),
        (json!(["author.author.author.author"]), "the path \"author.author.author.author\" has more than 3 segments".to_string()),
        (
            json!(["nope"]),
            "the segment \"nope\" of the path \"nope\" names no relation (a back-relation is \"<collection>_via_<field>\", split at the last \"_via_\")"
                .to_string(),
        ),
        (json!(["title"]), "the segment \"title\" of the path \"title\" is not a relation field".to_string()),
        (json!(["secret_author"]), "the path \"secret_author\" goes through the field \"secret_author\", which has a read rule".to_string()),
        (
            json!(["comments_via_loose"]),
            "the path \"comments_via_loose\" reads \"notes/comments\" by the field \"loose\", which has no index: declare an index on the field"
                .to_string(),
        ),
        (json!(["author", long]), "a path of expand has more than 256 bytes".to_string()),
    ];
    for (index, (expand, reason)) in cases.into_iter().enumerate() {
        let id = format!("x{index}");
        let answer = sub(&mut client, &id, expand.clone()).await;
        assert_eq!(
            answer,
            json!({"t": "error", "code": "invalid_expand", "message": format!("invalid expand: {reason}"), "id": id}),
            "{expand}"
        );
    }
    // Nothing was kept: each id is free again.
    let snapshot = sub(&mut client, "x0", json!(["author"])).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
}

#[tokio::test]
async fn the_collection_and_the_filter_are_checked_before_the_paths() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let unknown = sub_of(&mut client, "u", "notes/ghosts", json!({"expand": ["nope"]})).await;
    assert_eq!(unknown["code"], "unknown_collection", "{unknown}");
    let filter = sub_of(&mut client, "f", NOTES, json!({"where": {"bogus": 1}, "expand": ["nope"]})).await;
    assert_eq!((filter["code"].clone(), filter["id"].clone()), (json!("invalid_expression"), json!("f")), "{filter}");
    let order = sub_of(&mut client, "o", NOTES, json!({"expand": ["nope"], "limit": 2})).await;
    assert_eq!(order["code"], "invalid_order", "{order}");
}

// ---------------------------------------------------------------------------------------------- the snapshot

#[tokio::test]
async fn a_sub_without_expand_gets_a_snapshot_with_no_expanded_key() {
    let server = serve().await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub_of(&mut client, "s", NOTES, json!({})).await;
    let mut keys: Vec<&str> = snapshot.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["rows", "seq", "sub", "t"], "{snapshot}");
    assert_eq!(snapshot["seq"], seq);
}

#[tokio::test]
async fn the_snapshot_of_three_paths_has_the_nodes_in_breadth_first_order_under_the_rules_of_each_collection() {
    let server = serve().await;
    let seq = fill(&server);
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let snapshot = sub(&mut bob, "s4", json!(["comments_via_note.author", "author"])).await;
    // bob reads every note (n3 is his own). He reads `secret_author` of his own notes only, and `secret` of
    // the authors whose `user` he is (bob, carol). Every comment of n1 is his to read, c3 as its owner.
    let expected = json!({
        "t": "snapshot",
        "sub": "s4",
        "seq": seq,
        "rows": [
            {"id": "n1", "title": "a", "owner": "alice", "private": false, "author": "alice", "_version": 1},
            {"id": "n2", "title": "b", "owner": "bob", "private": false, "author": "bob", "secret_author": "bob", "_version": 1},
            {"id": "n3", "title": "c", "owner": "bob", "private": true, "author": "carol", "secret_author": "carol", "_version": 1}
        ],
        "expanded": [
            {"path": "comments_via_note", "collection": "notes/comments", "capped": [], "rows": [
                {"id": "c1", "note": "n1", "loose": null, "author": "bob", "body": "b-c1", "owner": "alice", "private": false, "_version": 1},
                {"id": "c2", "note": "n1", "loose": null, "author": "carol", "body": "b-c2", "owner": "bob", "private": false, "_version": 1},
                {"id": "c3", "note": "n1", "loose": null, "author": "bob", "body": "b-c3", "owner": "bob", "private": true, "_version": 1},
                {"id": "c4", "note": "n2", "loose": null, "author": "alice", "body": "b-c4", "owner": "alice", "private": false, "_version": 1}
            ]},
            {"path": "author", "collection": "notes/authors", "rows": [
                {"id": "alice", "name": "Alice", "user": "alice", "private": false, "_version": 1},
                {"id": "bob", "name": "Bob", "user": "bob", "private": false, "secret": "s-bob", "_version": 1},
                {"id": "carol", "name": "Carol", "user": "bob", "private": true, "secret": "s-carol", "_version": 1}
            ]},
            {"path": "comments_via_note.author", "collection": "notes/authors", "rows": [
                {"id": "alice", "name": "Alice", "user": "alice", "private": false, "_version": 1},
                {"id": "bob", "name": "Bob", "user": "bob", "private": false, "secret": "s-bob", "_version": 1},
                {"id": "carol", "name": "Carol", "user": "bob", "private": true, "secret": "s-carol", "_version": 1}
            ]}
        ]
    });
    assert_eq!(snapshot, expected);

    // alice does not read n3, c3 or carol: no node has them, and no row of hers carries a hidden key. A row
    // that two nodes hold (the author alice, here and below) is in each of them.
    let mut alice_client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut alice_client, "s4", json!(["comments_via_note.author", "author"])).await;
    let ids = |node: &Value| -> Vec<String> {
        node["rows"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(ids(&snapshot), ["n1", "n2"]);
    let nodes = snapshot["expanded"].as_array().unwrap();
    let paths: Vec<&str> = nodes.iter().map(|node| node["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["comments_via_note", "author", "comments_via_note.author"]);
    assert_eq!(ids(&nodes[0]), ["c1", "c2", "c4"]);
    assert_eq!(ids(&nodes[1]), ["alice", "bob"]);
    // c2's author is carol, whom alice does not read: the node leaves her out and says nothing of her.
    assert_eq!(ids(&nodes[2]), ["alice", "bob"]);
    assert_eq!(nodes[1]["rows"][0]["secret"], "s-alice");
    assert!(nodes[1]["rows"][1].get("secret").is_none(), "{snapshot}");
    assert!(nodes[1].get("capped").is_none() && nodes[2].get("capped").is_none(), "a forward node has no capped list");
    for row in nodes.iter().flat_map(|node| node["rows"].as_array().unwrap()).chain(snapshot["rows"].as_array().unwrap()) {
        assert_eq!(row["_version"], 1, "{row}");
        assert!(row.get("_seq").is_none(), "{row}");
    }
    let text = snapshot.to_string();
    // c2 names carol as its author (a link value of a row that alice reads); carol's own row is not sent.
    assert!(!text.contains("Carol") && !text.contains("s-carol") && !text.contains("b-c3") && !text.contains("s-bob"), "{text}");
}

#[tokio::test]
async fn a_back_node_keeps_the_first_children_by_id_up_to_the_cap_and_names_the_capped_parents() {
    let server = start_with_back_relation_rows(SCHEMA, 2).await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    // n1 has c1, c2 and c3 for bob: the first 2 by id, and n1 is capped. n2 has c4 only.
    assert_eq!(
        sub(&mut client, "s", json!(["comments_via_note"])).await,
        json!({"t": "snapshot", "sub": "s", "seq": seq, "rows": rows_as(&server, &bob(), "notes", &["n1", "n2", "n3"]), "expanded": [
            back("comments_via_note", "comments", rows_as(&server, &bob(), "comments", &["c1", "c2", "c4"]), &["n1"])
        ]})
    );
    // For alice, c3 is hidden and does not count toward the cap: n1 has exactly 2 children, and is complete.
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(
        sub(&mut client, "s", json!(["comments_via_note"])).await,
        json!({"t": "snapshot", "sub": "s", "seq": seq, "rows": rows_as(&server, &alice(), "notes", &["n1", "n2"]), "expanded": [
            back("comments_via_note", "comments", rows_as(&server, &alice(), "comments", &["c1", "c2", "c4"]), &[])
        ]})
    );
}

#[tokio::test]
async fn a_window_sub_with_expand_expands_the_rows_of_its_window() {
    let server = serve().await;
    fill(&server);
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let order = json!([{"field": "title", "direction": "desc", "nulls": "last"}]);
    let snapshot = sub_of(&mut bob, "w", NOTES, json!({"orderBy": order, "limit": 2, "expand": ["author", "comments_via_note"]})).await;
    let ids =
        |rows: &Value| -> Vec<String> { rows.as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap().to_string()).collect() };
    // The window is n3 ("c") and n2 ("b"), and ends at "b".
    assert_eq!(ids(&snapshot["rows"]), ["n3", "n2"]);
    assert_eq!(snapshot["until"], json!({"value": "b"}));
    assert_eq!(ids(&snapshot["expanded"][0]["rows"]), ["bob", "carol"]);
    assert_eq!(ids(&snapshot["expanded"][1]["rows"]), ["c4"]);
}

#[tokio::test]
async fn a_dependent_root_expands_the_rows_that_its_rule_lets_the_user_read() {
    let server = serve().await;
    fill(&server);
    write(
        &server,
        &alice(),
        json!([
            insert("members", json!({"id": "m1", "project": "p1", "user": "alice"})),
            insert("tasks", json!({"id": "t1", "project": "p1", "author": "bob"})),
            insert("tasks", json!({"id": "t2", "project": "p2", "author": "alice"})),
        ]),
    )
    .unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub_of(&mut client, "t", "notes/tasks", json!({"expand": ["author"]})).await;
    assert_eq!(snapshot["rows"], json!([{"id": "t1", "project": "p1", "author": "bob", "_version": 1}]));
    assert_eq!(
        snapshot["expanded"],
        json!([{"path": "author", "collection": "notes/authors", "rows": [
            {"id": "bob", "name": "Bob", "user": "bob", "private": false, "_version": 1}
        ]}])
    );
}

/// The left-out rule (spec section 10.4): a node of a dependent collection (`tasks`) has no entry, and neither
/// has a node under it; its sibling has its entry.
#[tokio::test]
async fn a_node_of_a_dependent_collection_is_left_out_with_the_nodes_under_it() {
    let server = serve().await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let paths = json!(["tasks_via_author", "comments_via_author", "tasks_via_author.author"]);
    assert_eq!(
        sub_of(&mut client, "s", "notes/authors", json!({"expand": paths})).await,
        json!({"t": "snapshot", "sub": "s", "seq": seq, "rows": rows_as(&server, &alice(), "authors", &["alice", "bob"]), "expanded": [
            back("comments_via_author", "comments", rows_as(&server, &alice(), "comments", &["c1", "c4"]), &[])
        ]})
    );
}

/// The left-out rule with the bounds of the limits: a node above `snapshot_rows` rows has no entry, nor has a
/// node under it; a node that would pass `expand.bytes` has none either.
#[tokio::test]
async fn a_node_above_the_bounds_of_the_limits_is_left_out_with_the_nodes_under_it() {
    let limits = Limits { snapshot_rows: 3, ..Limits::default() };
    let server = serve_with(limits).await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    // bob reads 3 authors and 4 comments of the notes.
    let paths = json!(["author", "comments_via_note", "comments_via_note.author"]);
    assert_eq!(
        sub(&mut client, "s", paths.clone()).await,
        json!({"t": "snapshot", "sub": "s", "seq": seq, "rows": rows_as(&server, &bob(), "notes", &["n1", "n2", "n3"]), "expanded": [
            forward("author", "authors", rows_as(&server, &bob(), "authors", &["alice", "bob", "carol"]))
        ]})
    );
    let limits = Limits { expand: ExpandLimits { bytes: 10, ..ExpandLimits::default() }, ..Limits::default() };
    let server = serve_with(limits).await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(
        sub(&mut client, "s", paths).await,
        json!({"t": "snapshot", "sub": "s", "seq": seq, "rows": rows_as(&server, &bob(), "notes", &["n1", "n2", "n3"]), "expanded": []})
    );
}

// ---------------------------------------------------------------------------------------------- delta and keyed

/// A `sub` with `expand` and `since` gets a delta when the conditions of spec section 12 hold, with the
/// `expanded` of the delta's rows (spec section 12, change 2).
#[tokio::test]
async fn a_sub_with_expand_and_since_on_a_resumed_connection_gets_a_delta_with_the_expanded_of_its_rows() {
    let server = serve().await;
    fill(&server);
    let (first, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    drop(first);
    let session = ready["session"].as_str().unwrap().to_string();
    let since = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    let delta = sub_of(&mut client, "plain", NOTES, json!({"since": since - 1})).await;
    assert_eq!(
        delta,
        json!({"t": "delta", "sub": "plain", "since": since - 1, "seq": since, "rows": rows_as(&server, &alice(), "notes", &["n4"]), "deletes": []})
    );
    assert_eq!(
        sub_of(&mut client, "s", NOTES, json!({"since": since - 1, "expand": ["author", "comments_via_note"]})).await,
        json!({"t": "delta", "sub": "s", "since": since - 1, "seq": since, "rows": rows_as(&server, &alice(), "notes", &["n4"]), "deletes": [], "expanded": [
            forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"])),
            back("comments_via_note", "comments", json!([]), &[])
        ]})
    );
}

/// A key subscription can have `expand`: its plan is that of its collection. Its `snapshot`, its `delta` and
/// each `keyed`, full or a delta, carry the `expanded` of their rows.
#[tokio::test]
async fn a_key_subscription_with_expand_has_expanded_on_its_snapshot_its_delta_and_each_keyed() {
    let server = serve().await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let author_of = |names: &[&str]| json!([forward("author", "authors", rows_as(&server, &alice(), "authors", names))]);
    client
        .send(json!({"t": "sub", "id": "k", "collection": NOTES, "keys": {"field": "id", "values": [test_id("n1")]}, "expand": ["author"]}))
        .await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "snapshot", "sub": "k", "seq": seq, "rows": rows_as(&server, &alice(), "notes", &["n1"]), "expanded": author_of(&["alice"])})
    );
    let next = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    assert_eq!(next_named(&mut client).await, commit(next));
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": [test_id("n4")], "since": seq})).await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "keyed", "sub": "k", "n": 1, "seq": next, "values": ["n4"], "rows": rows_as(&server, &alice(), "notes", &["n4"]), "deletes": [], "full": false, "expanded": author_of(&["bob"])})
    );
    client.send(json!({"t": "keys", "sub": "k", "n": 2, "add": [test_id("n2")]})).await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "keyed", "sub": "k", "n": 2, "seq": next, "values": ["n2"], "rows": rows_as(&server, &alice(), "notes", &["n2"]), "full": true, "expanded": author_of(&["bob"])})
    );
    client
        .send(json!({"t": "sub", "id": "d", "collection": NOTES, "keys": {"field": "id", "values": [test_id("n4")]}, "since": seq, "expand": ["author"]}))
        .await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "delta", "sub": "d", "since": seq, "seq": next, "rows": rows_as(&server, &alice(), "notes", &["n4"]), "deletes": [], "expanded": author_of(&["bob"])})
    );
}

// ---------------------------------------------------------------------------------------------- the change frames

/// A `change` with `insert` carries the `expanded` of its row: every node of the plan.
#[tokio::test]
async fn a_change_insert_has_the_expanded_of_its_row() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author", "comments_via_note"])).await["t"], "snapshot");
    let seq = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4"), "expanded": [
                forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"])),
                back("comments_via_note", "comments", json!([]), &[])
            ]}),
            commit(seq),
        ]
    );
}

/// A `change` with `update` carries `expanded` only when a forward link field of a path changed its value,
/// and then only the nodes under that field. A `delete` never carries it.
#[tokio::test]
async fn an_update_of_a_link_field_has_the_nodes_under_it_and_another_update_or_a_delete_has_none() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author", "comments_via_note", "comments_via_note.author"])).await["t"], "snapshot");
    let seq = write(&server, &alice(), json!([update("notes", "n1", json!({"author": "bob"}))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "event": "update", "row": row_as(&server, &alice(), "notes", "n1"), "expanded": [
                forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"]))
            ]}),
            commit(seq),
        ]
    );
    let seq = write(&server, &alice(), json!([update("notes", "n1", json!({"title": "a2"}))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [json!({"t": "change", "sub": "s", "seq": seq, "event": "update", "row": row_as(&server, &alice(), "notes", "n1")}), commit(seq)]
    );
    let seq = write(&server, &alice(), json!([{"op": "delete", "collection": "notes/notes", "id": "n2"}])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [json!({"t": "change", "sub": "s", "seq": seq, "event": "delete", "id": "n2"}), commit(seq)]
    );
}

/// A row that enters the subscription by an update gets an `insert`, with the `expanded` of an insert.
#[tokio::test]
async fn a_row_that_enters_by_an_update_gets_an_insert_with_expanded() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let extra = json!({"where": {"title": {"_eq": "z"}}, "expand": ["author", "comments_via_note"]});
    assert_eq!(sub_of(&mut client, "s", NOTES, extra).await["rows"], json!([]));
    let seq = write(&server, &alice(), json!([update("notes", "n2", json!({"title": "z"}))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n2"), "expanded": [
                forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"])),
                back("comments_via_note", "comments", rows_as(&server, &alice(), "comments", &["c4"]), &[])
            ]}),
            commit(seq),
        ]
    );
}

/// A subscription of a dependent collection (its changes come from a query) gets the prefetch too: an insert,
/// and an update of a link field.
#[tokio::test]
async fn a_change_of_a_dependent_root_has_expanded_too() {
    let server = serve().await;
    fill(&server);
    write(&server, &alice(), json!([insert("members", json!({"id": "m1", "project": "p1", "user": "alice"}))])).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub_of(&mut client, "t", "notes/tasks", json!({"expand": ["author"]})).await["t"], "snapshot");
    let seq = write(&server, &alice(), json!([insert("tasks", json!({"id": "t1", "project": "p1", "author": "alice"}))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "t", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "tasks", "t1"), "expanded": [
                forward("author", "authors", rows_as(&server, &alice(), "authors", &["alice"]))
            ]}),
            commit(seq),
        ]
    );
    let seq = write(&server, &alice(), json!([update("tasks", "t1", json!({"author": "bob"}))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "t", "seq": seq, "event": "update", "row": row_as(&server, &alice(), "tasks", "t1"), "expanded": [
                forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"]))
            ]}),
            commit(seq),
        ]
    );
}

/// A commit whose feed query takes the one permit of the change feed gives that permit to its prefetch: with
/// `feed_queries` 1, the insert of a dependent root still gets its `expanded`. A commit takes one permit, not two.
#[tokio::test]
async fn a_commit_with_a_feed_query_gives_its_permit_to_the_prefetch() {
    let server = serve_with(Limits { feed_queries: 1, ..Limits::default() }).await;
    fill(&server);
    write(&server, &alice(), json!([insert("members", json!({"id": "m1", "project": "p1", "user": "alice"}))])).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub_of(&mut client, "t", "notes/tasks", json!({"expand": ["author"]})).await["t"], "snapshot");
    let seq = write(&server, &alice(), json!([insert("tasks", json!({"id": "t1", "project": "p1", "author": "alice"}))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "t", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "tasks", "t1"), "expanded": [
                forward("author", "authors", rows_as(&server, &alice(), "authors", &["alice"]))
            ]}),
            commit(seq),
        ]
    );
}

/// At most `Limits::prefetch_rows` rows of one subscription get an `expanded` in one commit; the others go
/// out without, in their order. Each subscription has its own count.
#[tokio::test]
async fn at_most_prefetch_rows_changes_of_one_subscription_get_expanded_in_one_commit() {
    let server = serve_with(Limits { prefetch_rows: 2, ..Limits::default() }).await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "a", json!(["author"])).await["t"], "snapshot");
    assert_eq!(sub(&mut client, "b", json!(["author"])).await["t"], "snapshot");
    let seq = write(
        &server,
        &alice(),
        json!([
            note("n4", "d", "alice", false, Some("bob")),
            note("n5", "e", "alice", false, Some("alice")),
            note("n6", "f", "alice", false, Some("bob"))
        ]),
    )
    .unwrap();
    let author_of = |name: &str| json!([forward("author", "authors", rows_as(&server, &alice(), "authors", &[name]))]);
    let insert = |sub: &str, name: &str, author: Option<&str>| {
        let mut frame = json!({"t": "change", "sub": sub, "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", name)});
        if let Some(author) = author {
            frame["expanded"] = author_of(author);
        }
        frame
    };
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            insert("a", "n4", Some("bob")),
            insert("a", "n5", Some("alice")),
            insert("a", "n6", None),
            insert("b", "n4", Some("bob")),
            insert("b", "n5", Some("alice")),
            insert("b", "n6", None),
            commit(seq),
        ]
    );
}

// ---------------------------------------------------------------------------------------------- the switches

/// With `Limits::prefetch` false no frame has `expanded`: not a `snapshot`, a `delta`, a `keyed` or a `change`.
#[tokio::test]
async fn with_prefetch_off_no_frame_has_expanded() {
    let server = serve_with(Limits { prefetch: false, ..Limits::default() }).await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(
        sub(&mut client, "s", json!(["author", "comments_via_note"])).await,
        json!({"t": "snapshot", "sub": "s", "seq": seq, "rows": rows_as(&server, &alice(), "notes", &["n1", "n2"])})
    );
    let next = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, next).await,
        [json!({"t": "change", "sub": "s", "seq": next, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4")}), commit(next)]
    );
    client
        .send(json!({"t": "sub", "id": "k", "collection": NOTES, "keys": {"field": "id", "values": [test_id("n4")]}, "since": seq, "expand": ["author"]}))
        .await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "delta", "sub": "k", "since": seq, "seq": next, "rows": rows_as(&server, &alice(), "notes", &["n4"]), "deletes": []})
    );
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": [test_id("n1")]})).await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "keyed", "sub": "k", "n": 1, "seq": next, "values": ["n1"], "rows": rows_as(&server, &alice(), "notes", &["n1"]), "full": true})
    );
}

/// With no free permit of the change feed, the `change` frames of a commit go out with no `expanded`, at once:
/// the prefetch never waits. The answers (`snapshot`, `delta`, `keyed`) take the permits of `sub` and keep
/// their `expanded`.
#[tokio::test]
async fn with_no_free_feed_permit_a_change_has_no_expanded_and_the_answers_keep_theirs() {
    let server = serve().await;
    let seq = fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let _permits = server.hub.hold_feed_permits().await;
    let author_of = |names: &[&str]| json!([forward("author", "authors", rows_as(&server, &alice(), "authors", names))]);
    assert_eq!(
        sub(&mut client, "s", json!(["author"])).await,
        json!({"t": "snapshot", "sub": "s", "seq": seq, "rows": rows_as(&server, &alice(), "notes", &["n1", "n2"]), "expanded": author_of(&["alice", "bob"])})
    );
    let next = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, next).await,
        [json!({"t": "change", "sub": "s", "seq": next, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4")}), commit(next)]
    );
    client
        .send(json!({"t": "sub", "id": "k", "collection": NOTES, "keys": {"field": "id", "values": [test_id("n4")]}, "since": seq, "expand": ["author"]}))
        .await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "delta", "sub": "k", "since": seq, "seq": next, "rows": rows_as(&server, &alice(), "notes", &["n4"]), "deletes": [], "expanded": author_of(&["bob"])})
    );
    client.send(json!({"t": "keys", "sub": "k", "n": 1, "add": [test_id("n1")]})).await;
    assert_eq!(
        next_named(&mut client).await,
        json!({"t": "keyed", "sub": "k", "n": 1, "seq": next, "values": ["n1"], "rows": rows_as(&server, &alice(), "notes", &["n1"]), "full": true, "expanded": author_of(&["alice"])})
    );
}

/// The hold of the feed permits takes every permit, also those that a feed query holds when the hold
/// starts: it waits for that query to end. Then no permit is free while the hold lasts, and a `change`
/// goes out with no `expanded`. The first hold stands for the feed queries that run when the second hold
/// starts (those of a connection that was just cut, for example).
#[tokio::test]
async fn the_hold_of_the_feed_permits_also_takes_the_permits_that_a_running_feed_query_gives_back() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author"])).await["t"], "snapshot");
    let running = server.hub.hold_feed_permits().await;
    let mut hold = Box::pin(server.hub.hold_feed_permits());
    // One poll puts the hold in the queue of the semaphore before the running query gives its permits back.
    let early = hold.as_mut().now_or_never();
    drop(running);
    let _held = match early {
        Some(held) => held,
        None => hold.await,
    };
    let next = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, next).await,
        [json!({"t": "change", "sub": "s", "seq": next, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4")}), commit(next)]
    );
}

/// The prefetch of a commit is one `Database::expand_rows` call for each subscription (all its inserts
/// together); a `delete`, and an `update` that changes no link field, make none.
#[tokio::test]
async fn a_delete_and_an_update_with_no_link_change_make_no_expand_rows_call() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author", "comments_via_note"])).await["t"], "snapshot");
    let queries = || server.hub.feed_counts().prefetch_queries;
    let before = queries();
    let seq =
        write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob")), note("n5", "e", "alice", false, None)])).unwrap();
    frames_until_commit(&mut client, seq).await;
    assert_eq!(queries(), before + 1, "two inserts, one call");
    let seq = write(&server, &alice(), json!([{"op": "delete", "collection": "notes/notes", "id": "n5"}])).unwrap();
    frames_until_commit(&mut client, seq).await;
    let seq = write(&server, &alice(), json!([update("notes", "n4", json!({"title": "d2"}))])).unwrap();
    frames_until_commit(&mut client, seq).await;
    assert_eq!(queries(), before + 1, "a delete and an update with no link change");
    let seq = write(&server, &alice(), json!([update("notes", "n4", json!({"author": "alice"}))])).unwrap();
    frames_until_commit(&mut client, seq).await;
    assert_eq!(queries(), before + 2, "an update of a link field");
}

/// A back node of an inserted row has `capped` for a parent with more children than the cap: here the note
/// and three comments of it come in one commit, with a cap of 1.
#[tokio::test]
async fn a_change_insert_has_a_back_node_with_its_capped_parent() {
    let limits = Limits { expand: ExpandLimits { back_relation_rows: 1, ..ExpandLimits::default() }, ..Limits::default() };
    let server = serve_with(limits).await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["comments_via_note"])).await["t"], "snapshot");
    let seq = write(
        &server,
        &alice(),
        json!([
            note("n4", "d", "alice", false, None),
            comment("c5", "n4", None, "alice", false),
            comment("c6", "n4", None, "alice", false),
            comment("c7", "n4", None, "alice", false)
        ]),
    )
    .unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4"), "expanded": [
                back("comments_via_note", "comments", rows_as(&server, &alice(), "comments", &["c5"]), &["n4"])
            ]}),
            commit(seq),
        ]
    );
}

/// Two rows of one commit that link to the same row: the `expanded` of each frame has that row.
#[tokio::test]
async fn two_inserts_with_one_forward_target_each_carry_it() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author"])).await["t"], "snapshot");
    let seq = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob")), note("n5", "e", "alice", false, Some("bob"))]))
        .unwrap();
    let bob_node = json!([forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"]))]);
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4"), "expanded": bob_node}),
            json!({"t": "change", "sub": "s", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n5"), "expanded": bob_node}),
            commit(seq),
        ]
    );
}

/// The `expanded` of all `change` frames of one commit on one connection share ONE byte budget, the byte
/// bound of `Limits::expand`, counted on each frame's `expanded` as the socket carries it. The frames take it
/// in order; the first whose `expanded` does not fit, and every later frame of the commit (of every
/// subscription of the connection), go out with no `expanded`. Here three notes link to one author with a
/// nested node under it: one read, but each frame would carry all of it.
#[tokio::test]
async fn the_change_frames_of_one_commit_share_one_byte_budget_on_a_connection() {
    let paths = json!(["author", "author.comments_via_author"]);
    let inserts = json!([
        note("n4", "d", "alice", false, Some("bob")),
        note("n5", "e", "alice", false, Some("bob")),
        note("n6", "f", "alice", false, Some("bob"))
    ]);
    // The bytes of the `expanded` of one of these frames, with the default bound.
    let probe = serve().await;
    fill(&probe);
    let mut client = Client::connect(probe.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", paths.clone()).await["t"], "snapshot");
    let seq = write(&probe, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    let one = serde_json::to_string(&frames_raw(&mut client, seq).await[0]["expanded"]).unwrap().len();
    // Room for one frame's `expanded`, not for two; the read of the related rows fits.
    let limits = Limits { expand: ExpandLimits { bytes: one + one / 2, ..ExpandLimits::default() }, ..Limits::default() };
    let server = serve_with(limits).await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "a", paths.clone()).await["t"], "snapshot");
    assert_eq!(sub(&mut client, "b", paths).await["t"], "snapshot");
    let seq = write(&server, &alice(), inserts).unwrap();
    let insert = |sub: &str, name: &str| json!({"t": "change", "sub": sub, "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", name)});
    let mut first = insert("a", "n4");
    first["expanded"] = json!([
        forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"])),
        back("author.comments_via_author", "comments", rows_as(&server, &alice(), "comments", &["c1"]), &[])
    ]);
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [first, insert("a", "n5"), insert("a", "n6"), insert("b", "n4"), insert("b", "n5"), insert("b", "n6"), commit(seq)]
    );
    // The next commit has its own budget.
    let seq = write(&server, &alice(), json!([note("n7", "g", "alice", false, Some("bob"))])).unwrap();
    let frames = frames_until_commit(&mut client, seq).await;
    assert_eq!((frames[0]["expanded"].is_array(), frames[1].get("expanded")), (true, None), "{frames:?}");
}

/// The READS of the prefetch of one commit on one connection take the same byte budget too, in frame order:
/// each read may use what the reads before it left, and once nothing is left the later reads do not run. Here
/// three subscriptions each need the author of one new note; the budget holds two reads (and one frame's
/// `expanded`), so the third read never runs.
#[tokio::test]
async fn the_reads_of_one_commit_share_the_byte_budget_and_stop_when_it_is_spent() {
    let probe = serve().await;
    fill(&probe);
    let bob_row = probe.rows_of(&alice(), "notes/authors", &json!({"id": {"_eq": test_id("bob")}})).unwrap().into_values().next().unwrap();
    // The bytes of one read: the rows of its one node as JSON.
    let read = serde_json::to_string(&json!([bob_row])).unwrap().len();
    let limits = Limits { expand: ExpandLimits { bytes: 2 * read, ..ExpandLimits::default() }, ..Limits::default() };
    let server = serve_with(limits).await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for sub_id in ["a", "b", "c"] {
        assert_eq!(sub(&mut client, sub_id, json!(["author"])).await["t"], "snapshot");
    }
    let calls = server.hub.feed_counts().prefetch_queries;
    let seq = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    let insert =
        |sub: &str| json!({"t": "change", "sub": sub, "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4")});
    let mut first = insert("a");
    first["expanded"] = json!([forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"]))]);
    assert_eq!(frames_until_commit(&mut client, seq).await, [first, insert("b"), insert("c"), commit(seq)]);
    assert_eq!(server.hub.feed_counts().prefetch_queries, calls + 2, "the read of c does not run");
}

/// Spec section 10.3, the frames of one commit, rules 2, 3 and 6: a frame of a read that failed is not in the
/// frame order, so a later frame of an earlier read keeps its `expanded`. Here the commit gives three frames
/// of one subscription: the update of n1 (read 1: the changed link `author`), the insert of n4 (read 2: the
/// inserts; its author does not convert, so the read fails), and the update of n2 (read 1 again).
#[tokio::test]
async fn a_later_frame_of_an_earlier_read_keeps_expanded_when_a_frame_between_them_has_none() {
    let server = serve().await;
    fill(&server);
    write(&server, &alice(), json!([author("dan", "Dan", "alice", false)])).unwrap();
    // Text that is not UTF-8, written outside capture.
    server
        .database
        .with_writer(|conn| conn.execute("UPDATE notes_authors SET name = CAST(x'ff' AS TEXT) WHERE id = ?1", [test_id("dan")]))
        .unwrap()
        .unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author"])).await["t"], "snapshot");
    let calls = server.hub.feed_counts().prefetch_queries;
    let seq = write(
        &server,
        &alice(),
        json!([
            update("notes", "n1", json!({"author": "bob"})),
            note("n4", "d", "alice", false, Some("dan")),
            update("notes", "n2", json!({"author": "alice"}))
        ]),
    )
    .unwrap();
    let change = |event: &str, name: &str| json!({"t": "change", "sub": "s", "seq": seq, "event": event, "row": row_as(&server, &alice(), "notes", name)});
    let mut first = change("update", "n1");
    first["expanded"] = json!([forward("author", "authors", rows_as(&server, &alice(), "authors", &["bob"]))]);
    let mut last = change("update", "n2");
    last["expanded"] = json!([forward("author", "authors", rows_as(&server, &alice(), "authors", &["alice"]))]);
    assert_eq!(frames_until_commit(&mut client, seq).await, [first, change("insert", "n4"), last, commit(seq)]);
    assert_eq!(server.hub.feed_counts().prefetch_queries, calls + 2, "both reads ran");
}

/// A prefetch read that fails (a stored value of a related row does not convert) gives no `expanded`: the
/// `change` frames of the commit go out without it, and the connection stays open.
#[tokio::test]
async fn a_prefetch_read_that_fails_sends_the_change_frames_without_expanded() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author"])).await["t"], "snapshot");
    // Text that is not UTF-8, written outside capture.
    server
        .database
        .with_writer(|conn| conn.execute("UPDATE notes_authors SET name = CAST(x'ff' AS TEXT) WHERE id = ?1", [test_id("bob")]))
        .unwrap()
        .unwrap();
    // Fix A: the raw change raised the number; its commit has no change, so the client gets only its marker.
    let raised = server.database.seq().unwrap();
    assert_eq!(frames_until_commit(&mut client, raised).await, [commit(raised)]);
    let seq = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [json!({"t": "change", "sub": "s", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n4")}), commit(seq)]
    );
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    let seq = write(&server, &alice(), json!([note("n5", "e", "alice", false, Some("alice"))])).unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "event": "insert", "row": row_as(&server, &alice(), "notes", "n5"), "expanded": [
                forward("author", "authors", rows_as(&server, &alice(), "authors", &["alice"]))
            ]}),
            commit(seq),
        ]
    );
}

// ---------------------------------------------------------------------------------------------- the pending query

#[tokio::test]
async fn a_sub_with_expand_waits_for_its_permit_while_the_connection_answers_pings() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let held = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "s", "collection": NOTES, "where": null, "expand": ["author"]})).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}));
    assert_eq!(server.hub.sub_queries().waiting, 1);
    drop(held);
    let snapshot = client.next().await;
    assert_eq!((snapshot["t"].as_str(), snapshot["expanded"][0]["path"].as_str()), (Some("snapshot"), Some("author")), "{snapshot}");
}

// ---------------------------------------------------------------------------------------------- limits

/// The left-out rule (spec section 10.4): a node of more than `MAX_SNAPSHOT_ROWS` rows has no entry in the
/// snapshot, and it is not an error. Before Part B the `sub` was refused with `too_many_rows`.
#[tokio::test]
async fn a_node_of_more_than_max_snapshot_rows_is_left_out_of_the_snapshot() {
    let cap = 2 * MAX_SNAPSHOT_ROWS;
    let server = start_with_back_relation_rows(SCHEMA, cap).await;
    let mut ops = vec![note("n1", "a", "alice", false, None)];
    ops.extend((0..=MAX_SNAPSHOT_ROWS).map(|index| comment(&format!("c{index:05}"), "n1", None, "alice", false)));
    write(&server, &alice(), Value::Array(ops)).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let answer = sub(&mut client, "s", json!(["comments_via_note"])).await;
    assert_eq!(answer["t"], "snapshot", "{}", answer["t"]);
    assert_eq!(answer["rows"].as_array().map(Vec::len), Some(1));
    assert_eq!(answer["expanded"], json!([]), "the node has no entry");
    // One child fewer fits.
    write(&server, &alice(), json!([{"op": "delete", "collection": "notes/comments", "id": "c00000"}])).unwrap();
    let snapshot = sub(&mut client, "s2", json!(["comments_via_note"])).await;
    assert_eq!(snapshot["expanded"][0]["rows"].as_array().map(Vec::len), Some(MAX_SNAPSHOT_ROWS), "{}", snapshot["t"]);
}

/// The left-out rule (spec section 10.4): a node that would make `expanded` pass 16 MiB has no entry in the
/// snapshot, and it is not an error. Before Part B the `sub` was refused with `too_many_rows`.
#[tokio::test]
async fn a_node_that_would_pass_16_mib_is_left_out_of_the_snapshot() {
    let server = serve().await;
    // 17 comments of 1 MiB each: more than 16 MiB as JSON.
    let body = "x".repeat(1_048_576);
    let mut ops = vec![note("n1", "a", "alice", false, None)];
    ops.extend((0..17).map(|index| {
        insert("comments", json!({"id": format!("c{index:02}"), "note": "n1", "body": body, "owner": "alice", "private": false}))
    }));
    write(&server, &alice(), Value::Array(ops)).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let answer = sub(&mut client, "s", json!(["comments_via_note"])).await;
    assert_eq!(answer["t"], "snapshot", "{}", answer["t"]);
    assert_eq!(answer["rows"].as_array().map(Vec::len), Some(1));
    assert_eq!(answer["expanded"], json!([]), "the node has no entry");
}

/// 5000 tasks of project `p1` (which alice is a member of), each by its own author: a `sub` of the tasks
/// with `expand: ["author"]` holds 5000 root rows and gets 5000 node rows.
fn fill_tasks(server: &TestServer) {
    let mut ops = vec![insert("members", json!({"id": "m1", "project": "p1", "user": "alice"}))];
    for index in 0..5000 {
        ops.push(author(&format!("a{index:04}"), "n", "alice", false));
        ops.push(insert("tasks", json!({"id": format!("t{index:04}"), "project": "p1", "author": format!("a{index:04}")})));
    }
    write(server, &alice(), Value::Array(ops)).unwrap();
}

/// The root rows of a `sub` count against `MAX_CONNECTION_ROWS`; the rows of its `expanded` do not (the client
/// holds them under key subscriptions, which count them when they answer). `unsub` and an end free the count.
#[tokio::test]
async fn the_root_rows_count_against_the_connection_rows_and_the_expanded_rows_do_not() {
    assert_eq!(MAX_CONNECTION_ROWS, 100_000);
    let config = HubConfig { limits: Limits { rate_burst: 1000, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(SCHEMA, config).await;
    fill_tasks(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let tasks = json!({"expand": ["author"]});
    // 20 subs with expand hold 100 000 root rows (and got 100 000 node rows, which do not count).
    for index in 0..20 {
        let snapshot = sub_of(&mut client, &format!("e{index}"), "notes/tasks", tasks.clone()).await;
        assert_eq!(snapshot["expanded"][0]["rows"].as_array().map(Vec::len), Some(5000), "{}", snapshot["t"]);
    }
    let message = "the subscriptions of a connection hold at most 100000 snapshot rows; send unsub for one first";
    let refused = sub_of(&mut client, "over", "notes/tasks", tasks.clone()).await;
    assert_eq!(refused, json!({"t": "error", "code": "too_many_rows", "message": message, "id": "over", "limit": "connection"}));
    client.send(json!({"t": "unsub", "id": "e0"})).await;
    assert_eq!(sub_of(&mut client, "over", "notes/tasks", tasks.clone()).await["t"], "snapshot");
    // An end frees them too: 5001 more tasks take each task subscription (all queried, as `tasks` is
    // dependent) past `MAX_SNAPSHOT_ROWS` root rows, and each ends with `too_many_rows`.
    let more: Vec<Value> = (5000..10_001).map(|index| insert("tasks", json!({"id": format!("t{index:05}"), "project": "p1"}))).collect();
    let seq = write(&server, &alice(), Value::Array(more)).unwrap();
    let frames = frames_until_commit(&mut client, seq).await;
    let ended: Vec<&str> = frames
        .iter()
        .filter(|frame| frame["code"] == "too_many_rows" && frame["limit"] == "subscription")
        .map(|frame| frame["id"].as_str().unwrap())
        .collect();
    assert_eq!(ended.len(), 20, "{ended:?}");
    // The connection holds no rows now: a sub with expand of the notes gets its snapshot.
    fill(&server);
    let snapshot = sub(&mut client, "after", json!(["author"])).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
}
