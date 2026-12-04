//! Expand on the wire (protocol 3, spec sections 4, 5 and 6). Part 1 (this task): the JSON of `sub` with
//! `expand`, of `snapshot` with `expanded`, of `change` with `path` and of `cap`; each refusal of a path; the snapshot of a `sub` with `expand` (the nodes in
//! breadth-first order, the cap of a back node, the rules of each node's collection, a window); a `since`
//! that is ignored; the limits of rows and bytes. Part 2: the live expansion (spec section 6.5),
//! on its own schema (`LIVE`): after each `commit` frame, the rows that a client holds (an `ExpandModel` built
//! from the frames) equal a new evaluation for its user.
//!
//! The tests run on tokio's current-thread runtime: `TestServer::write_as` blocks that thread until the
//! commit. No test waits for a time.
//!
//! Ids are ULIDs: the tests name a row or a user by a short name, `write` stores `test_id` of each name in an id
//! or a link field, and `sub_of`, `frames_until_commit` and `summary` give the frames with each test id back as
//! its name.
use ferrobase_data::{
    Extent, Hooks, HooksFactory, MAX_BACK_RELATION_ROWS, MAX_EXPAND_PATH_BYTES, MAX_SNAPSHOT_ROWS, NoHooks, Row, RowId, Scalar, User,
    is_ulid, test_id,
};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    protocol::{ClientMessage, Event, ExpandedNode, ServerMessage},
    server::MAX_CONNECTION_ROWS,
    test_support::{Client, ExpandModel, TestServer, start, start_with_back_relation_rows, start_with_config},
};
use serde_json::{Value, json};

/// Package `notes`:
/// - `authors`: a user reads an author that is not private, and the own one (`user`); `secret` only the
///   author's own user reads.
/// - `notes`: a user reads a note that is not private, and the own ones (`owner`). `author` points to
///   `authors`; `secret_author` too, but only the owner reads it, so no expand may go through it.
/// - `comments`: as `notes`. `note` points to `notes` and has an index; `loose` points to `notes` and has no
///   index; `author` points to `authors`.
/// - `tasks` is dependent: a user reads the tasks of a project that a `members` row of the user names.
const SCHEMA: &str = r#"{
    "formatVersion": 3,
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
            "indexes": [{ "fields": ["note"], "unique": false }],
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
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

const NOTES: &str = "notes/notes";

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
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
    start(SCHEMA, no_hooks()).await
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

// ---------------------------------------------------------------------------------------------- the JSON

#[test]
fn the_default_back_relation_cap_is_max_back_relation_rows() {
    assert_eq!(Limits::default().back_relation_rows, MAX_BACK_RELATION_ROWS);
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
fn snapshot_change_and_cap_serialize_to_the_json_of_the_spec() {
    let node = |path: &str, collection: &str, rows: Vec<Value>, capped: Option<Vec<&str>>| ExpandedNode {
        path: path.into(),
        collection: collection.into(),
        rows: rows.into_iter().map(row_of).collect(),
        capped: capped.map(|ids| ids.into_iter().map(RowId::from).collect()),
    };
    let snapshot = ServerMessage::Snapshot {
        sub: "s4".into(),
        rows: vec![row_of(json!({"id": "n1", "title": "a", "private": false, "owner": "alice", "author": "alice", "_version": 1}))],
        seq: 57,
        until: None,
        expanded: Some(vec![
            node("author", "notes/authors", vec![json!({"id": "alice", "name": "Alice", "user": "alice", "_version": 3})], None),
            node(
                "comments_via_note",
                "notes/comments",
                vec![json!({"id": "c1", "note": "n1", "author": "bob", "body": "hi", "_version": 1})],
                Some(vec![]),
            ),
            node(
                "comments_via_note.author",
                "notes/authors",
                vec![json!({"id": "bob", "name": "Bob", "user": "bob", "_version": 1})],
                None,
            ),
        ]),
    };
    // The spec's example, with the keys of each row in the order that the server sends them (by name).
    assert_eq!(
        serde_json::to_string(&snapshot).unwrap(),
        concat!(
            r#"{"t":"snapshot","sub":"s4","rows":[{"_version":1,"author":"alice","id":"n1","owner":"alice","private":false,"title":"a"}],"seq":57,"#,
            r#""expanded":[{"path":"author","collection":"notes/authors","rows":[{"_version":3,"id":"alice","name":"Alice","user":"alice"}]},"#,
            r#"{"path":"comments_via_note","collection":"notes/comments","rows":[{"_version":1,"author":"bob","body":"hi","id":"c1","note":"n1"}],"capped":[]},"#,
            r#"{"path":"comments_via_note.author","collection":"notes/authors","rows":[{"_version":1,"id":"bob","name":"Bob","user":"bob"}]}]}"#
        )
    );
    let plain = ServerMessage::Snapshot { sub: "s1".into(), rows: Vec::new(), seq: 3, until: None, expanded: None };
    assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"t":"snapshot","sub":"s1","rows":[],"seq":3}"#);

    let update = ServerMessage::Change {
        sub: "s4".into(),
        seq: 58,
        path: Some("author".into()),
        event: Event::Update,
        row: Some(row_of(json!({"id": "alice", "name": "Alice B.", "user": "alice", "_version": 4}))),
        id: None,
    };
    assert_eq!(
        serde_json::to_string(&update).unwrap(),
        r#"{"t":"change","sub":"s4","seq":58,"path":"author","event":"update","row":{"_version":4,"id":"alice","name":"Alice B.","user":"alice"}}"#
    );
    let delete = ServerMessage::Change {
        sub: "s4".into(),
        seq: 59,
        path: Some("comments_via_note".into()),
        event: Event::Delete,
        row: None,
        id: Some("c1".into()),
    };
    assert_eq!(
        serde_json::to_string(&delete).unwrap(),
        r#"{"t":"change","sub":"s4","seq":59,"path":"comments_via_note","event":"delete","id":"c1"}"#
    );
    let own = ServerMessage::Change { sub: "s1".into(), seq: 3, path: None, event: Event::Delete, row: None, id: Some("n1".into()) };
    assert_eq!(serde_json::to_string(&own).unwrap(), r#"{"t":"change","sub":"s1","seq":3,"event":"delete","id":"n1"}"#);
    let cap = ServerMessage::Cap { sub: "s4".into(), seq: 60, path: "comments_via_note".into(), parent: "n1".into(), capped: true };
    assert_eq!(
        serde_json::to_string(&cap).unwrap(),
        r#"{"t":"cap","sub":"s4","seq":60,"path":"comments_via_note","parent":"n1","capped":true}"#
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
    let server = start_with_back_relation_rows(SCHEMA, no_hooks(), 2).await;
    fill(&server);
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let snapshot = sub(&mut bob, "s", json!(["comments_via_note"])).await;
    let node = &snapshot["expanded"][0];
    let ids: Vec<&str> = node["rows"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap()).collect();
    // n1 has c1, c2 and c3 for bob: the first 2 by id, and n1 is capped. n2 has c4 only.
    assert_eq!(ids, ["c1", "c2", "c4"]);
    assert_eq!(node["capped"], json!(["n1"]));
    // For alice, c3 is hidden and does not count toward the cap: n1 has exactly 2 children, and is complete.
    let mut alice_client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = sub(&mut alice_client, "s", json!(["comments_via_note"])).await;
    assert_eq!(snapshot["expanded"][0]["capped"], json!([]), "{snapshot}");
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

// ---------------------------------------------------------------------------------------------- reconnect

#[tokio::test]
async fn a_sub_with_expand_and_since_on_a_resumed_connection_gets_a_snapshot() {
    let server = serve().await;
    fill(&server);
    let (first, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    drop(first);
    let session = ready["session"].as_str().unwrap().to_string();
    let since = write(&server, &alice(), json!([note("n4", "d", "alice", false, Some("bob"))])).unwrap();
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    // The plain `sub` with this `since` gets a delta: the connection could resume it.
    let delta = sub_of(&mut client, "plain", NOTES, json!({"since": since - 1})).await;
    assert_eq!(delta["t"], "delta", "{delta}");
    // With `expand` the server ignores `since`: the root and every node come in full.
    let snapshot = sub_of(&mut client, "s", NOTES, json!({"since": since - 1, "expand": ["author"]})).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    assert_eq!(snapshot["seq"], since);
    assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(3), "n1, n2, n4");
    let authors: Vec<&str> = snapshot["expanded"][0]["rows"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(authors, ["alice", "bob"]);
}

// ---------------------------------------------------------------------------------------------- the live feed

/// The root and the nodes are live: a change of a root row gets its `change` frame with no `path`, and a
/// change of a node row gets its frame with the node's `path`, before the root's frames. Nodes of one depth
/// come in reverse plan order (`author` is before `comments_via_note` in the plan).
#[tokio::test]
async fn after_the_snapshot_the_root_and_the_nodes_are_live() {
    let server = serve().await;
    fill(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(sub(&mut client, "s", json!(["author", "comments_via_note"])).await["t"], "snapshot");
    let seq = write(&server, &alice(), json!([{"op": "update", "collection": NOTES, "id": "n1", "set": {"title": "a2"}}])).unwrap();
    let frames = frames_until_commit(&mut client, seq).await;
    assert_eq!(
        frames,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "event": "update",
                   "row": {"id": "n1", "title": "a2", "owner": "alice", "private": false, "author": "alice", "secret_author": "alice", "_version": 2}}),
            json!({"t": "commit", "seq": seq}),
        ]
    );
    let seq = write(
        &server,
        &alice(),
        json!([
            {"op": "update", "collection": "notes/authors", "id": "alice", "set": {"name": "Alice B."}},
            comment("c5", "n1", None, "alice", false),
        ]),
    )
    .unwrap();
    assert_eq!(
        frames_until_commit(&mut client, seq).await,
        [
            json!({"t": "change", "sub": "s", "seq": seq, "path": "comments_via_note", "event": "insert",
                   "row": {"id": "c5", "note": "n1", "loose": null, "author": null, "body": "b-c5", "owner": "alice", "private": false, "_version": 1}}),
            json!({"t": "change", "sub": "s", "seq": seq, "path": "author", "event": "update",
                   "row": {"id": "alice", "name": "Alice B.", "user": "alice", "private": false, "secret": "s-alice", "_version": 2}}),
            json!({"t": "commit", "seq": seq}),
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

#[tokio::test]
async fn a_node_of_more_than_max_snapshot_rows_is_too_many_rows_with_the_id() {
    let cap = 2 * MAX_SNAPSHOT_ROWS;
    let server = start_with_back_relation_rows(SCHEMA, no_hooks(), cap).await;
    let mut ops = vec![note("n1", "a", "alice", false, None)];
    ops.extend((0..=MAX_SNAPSHOT_ROWS).map(|index| comment(&format!("c{index:05}"), "n1", None, "alice", false)));
    write(&server, &alice(), Value::Array(ops)).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let answer = sub(&mut client, "s", json!(["comments_via_note"])).await;
    assert_eq!(
        (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
        (Some("error"), Some("too_many_rows"), Some("s")),
        "{answer}"
    );
    assert_eq!(answer["message"], "the result has more than 10000 rows; a filter or a limit must narrow it");
    // One child fewer fits.
    write(&server, &alice(), json!([{"op": "delete", "collection": "notes/comments", "id": "c00000"}])).unwrap();
    let snapshot = sub(&mut client, "s", json!(["comments_via_note"])).await;
    assert_eq!(snapshot["expanded"][0]["rows"].as_array().map(Vec::len), Some(MAX_SNAPSHOT_ROWS), "{}", snapshot["t"]);
}

#[tokio::test]
async fn an_expanded_snapshot_of_more_than_16_mib_is_too_many_rows_with_the_id() {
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
    assert_eq!(
        (answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()),
        (Some("error"), Some("too_many_rows"), Some("s")),
        "{answer}"
    );
    assert_eq!(
        answer["message"],
        "the expanded answer is too large: more than 16777216 bytes; a filter, a limit or fewer paths must narrow it"
    );
}

/// 5000 tasks of project `p1` (which alice is a member of), each by its own author: a `sub` of the tasks
/// with `expand: ["author"]` holds 5000 root rows and 5000 node rows.
fn fill_tasks(server: &TestServer) {
    let mut ops = vec![insert("members", json!({"id": "m1", "project": "p1", "user": "alice"}))];
    for index in 0..5000 {
        ops.push(author(&format!("a{index:04}"), "n", "alice", false));
        ops.push(insert("tasks", json!({"id": format!("t{index:04}"), "project": "p1", "author": format!("a{index:04}")})));
    }
    write(server, &alice(), Value::Array(ops)).unwrap();
}

#[tokio::test]
async fn the_root_and_node_rows_count_against_the_connection_rows_and_unsub_and_an_end_free_them() {
    assert_eq!(MAX_CONNECTION_ROWS, 100_000);
    let config = HubConfig { limits: Limits { rate_burst: 1000, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(SCHEMA, no_hooks(), config).await;
    fill_tasks(&server);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let tasks = |expand: bool| if expand { json!({"expand": ["author"]}) } else { json!({}) };
    // 9 subs with expand hold 90 000 rows (only 45 000 if the node rows did not count).
    for index in 0..9 {
        let snapshot = sub_of(&mut client, &format!("e{index}"), "notes/tasks", tasks(true)).await;
        assert_eq!(snapshot["expanded"][0]["rows"].as_array().map(Vec::len), Some(5000), "{}", snapshot["t"]);
    }
    assert_eq!(sub_of(&mut client, "p", "notes/tasks", tasks(false)).await["t"], "snapshot");
    // 95 000 rows: the answer of one more with expand (10 000) does not fit, and nothing is kept.
    let message = "the subscriptions of a connection hold at most 100000 snapshot rows; send unsub for one first";
    let refused = sub_of(&mut client, "big", "notes/tasks", tasks(true)).await;
    assert_eq!(refused, json!({"t": "error", "code": "too_many_rows", "message": message, "id": "big"}));
    // A plain one (5000) fits: 100 000 rows. Then any `sub` is refused before its query.
    assert_eq!(sub_of(&mut client, "q", "notes/tasks", tasks(false)).await["t"], "snapshot");
    assert_eq!(sub_of(&mut client, "none", "notes/tasks", tasks(false)).await["code"], "too_many_rows");
    // `unsub` of a sub with expand frees its root and node rows: one more with expand fits again.
    client.send(json!({"t": "unsub", "id": "e0"})).await;
    assert_eq!(sub_of(&mut client, "big", "notes/tasks", tasks(true)).await["t"], "snapshot");
    // An end frees them too: 5001 more tasks take each task subscription (all queried, as `tasks` is
    // dependent) past `MAX_SNAPSHOT_ROWS` root rows, and each ends with `too_many_rows`.
    let more: Vec<Value> = (5000..10_001).map(|index| insert("tasks", json!({"id": format!("t{index:05}"), "project": "p1"}))).collect();
    let seq = write(&server, &alice(), Value::Array(more)).unwrap();
    let frames = frames_until_commit(&mut client, seq).await;
    let ended: Vec<&str> =
        frames.iter().filter(|frame| frame["code"] == "too_many_rows").map(|frame| frame["id"].as_str().unwrap()).collect();
    assert_eq!(ended.len(), 11, "{ended:?}");
    // The connection holds no rows now: a sub with expand of the notes gets its snapshot.
    fill(&server);
    let snapshot = sub(&mut client, "after", json!(["author"])).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
}

// ---------------------------------------------------------------------------------------------- part 2: the live expansion

/// Package `notes`, for the live expansion:
/// - `authors`, `notes`, `comments`: a user reads a row that is not private, and the own rows (`user` of an
///   author, `owner` of a note or a comment); `authors.secret` only the author's own user reads.
/// - `notes.author` to `authors`, `notes.parent` to `notes` (a tree), `notes.label` to `labels`;
///   `comments.note` (cascade) to `notes`, `comments.author` to `authors`; `tasks.note` (cascade) to `notes`.
/// - `labels` and `tasks` are dependent: a user reads them for the projects that a `members` row of the user names.
/// - Each field that a back-relation reads has an index: `notes.author`, `notes.parent`, `comments.note`, `tasks.note`.
const LIVE: &str = r#"{
    "formatVersion": 3,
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
                "parent": { "type": "relation", "target": "notes", "onDelete": "setNull", "required": false },
                "label": { "type": "relation", "target": "labels", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }, { "fields": ["parent"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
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
        "labels": {
            "fields": { "project": { "type": "text", "required": true }, "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "tasks": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": true },
                "project": { "type": "text", "required": true },
                "title": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

fn bob() -> User {
    User { id: test_id("bob").into(), role: "member".into() }
}

fn live_note(id: &str, title: &str, owner: &str, private: bool, author: Option<&str>) -> Value {
    insert("notes", json!({"id": id, "title": title, "owner": owner, "private": private, "author": author}))
}

fn live_comment(id: &str, note: &str, author: Option<&str>, owner: &str, private: bool) -> Value {
    insert("comments", json!({"id": id, "note": note, "author": author, "owner": owner, "private": private}))
}

fn update(collection: &str, id: &str, set: Value) -> Value {
    json!({"op": "update", "collection": format!("notes/{collection}"), "id": id, "set": set})
}

fn delete(collection: &str, id: &str) -> Value {
    json!({"op": "delete", "collection": format!("notes/{collection}"), "id": id})
}

/// Authors `alice` (public) and `bob` (public) and `carol` (private, of bob); notes `n1` ("a", alice's, by
/// alice), `n2` ("b", bob's, by bob), `n3` ("c", bob's, private, by carol); no parents.
fn live_rows() -> Value {
    json!([
        author("alice", "Alice", "alice", false),
        author("bob", "Bob", "bob", false),
        author("carol", "Carol", "bob", true),
        live_note("n1", "a", "alice", false, Some("alice")),
        live_note("n2", "b", "bob", false, Some("bob")),
        live_note("n3", "c", "bob", true, Some("carol")),
    ])
}

/// One client with one `sub` with `expand` (id `s`), and the rows that it holds.
struct Watcher {
    client: Client,
    user: User,
    model: ExpandModel,
    address: String,
    filter: Value,
    /// The `orderBy` and the end value (`until`) of an ordered sub, from its snapshot.
    window: Option<(Value, Option<Value>)>,
    paths: Vec<&'static str>,
}

/// A server with the `LIVE` schema and the watchers of a test.
struct Live {
    server: TestServer,
    cap: usize,
    watchers: Vec<Watcher>,
}

impl Live {
    /// A server whose back nodes keep at most `cap` children of a parent, with the rows `rows`.
    async fn start(cap: usize, rows: Value) -> Live {
        let server = start_with_back_relation_rows(LIVE, no_hooks(), cap).await;
        write(&server, &alice(), rows).unwrap();
        Live { server, cap, watchers: Vec::new() }
    }

    /// A new client of `user` with a `sub` of the notes with `expand: paths` and the keys of `extra`
    /// (`where`, `orderBy`, `limit`); its snapshot must equal a new evaluation.
    async fn watch(&mut self, user: User, paths: &[&'static str], extra: Value) {
        self.watch_of(user, "notes/notes", paths, extra).await;
    }

    async fn watch_of(&mut self, user: User, address: &str, paths: &[&'static str], extra: Value) {
        let mut client = Client::connect(self.server.port, user.id.as_str()).await;
        let mut extra = extra;
        extra["expand"] = json!(paths);
        let snapshot = sub_raw(&mut client, "s", address, extra.clone()).await;
        assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
        let mut model = ExpandModel::default();
        model.apply("s", &snapshot);
        let window = extra.get("orderBy").map(|order| (order.clone(), snapshot.get("until").map(|until| until["value"].clone())));
        let filter = extra.get("where").cloned().unwrap_or(Value::Null);
        let watcher = Watcher { client, user, model, address: address.to_string(), filter, window, paths: paths.to_vec() };
        self.check(&watcher);
        self.watchers.push(watcher);
    }

    /// The client's rows equal a new evaluation for its user.
    fn check(&self, watcher: &Watcher) {
        let window = watcher.window.as_ref().map(|(order, until)| {
            let extent = match until {
                Some(value) => Extent::Until(serde_json::from_value::<Scalar>(value.clone()).unwrap()),
                None => Extent::All,
            };
            (order, extent)
        });
        let fresh =
            ExpandModel::fresh(&self.server.database, &watcher.user, &watcher.address, &watcher.filter, window, &watcher.paths, self.cap);
        assert_eq!(watcher.model, fresh, "user {}", watcher.user.id.as_str());
    }

    /// Writes `ops` (as alice) and reads each watcher's frames up to and with the `commit` frame; after it,
    /// each watcher's rows equal a new evaluation. Returns the frames of each watcher, in watch order.
    async fn commit(&mut self, ops: Value) -> Vec<Vec<Value>> {
        let seq = write(&self.server, &alice(), ops).unwrap();
        self.frames_until(seq).await
    }

    async fn frames_until(&mut self, seq: u64) -> Vec<Vec<Value>> {
        let mut all = Vec::new();
        for index in 0..self.watchers.len() {
            let frames = frames_raw(&mut self.watchers[index].client, seq).await;
            for frame in &frames {
                self.watchers[index].model.apply("s", frame);
            }
            self.check(&self.watchers[index]);
            all.push(frames.into_iter().map(unnamed).collect());
        }
        all
    }
}

/// The frames of one commit in short: `<path or root> <event> <id>`, `cap <path> <parent> <capped>`,
/// `error <code> <id>`, and `commit`.
fn summary(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .map(|frame| match frame["t"].as_str() {
            Some("change") => {
                let id = frame["id"].as_str().or_else(|| frame["row"]["id"].as_str()).unwrap_or("?");
                format!("{} {} {id}", frame["path"].as_str().unwrap_or("root"), frame["event"].as_str().unwrap_or("?"))
            }
            Some("cap") => {
                format!("cap {} {} {}", frame["path"].as_str().unwrap_or("?"), frame["parent"].as_str().unwrap_or("?"), frame["capped"])
            }
            Some("error") => format!("error {} {}", frame["code"].as_str().unwrap_or("?"), frame["id"].as_str().unwrap_or("?")),
            Some(other) => other.to_string(),
            None => frame.to_string(),
        })
        .collect()
}

fn summaries(frames: &[Vec<Value>]) -> Vec<Vec<String>> {
    frames.iter().map(|frames| summary(frames)).collect()
}

/// Source 1: a target row changes (an update), a field of it becomes hidden or visible (the user's view of
/// a field rule), and the row itself becomes hidden and visible again by its read rule.
#[tokio::test]
async fn a_target_row_change_is_a_node_update_and_its_rules_hide_a_field_or_the_row() {
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, live_rows()).await;
    live.watch(alice(), &["author"], json!({})).await;
    live.watch(bob(), &["author"], json!({})).await;
    let frames = live.commit(json!([update("authors", "bob", json!({"name": "Bob B."}))])).await;
    let seq = live.server.database.seq().unwrap();
    assert_eq!(
        frames[0],
        [
            json!({"t": "change", "sub": "s", "seq": seq, "path": "author", "event": "update",
                   "row": {"id": "bob", "name": "Bob B.", "user": "bob", "private": false, "_version": 2}}),
            json!({"t": "commit", "seq": seq}),
        ]
    );
    assert_eq!(summary(&frames[1]), ["author update bob", "commit"]);
    // The author alice moves to the user bob: alice no longer reads its secret, bob does.
    let frames = live.commit(json!([update("authors", "alice", json!({"user": "bob"}))])).await;
    let seq = live.server.database.seq().unwrap();
    assert_eq!(
        frames[0][0],
        json!({"t": "change", "sub": "s", "seq": seq, "path": "author", "event": "update",
               "row": {"id": "alice", "name": "Alice", "user": "bob", "private": false, "_version": 2}})
    );
    assert_eq!(frames[1][0]["row"]["secret"], "s-alice", "{}", frames[1][0]);
    // bob's author becomes private: alice may not read it any more; bob still does.
    let frames = live.commit(json!([update("authors", "bob", json!({"private": true}))])).await;
    assert_eq!(summaries(&frames), [vec!["author delete bob", "commit"], vec!["author update bob", "commit"]]);
    // A change of carol, whom alice cannot read and whom no note of hers names: nothing for alice.
    let frames = live.commit(json!([update("authors", "carol", json!({"name": "Carol B."}))])).await;
    assert_eq!(summaries(&frames), [vec!["commit"], vec!["author update carol", "commit"]]);
    let frames = live.commit(json!([update("authors", "bob", json!({"private": false}))])).await;
    assert_eq!(summaries(&frames), [vec!["author insert bob", "commit"], vec!["author update bob", "commit"]]);
}

/// Source 2 and 8: a parent's link moves from one target to another (the old target leaves only when no
/// other parent row of the node names it; the new one enters), and the parent's own frame comes last.
#[tokio::test]
async fn a_parent_link_moves_and_a_target_leaves_only_with_its_last_parent() {
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, live_rows()).await;
    live.watch(alice(), &["author"], json!({})).await;
    live.watch(bob(), &["author"], json!({})).await;
    // n1: alice -> carol. carol is hidden from alice; bob holds carol already (for n3).
    let frames = live.commit(json!([update("notes", "n1", json!({"author": "carol"}))])).await;
    assert_eq!(
        summaries(&frames),
        [vec!["author delete alice", "root update n1", "commit"], vec!["author delete alice", "root update n1", "commit"]]
    );
    // n1: carol -> alice: alice enters again.
    let frames = live.commit(json!([update("notes", "n1", json!({"author": "alice"}))])).await;
    let seq = live.server.database.seq().unwrap();
    assert_eq!(
        frames[0],
        [
            json!({"t": "change", "sub": "s", "seq": seq, "path": "author", "event": "insert",
                   "row": {"id": "alice", "name": "Alice", "user": "alice", "private": false, "secret": "s-alice", "_version": 1}}),
            json!({"t": "change", "sub": "s", "seq": seq, "event": "update",
                   "row": {"id": "n1", "title": "a", "owner": "alice", "private": false, "author": "alice", "parent": null, "label": null, "_version": 3}}),
            json!({"t": "commit", "seq": seq}),
        ]
    );
    // n2 names alice too: two parents share alice, and bob has no parent left.
    let frames = live.commit(json!([update("notes", "n2", json!({"author": "alice"}))])).await;
    assert_eq!(summaries(&frames), vec![vec!["author delete bob", "root update n2", "commit"]; 2]);
    // n1 leaves alice: n2 still names her, so she stays.
    let frames = live.commit(json!([update("notes", "n1", json!({"author": "bob"}))])).await;
    assert_eq!(summaries(&frames), vec![vec!["author insert bob", "root update n1", "commit"]; 2]);
    // n2 leaves alice too: now she goes.
    let frames = live.commit(json!([update("notes", "n2", json!({"author": null}))])).await;
    assert_eq!(summaries(&frames), vec![vec!["author delete alice", "root update n2", "commit"]; 2]);
}

/// Source 3: a parent row enters and leaves the root by an insert, the filter, the read rule and a delete:
/// its targets and its children enter and leave with it.
#[tokio::test]
async fn a_parent_that_enters_or_leaves_the_root_brings_or_takes_its_targets_and_children() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().extend([live_comment("c1", "n1", None, "alice", false), live_comment("c2", "n2", None, "bob", false)]);
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, rows).await;
    let filter = json!({"title": {"_neq": "x"}});
    live.watch(alice(), &["author", "comments_via_note"], json!({"where": filter})).await;
    live.watch(bob(), &["author", "comments_via_note"], json!({"where": filter})).await;
    let both = |frames: &[Vec<Value>], expected: &[&str]| {
        for frames in frames {
            assert_eq!(summary(frames), expected);
        }
    };
    // An insert: the note, its new author and its comment in one commit.
    let frames = live
        .commit(json!([
            author("dave", "Dave", "alice", false),
            live_note("n4", "d", "alice", false, Some("dave")),
            live_comment("c4", "n4", None, "alice", false),
        ]))
        .await;
    both(&frames, &["comments_via_note insert c4", "author insert dave", "root insert n4", "commit"]);
    // The filter: the note leaves, then enters again.
    let frames = live.commit(json!([update("notes", "n4", json!({"title": "x"}))])).await;
    both(&frames, &["comments_via_note delete c4", "author delete dave", "root delete n4", "commit"]);
    let frames = live.commit(json!([update("notes", "n4", json!({"title": "y"}))])).await;
    both(&frames, &["comments_via_note insert c4", "author insert dave", "root insert n4", "commit"]);
    // The read rule: n2 becomes private; alice loses it, bob (its owner) keeps it.
    let frames = live.commit(json!([update("notes", "n2", json!({"private": true}))])).await;
    assert_eq!(summary(&frames[0]), ["comments_via_note delete c2", "author delete bob", "root delete n2", "commit"]);
    assert_eq!(summary(&frames[1]), ["root update n2", "commit"]);
    // A delete, with the cascade to its comment.
    let frames = live.commit(json!([delete("notes", "n4")])).await;
    both(&frames, &["comments_via_note delete c4", "author delete dave", "root delete n4", "commit"]);
}

/// Source 3 for a window: a row that leaves the window's range takes its targets; one that enters brings them.
#[tokio::test]
async fn a_row_that_leaves_or_enters_the_range_of_a_window_takes_or_brings_its_targets() {
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, live_rows()).await;
    let order = json!([{"field": "title", "direction": "asc", "nulls": "last"}]);
    live.watch(bob(), &["author"], json!({"orderBy": order, "limit": 2})).await;
    assert_eq!(live.watchers[0].window.as_ref().and_then(|(_, until)| until.clone()), Some(json!("b")));
    let frames = live.commit(json!([update("notes", "n2", json!({"title": "z"}))])).await;
    assert_eq!(summary(&frames[0]), ["author delete bob", "root delete n2", "commit"]);
    let frames = live.commit(json!([update("notes", "n3", json!({"title": "a"}))])).await;
    assert_eq!(summary(&frames[0]), ["author insert carol", "root insert n3", "commit"]);
}

/// Source 4: a child is inserted, deleted, moved between parents; and at the cap (3): a parent that gets one
/// child more is capped (the first 3 by id stay), a capped parent that loses a child takes the next one,
/// and a parent that falls to the cap is complete again. A child that the user may not read never counts.
#[tokio::test]
async fn children_enter_leave_and_move_and_the_cap_is_exact() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().extend([
        live_comment("c00", "n1", None, "bob", true),
        live_comment("c1", "n1", None, "alice", false),
        live_comment("c2", "n1", None, "alice", false),
        live_comment("c3", "n1", None, "alice", false),
        live_comment("c4", "n2", None, "alice", false),
    ]);
    let mut live = Live::start(3, rows).await;
    live.watch(alice(), &["comments_via_note"], json!({})).await;
    live.watch(bob(), &["comments_via_note"], json!({})).await;
    // bob reads c00 too: n1 has 4 children for him and is capped from the snapshot.
    assert_eq!(live.watchers[1].model.nodes["comments_via_note"].capped, [test_id("n1")].into());
    assert!(live.watchers[0].model.nodes["comments_via_note"].capped.is_empty());
    let frames = live.commit(json!([live_comment("c5", "n2", None, "alice", false)])).await;
    assert_eq!(summaries(&frames), vec![vec!["comments_via_note insert c5", "commit"]; 2]);
    let frames = live.commit(json!([delete("comments", "c5")])).await;
    assert_eq!(summaries(&frames), vec![vec!["comments_via_note delete c5", "commit"]; 2]);
    // c3 moves from n1 to n2 and back. For bob, n1 is capped: c3 leaves and the next child does not exist.
    let frames = live.commit(json!([update("comments", "c3", json!({"note": "n2"}))])).await;
    assert_eq!(summary(&frames[0]), ["comments_via_note update c3", "commit"]);
    assert_eq!(summary(&frames[1]), ["comments_via_note insert c3", "cap comments_via_note n1 false", "commit"]);
    let frames = live.commit(json!([update("comments", "c3", json!({"note": "n1"}))])).await;
    assert_eq!(summary(&frames[0]), ["comments_via_note update c3", "commit"]);
    assert_eq!(summary(&frames[1]), ["comments_via_note delete c3", "cap comments_via_note n1 true", "commit"]);
    // alice: n1 holds 3 (c1, c2, c3); c0 comes first by id and pushes c3 out.
    let frames = live.commit(json!([live_comment("c0", "n1", None, "alice", false)])).await;
    assert_eq!(
        summary(&frames[0]),
        ["comments_via_note insert c0", "comments_via_note delete c3", "cap comments_via_note n1 true", "commit"]
    );
    assert_eq!(summary(&frames[1]), ["comments_via_note insert c0", "comments_via_note delete c2", "commit"]);
    // A child after the first 3 by id: nothing changes.
    let frames = live.commit(json!([live_comment("c9", "n1", None, "alice", false)])).await;
    assert_eq!(summaries(&frames), vec![vec!["commit"]; 2]);
    // A capped parent loses a child: the next one by id enters, and the parent stays capped.
    let frames = live.commit(json!([delete("comments", "c1")])).await;
    assert_eq!(summary(&frames[0]), ["comments_via_note delete c1", "comments_via_note insert c3", "commit"]);
    assert_eq!(summary(&frames[1]), ["comments_via_note delete c1", "comments_via_note insert c2", "commit"]);
    // alice: c0, c2, c3 and c9: one more delete makes n1 complete.
    let frames = live.commit(json!([delete("comments", "c9")])).await;
    assert_eq!(summary(&frames[0]), ["cap comments_via_note n1 false", "commit"]);
    assert_eq!(summary(&frames[1]), ["commit"], "bob reads c0, c00, c2 and c3: still capped");
    // bob's private c00 becomes public: for alice a child that was hidden becomes visible at the cap.
    let frames = live.commit(json!([update("comments", "c00", json!({"private": false}))])).await;
    assert_eq!(
        summary(&frames[0]),
        ["comments_via_note insert c00", "comments_via_note delete c3", "cap comments_via_note n1 true", "commit"]
    );
    assert_eq!(summary(&frames[1]), ["comments_via_note update c00", "commit"]);
}

/// Source 5: dependent target collections change visibility through their dependency (`members`), with no
/// change of their own rows; their rows that change are read again by id.
#[tokio::test]
async fn a_dependent_forward_and_back_node_follow_their_dependency() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().extend([
        insert("labels", json!({"id": "l1", "project": "p1", "name": "one"})),
        insert("labels", json!({"id": "l2", "project": "p2", "name": "two"})),
        update("notes", "n1", json!({"label": "l1"})),
        update("notes", "n2", json!({"label": "l2"})),
        insert("tasks", json!({"id": "t1", "note": "n1", "project": "p1"})),
        insert("tasks", json!({"id": "t2", "note": "n2", "project": "p2"})),
    ]);
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, rows).await;
    live.watch(alice(), &["label", "tasks_via_note"], json!({})).await;
    live.watch(bob(), &["label", "tasks_via_note"], json!({})).await;
    assert!(live.watchers[0].model.nodes.values().all(|node| node.rows.is_empty()));
    let frames = live.commit(json!([insert("members", json!({"id": "m1", "project": "p1", "user": "alice"}))])).await;
    assert_eq!(summaries(&frames), [vec!["tasks_via_note insert t1", "label insert l1", "commit"], vec!["commit"]]);
    let frames = live.commit(json!([update("tasks", "t1", json!({"title": "x"})), update("labels", "l1", json!({"name": "uno"}))])).await;
    assert_eq!(summaries(&frames), [vec!["tasks_via_note update t1", "label update l1", "commit"], vec!["commit"]]);
    let frames = live.commit(json!([insert("tasks", json!({"id": "t3", "note": "n1", "project": "p1"}))])).await;
    assert_eq!(summaries(&frames), [vec!["tasks_via_note insert t3", "commit"], vec!["commit"]]);
    // n2's label moves to l1: bob still reads no label; alice gets nothing new either (l1 is held).
    let frames = live.commit(json!([update("notes", "n2", json!({"label": "l1"}))])).await;
    assert_eq!(summaries(&frames), vec![vec!["root update n2", "commit"]; 2]);
    let frames = live.commit(json!([insert("members", json!({"id": "m2", "project": "p2", "user": "bob"}))])).await;
    assert_eq!(summaries(&frames), [vec!["commit"], vec!["tasks_via_note insert t2", "commit"]]);
    let frames = live.commit(json!([delete("members", "m1")])).await;
    assert_eq!(
        summaries(&frames),
        [vec!["tasks_via_note delete t1", "tasks_via_note delete t3", "label delete l1", "commit"], vec!["commit"]]
    );
}

/// Source 6: `setNull` and a cascade inside one commit.
#[tokio::test]
async fn set_null_and_cascades_inside_one_commit() {
    let mut rows = live_rows();
    rows.as_array_mut()
        .unwrap()
        .extend([live_comment("c1", "n1", Some("bob"), "alice", false), live_comment("c2", "n2", Some("alice"), "alice", false)]);
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, rows).await;
    let paths = ["author", "comments_via_note", "comments_via_note.author"];
    live.watch(alice(), &paths, json!({})).await;
    // Deleting the author bob sets `n2.author` and `c1.author` to null.
    let frames = live.commit(json!([delete("authors", "bob")])).await;
    assert_eq!(
        summary(&frames[0]),
        ["comments_via_note.author delete bob", "comments_via_note update c1", "author delete bob", "root update n2", "commit"]
    );
    // Deleting n1 deletes c1 by the cascade: one delete of it.
    let frames = live.commit(json!([delete("notes", "n1")])).await;
    assert_eq!(summary(&frames[0]), ["comments_via_note delete c1", "author delete alice", "root delete n1", "commit"]);
}

/// Source 7: one commit changes three levels: a parent's link, the new target's own row, and a new child
/// whose link names a target. The frames come deepest node first, then the root.
#[tokio::test]
async fn one_commit_that_changes_several_levels_sends_the_deepest_node_first() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().push(live_comment("c1", "n1", Some("alice"), "alice", false));
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, rows).await;
    live.watch(alice(), &["author", "comments_via_note", "comments_via_note.author"], json!({})).await;
    let frames = live
        .commit(json!([
            update("notes", "n1", json!({"author": "bob"})),
            update("authors", "bob", json!({"name": "Bob B."})),
            live_comment("c5", "n1", Some("bob"), "alice", false),
        ]))
        .await;
    assert_eq!(
        summary(&frames[0]),
        [
            "comments_via_note.author insert bob",
            "comments_via_note insert c5",
            "author delete alice",
            "author update bob",
            "root update n1",
            "commit"
        ]
    );
    assert_eq!(live.watchers[0].model.nodes["comments_via_note.author"].rows[&test_id("bob")]["name"], "Bob B.");
}

/// The frames of a commit that a subscription with `expand` sends (its nodes, then its own rows) come before the
/// frames of every plain subscription of the connection. A client files each frame at once into a store that all
/// its live queries read; when a plain subscription of the same collection sent the new parent row first, a join
/// would ask for the row that it points to before the expansion held it, and open a subscription of its own
/// (found by the example's browser test: a plain window of the notes beside the list with `expand`).
#[tokio::test]
async fn a_subscription_with_expand_sends_the_frames_of_a_commit_before_the_plain_subscriptions_of_the_connection() {
    let live = Live::start(MAX_BACK_RELATION_ROWS, live_rows()).await;
    let mut client = Client::connect(live.server.port, &test_id("alice")).await;
    // "a" sorts before "z": the plain subscription is handled first.
    assert_eq!(sub_of(&mut client, "a", NOTES, json!({})).await["t"], "snapshot");
    assert_eq!(sub(&mut client, "z", json!(["author"])).await["t"], "snapshot");
    let seq =
        write(&live.server, &alice(), json!([author("dave", "Dave", "alice", false), live_note("n9", "d", "alice", false, Some("dave"))]))
            .unwrap();
    let frames = frames_until_commit(&mut client, seq).await;
    let order: Vec<String> = frames
        .iter()
        .map(|frame| format!("{} {}", frame["sub"].as_str().unwrap_or("-"), summary(std::slice::from_ref(frame))[0]))
        .collect();
    assert_eq!(order, ["z author insert dave", "z root insert n9", "a root insert n9", "- commit"]);
}

/// Source 8: a row held by two nodes leaves each node on its own.
#[tokio::test]
async fn a_row_in_two_nodes_leaves_each_node_with_its_own_last_reference() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().push(live_comment("c1", "n1", Some("alice"), "alice", false));
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, rows).await;
    live.watch(alice(), &["author", "comments_via_note.author"], json!({})).await;
    let frames = live.commit(json!([update("notes", "n1", json!({"author": null}))])).await;
    assert_eq!(summary(&frames[0]), ["author delete alice", "root update n1", "commit"]);
    assert!(live.watchers[0].model.nodes["comments_via_note.author"].rows.contains_key(&test_id("alice")));
    let frames = live.commit(json!([delete("comments", "c1")])).await;
    assert_eq!(summary(&frames[0]), ["comments_via_note.author delete alice", "comments_via_note delete c1", "commit"]);
}

/// Source 9: depth 3, self-relations (forward and back), and a path back, forward, back.
#[tokio::test]
async fn depth_3_and_self_relations_stay_live() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().extend([
        update("notes", "n2", json!({"parent": "n1"})),
        update("notes", "n3", json!({"parent": "n2"})),
        live_note("n4", "d", "bob", false, Some("alice")),
        update("notes", "n4", json!({"parent": "n3"})),
        live_comment("c1", "n4", Some("bob"), "bob", false),
    ]);
    let mut live = Live::start(2, rows).await;
    let paths = ["parent.parent.parent", "notes_via_parent.notes_via_parent", "comments_via_note.author.notes_via_author"];
    live.watch(alice(), &paths, json!({})).await;
    live.watch(bob(), &paths, json!({})).await;
    live.commit(json!([update("notes", "n3", json!({"parent": null}))])).await;
    live.commit(json!([update("notes", "n3", json!({"parent": "n1", "private": false}))])).await;
    live.commit(json!([live_note("n5", "e", "bob", false, Some("bob")), update("notes", "n5", json!({"parent": "n1"}))])).await;
    live.commit(json!([update("notes", "n2", json!({"author": "alice"})), live_comment("c2", "n1", Some("alice"), "alice", false)])).await;
    live.commit(json!([delete("notes", "n1")])).await;
    live.commit(json!([delete("authors", "alice")])).await;
}

/// A dependent root whose dependency changes is read in full: the rows that enter it bring their nodes, to
/// depth 2.
#[tokio::test]
async fn rows_that_enter_a_dependent_root_bring_their_nodes() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().extend([
        insert("tasks", json!({"id": "t1", "note": "n1", "project": "p1"})),
        insert("tasks", json!({"id": "t2", "note": "n2", "project": "p2"})),
        live_comment("c1", "n1", None, "alice", false),
    ]);
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, rows).await;
    live.watch_of(alice(), "notes/tasks", &["note", "note.comments_via_note", "note.author"], json!({})).await;
    let frames = live.commit(json!([insert("members", json!({"id": "m1", "project": "p1", "user": "alice"}))])).await;
    assert_eq!(
        summary(&frames[0]),
        ["note.author insert alice", "note.comments_via_note insert c1", "note insert n1", "root insert t1", "commit"]
    );
    let frames = live
        .commit(json!([
            insert("members", json!({"id": "m2", "project": "p2", "user": "alice"})),
            update("authors", "bob", json!({"name": "B"}))
        ]))
        .await;
    assert_eq!(summary(&frames[0]), ["note.author insert bob", "note insert n2", "root insert t2", "commit"]);
}

/// Spec section 6.5, step 3: a full read of a dependent root reads a state after its commit (two commits are
/// made before the connection runs), so the commits up to that state are skipped; every node is read in full
/// in the same step. Without it, the change of a held target in the skipped commit would be lost.
#[tokio::test]
async fn a_full_read_of_the_root_past_its_commit_reads_every_node_in_full() {
    let mut rows = live_rows();
    rows.as_array_mut().unwrap().extend([
        insert("members", json!({"id": "m2", "project": "p2", "user": "alice"})),
        insert("tasks", json!({"id": "t1", "note": "n1", "project": "p1"})),
        insert("tasks", json!({"id": "t2", "note": "n2", "project": "p2"})),
        live_comment("c1", "n1", None, "alice", false),
    ]);
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, rows).await;
    live.watch_of(alice(), "notes/tasks", &["note", "note.comments_via_note", "note.author"], json!({})).await;
    let skipped = live.server.hub.feed_counts().skipped_commits;
    // The test's thread makes both commits before the connection's task runs.
    write(&live.server, &alice(), json!([insert("members", json!({"id": "m1", "project": "p1", "user": "alice"}))])).unwrap();
    let last = write(&live.server, &alice(), json!([update("authors", "bob", json!({"name": "B2"}))])).unwrap();
    let frames = live.frames_until(last).await;
    assert_eq!(
        summary(&frames[0]),
        [
            "note.author insert alice",
            "note.author update bob",
            "note.comments_via_note insert c1",
            "note insert n1",
            "root insert t1",
            "commit",
            "commit"
        ]
    );
    assert_eq!(live.watchers[0].model.nodes["note.author"].rows[&test_id("bob")]["name"], "B2");
    assert_eq!(live.server.hub.feed_counts().skipped_commits, skipped + 1);
}

// ---------------------------------------------------------------------------------------------- the live bounds

/// A forward node whose added key is read by one id query; a change of a held target row of a collection
/// that is not dependent is decided in memory, with no query.
#[tokio::test]
async fn a_held_target_change_runs_no_query_and_an_added_key_runs_one_id_query() {
    let mut live = Live::start(MAX_BACK_RELATION_ROWS, live_rows()).await;
    live.watch(alice(), &["author"], json!({})).await;
    let before = live.server.hub.feed_counts().expand_queries;
    live.commit(json!([update("authors", "alice", json!({"name": "A"}))])).await;
    assert_eq!(live.server.hub.feed_counts().expand_queries, before);
    live.commit(json!([author("dave", "Dave", "alice", false), live_note("n4", "d", "alice", false, Some("dave"))])).await;
    assert_eq!(live.server.hub.feed_counts().expand_queries, before + 1);
}

/// Under a capped parent (cap 2: members c2 and c4 of n1, c6 beyond), a readable child inserted after the last
/// member changes neither the members nor the mark: no query. One inserted before the last member is read again
/// with the children query (one query: it enters, c4 leaves). A delete of the member c2 also reads n1 again.
/// After each commit the client equals a fresh evaluation (`Live::commit`).
#[tokio::test]
async fn an_insert_after_the_last_member_of_a_capped_parent_runs_no_query_and_one_before_it_runs_one() {
    let mut rows = live_rows().as_array().unwrap().clone();
    rows.extend(["c2", "c4", "c6"].map(|id| live_comment(id, "n1", None, "alice", false)));
    let mut live = Live::start(2, Value::Array(rows)).await;
    live.watch(alice(), &["comments_via_note"], json!({})).await;
    assert_eq!(live.watchers[0].model.nodes["comments_via_note"].capped, [test_id("n1")].into());
    let queries = |live: &Live| live.server.hub.feed_counts().expand_queries;
    let before = queries(&live);
    let frames = live.commit(json!([live_comment("c9", "n1", None, "alice", false)])).await;
    assert_eq!(summaries(&frames), [["commit"]]);
    assert_eq!(queries(&live), before, "an insert after the last member of a capped parent runs no query");
    let frames = live.commit(json!([live_comment("c3", "n1", None, "alice", false)])).await;
    assert_eq!(summaries(&frames), [["comments_via_note insert c3", "comments_via_note delete c4", "commit"]]);
    assert_eq!(queries(&live), before + 1, "an insert before the last member runs one children query");
    live.commit(json!([delete("comments", "c2")])).await;
    assert_eq!(queries(&live), before + 2, "a delete of a member reads the capped parent again");
}

/// Under a capped parent (cap 2: members c2 and c4 of n1; c3 hidden from alice; c6 and c8 beyond), an update of a
/// readable child after the last member that keeps its link and its readability changes neither the members nor
/// the mark: no query. An update that changes readability, one that changes the link, and an update of a child
/// before the last member read the parent again. After each commit the client equals a fresh evaluation.
#[tokio::test]
async fn an_update_after_the_last_member_of_a_capped_parent_runs_no_query_unless_it_changes_the_link_or_readability() {
    let mut rows = live_rows().as_array().unwrap().clone();
    rows.extend(["c2", "c4", "c8"].map(|id| live_comment(id, "n1", None, "alice", false)));
    rows.push(live_comment("c3", "n1", None, "bob", true));
    rows.push(live_comment("c6", "n1", None, "bob", false));
    let mut live = Live::start(2, Value::Array(rows)).await;
    live.watch(alice(), &["comments_via_note"], json!({})).await;
    assert_eq!(live.watchers[0].model.nodes["comments_via_note"].capped, [test_id("n1")].into());
    let queries = |live: &Live| live.server.hub.feed_counts().expand_queries;
    let before = queries(&live);
    let frames = live.commit(json!([update("comments", "c8", json!({"author": "alice"}))])).await;
    assert_eq!(summaries(&frames), [["commit"]]);
    assert_eq!(queries(&live), before, "an update after the last member that keeps its link and readability runs no query");
    live.commit(json!([update("comments", "c6", json!({"private": true}))])).await;
    assert_eq!(queries(&live), before + 1, "an update that changes readability reads the parent again");
    let frames = live.commit(json!([update("comments", "c8", json!({"note": "n2"}))])).await;
    assert_eq!(queries(&live), before + 2, "an update that changes the link reads the parent again");
    assert!(summary(&frames[0]).contains(&"cap comments_via_note n1 false".to_string()), "{:?}", summaries(&frames));
    live.commit(json!([live_comment("c9", "n1", None, "alice", false)])).await;
    let before = queries(&live);
    live.commit(json!([update("comments", "c3", json!({"author": "bob"}))])).await;
    assert_eq!(queries(&live), before + 1, "an update of a child before the last member reads the parent again");
}

/// Under a capped parent (cap 2: members c2 and c4 of n1; c6 and c8 beyond), a delete of a readable child after
/// the last member cannot change the members: one count query asks whether a readable child after the last member
/// is left. With one left, no frame; with none left, `cap` false. A delete of a member reads the parent again.
#[tokio::test]
async fn a_delete_after_the_last_member_of_a_capped_parent_runs_one_count_query_and_clears_the_mark_when_none_is_left() {
    let mut rows = live_rows().as_array().unwrap().clone();
    rows.extend(["c2", "c4", "c6", "c8"].map(|id| live_comment(id, "n1", None, "alice", false)));
    let mut live = Live::start(2, Value::Array(rows)).await;
    live.watch(alice(), &["comments_via_note"], json!({})).await;
    let queries = |live: &Live| {
        let counts = live.server.hub.feed_counts();
        (counts.expand_queries, counts.expand_count_queries)
    };
    let (before, counts) = queries(&live);
    let frames = live.commit(json!([delete("comments", "c6")])).await;
    assert_eq!(summaries(&frames), [["commit"]]);
    assert_eq!(queries(&live), (before + 1, counts + 1), "one count query and no children query");
    let frames = live.commit(json!([delete("comments", "c8")])).await;
    assert_eq!(summaries(&frames), [["cap comments_via_note n1 false", "commit"]]);
    assert_eq!(queries(&live), (before + 2, counts + 2), "one count query and no children query");
    assert!(live.watchers[0].model.nodes["comments_via_note"].capped.is_empty());
    live.commit(json!([live_comment("c9", "n1", None, "alice", false)])).await;
    let (before, counts) = queries(&live);
    live.commit(json!([delete("comments", "c2")])).await;
    assert_eq!(queries(&live), (before + 1, counts), "a delete of a member reads the parent again");
}

/// Under a capped parent (cap 2: members c2 and c4 of n1; c6 hidden from alice; c8 beyond), a delete of the hidden
/// child after the last member changes nothing (a child that the user may not read never counted): no query.
#[tokio::test]
async fn a_delete_of_a_hidden_child_after_the_last_member_of_a_capped_parent_runs_no_query() {
    let mut rows = live_rows().as_array().unwrap().clone();
    rows.extend(["c2", "c4", "c8"].map(|id| live_comment(id, "n1", None, "alice", false)));
    rows.push(live_comment("c6", "n1", None, "bob", true));
    let mut live = Live::start(2, Value::Array(rows)).await;
    live.watch(alice(), &["comments_via_note"], json!({})).await;
    assert_eq!(live.watchers[0].model.nodes["comments_via_note"].capped, [test_id("n1")].into());
    let queries = |live: &Live| {
        let counts = live.server.hub.feed_counts();
        (counts.expand_queries, counts.expand_count_queries)
    };
    let before = queries(&live);
    let frames = live.commit(json!([delete("comments", "c6")])).await;
    assert_eq!(summaries(&frames), [["commit"]]);
    assert_eq!(queries(&live), before, "a delete of a hidden child after the last member runs no query");
}

/// A live node that passes `MAX_SNAPSHOT_ROWS` members ends the subscription with `too_many_rows` and its id;
/// nothing more comes for it.
#[tokio::test]
async fn a_live_node_past_max_snapshot_rows_ends_the_subscription() {
    let mut rows = vec![live_note("n1", "a", "alice", false, None)];
    rows.extend((0..MAX_SNAPSHOT_ROWS).map(|index| live_comment(&format!("c{index:05}"), "n1", None, "alice", false)));
    let mut live = Live::start(2 * MAX_SNAPSHOT_ROWS, Value::Array(rows)).await;
    live.watch(alice(), &["comments_via_note"], json!({})).await;
    let seq = write(&live.server, &alice(), json!([live_comment("c99999", "n1", None, "alice", false)])).unwrap();
    let frames = frames_until_commit(&mut live.watchers[0].client, seq).await;
    assert_eq!(
        frames,
        [
            json!({"t": "error", "code": "too_many_rows", "message": "the result has more than 10000 rows; a filter or a limit must narrow it", "id": "s"}),
            json!({"t": "commit", "seq": seq}),
        ]
    );
    let seq = write(&live.server, &alice(), json!([update("notes", "n1", json!({"title": "b"}))])).unwrap();
    assert_eq!(frames_until_commit(&mut live.watchers[0].client, seq).await, [json!({"t": "commit", "seq": seq})]);
}

/// The rows of a live expansion count against `MAX_CONNECTION_ROWS` as they grow: the subscription whose
/// growth passes the limit ends with `too_many_rows` and frees its rows, and the others go on.
#[tokio::test]
async fn a_live_expansion_that_takes_the_connection_past_its_rows_ends() {
    let config = HubConfig { limits: Limits { rate_burst: 1000, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(LIVE, no_hooks(), config).await;
    let mut ops = Vec::new();
    for index in 0..5000 {
        ops.push(author(&format!("a{index:04}"), "n", "alice", false));
        ops.push(live_note(&format!("n{index:04}"), "t", "alice", false, Some(&format!("a{index:04}"))));
    }
    write(&server, &alice(), Value::Array(ops)).unwrap();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for index in 0..10 {
        let snapshot = sub_of(&mut client, &format!("e{index}"), NOTES, json!({"expand": ["author"]})).await;
        assert_eq!(snapshot["t"], "snapshot", "{}", snapshot["t"]);
    }
    // 100 000 rows: one more note with its own author grows each subscription by 2.
    let seq = write(&server, &alice(), json!([author("z", "n", "alice", false), live_note("nz", "t", "alice", false, Some("z"))])).unwrap();
    let frames = frames_until_commit(&mut client, seq).await;
    let message = "the subscriptions of a connection hold at most 100000 snapshot rows; send unsub for one first";
    let errors: Vec<&Value> = frames.iter().filter(|frame| frame["t"] == "error").collect();
    assert_eq!(errors, [&json!({"t": "error", "code": "too_many_rows", "message": message, "id": "e0"})]);
    let others: Vec<String> =
        frames.iter().filter(|frame| frame["t"] == "change").map(|frame| frame["sub"].as_str().unwrap().to_string()).collect();
    assert_eq!(others.len(), 18, "{others:?}");
    assert!(!others.contains(&"e0".to_string()));
}

/// A storage failure of a query of the live expansion closes the connection with no frame of that commit,
/// as a failure of the change feed does. The target table is renamed away, and a commit that adds a key is
/// given to the hub by hand.
#[tokio::test]
async fn a_storage_failure_of_a_live_expansion_closes_the_connection() {
    use ferrobase_data::{Change, CollectionName, Commit, OldRow, Value as Data};
    use std::{collections::BTreeMap, sync::Arc};

    let mut live = Live::start(MAX_BACK_RELATION_ROWS, live_rows()).await;
    live.watch(alice(), &["author"], json!({})).await;
    live.server.database.with_writer(|conn| conn.execute_batch("ALTER TABLE notes_authors RENAME TO notes_gone")).unwrap().unwrap();
    let text = |value: &str| Data::Text(value.into());
    let row = BTreeMap::from([
        ("id".to_string(), text("n9")),
        ("title".to_string(), text("z")),
        ("owner".to_string(), text("alice")),
        ("private".to_string(), Data::Bool(false)),
        ("author".to_string(), text("someone")),
        ("parent".to_string(), Data::Null),
        ("label".to_string(), Data::Null),
        ("_version".to_string(), Data::Int(1)),
    ]);
    let seq = live.server.database.seq().unwrap() + 1;
    let change = Change { collection: CollectionName::parse(NOTES).unwrap(), old: OldRow::Absent, new: Some(row) };
    live.server.hub.on_commit()(Arc::new(Commit { seq, changes: vec![change] }));
    assert_eq!(live.watchers[0].client.read_until_closed().await, 0, "no frame of the commit");
}
