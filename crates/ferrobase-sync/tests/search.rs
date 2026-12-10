//! A `sub` with `search` (protocol 6; 1d spec, sections 8, 10 and 15), over a real WebSocket: the wire form, each refusal,
//! the limits, the live feed of a search subscription, and the budget of a search.
//!
//! The tests run on tokio's current-thread runtime. `TestServer::write_as` blocks that thread until the commit; each test
//! then reads the frames up to the `commit` of the write.
use ferrobase_data::{Hooks, HooksFactory, NoHooks, User};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    test_support::{Client, TestServer, start, start_with_config, test_id},
};
use serde_json::{Value, json};

/// `notes` has a search index of `words` on `title` and `body` and the read rule `private = false OR owner = user.id`; only
/// the owner reads `secret`. `plain` has no search. `tasks` is dependent (a user reads the tasks of the projects that a
/// `members` row of the user names) and has a search index on `title`. `grams` has a search index of `trigram`.
const SCHEMA: &str = r#"{
    "formatVersion": 5,
    "collections": {
        "projects": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": {} }
        },
        "members": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": null, "delete": {} }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "body": { "type": "text", "required": false },
                "archived": { "type": "bool", "required": true },
                "private": { "type": "bool", "required": true },
                "rank": { "type": "int", "required": true },
                "owner": { "type": "text", "required": true },
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {},
                "update": {},
                "delete": {}
            },
            "search": { "fields": ["title", "body"], "analyzer": "words", "prefixIndex": true }
        },
        "plain": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "tasks": {
            "fields": {
                "title": { "type": "text", "required": true },
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true }
            },
            "indexes": [{ "fields": ["project"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {},
                "update": {},
                "delete": {}
            },
            "search": { "fields": ["title"], "analyzer": "words", "prefixIndex": false }
        },
        "grams": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} },
            "search": { "fields": ["title"], "analyzer": "trigram", "prefixIndex": false }
        }
    }
}"#;

const NOTES: &str = "notes/notes";
const TASKS: &str = "notes/tasks";

/// The search text of the refusal tests: no error message may hold it.
const TEXT: &str = "secretword";

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn bob() -> User {
    User { id: test_id("bob").into(), role: "member".into() }
}

/// A server with the projects `p1` and `p2`.
async fn serve() -> TestServer {
    with_projects(start(SCHEMA, no_hooks()).await)
}

/// A server with `limits` and the projects `p1` and `p2`.
async fn serve_with(limits: Limits) -> TestServer {
    with_projects(start_with_config(SCHEMA, no_hooks(), HubConfig { limits, ..HubConfig::default() }).await)
}

fn with_projects(server: TestServer) -> TestServer {
    let projects = ["p1", "p2"].map(|id| json!({"op": "insert", "collection": "notes/projects", "row": {"id": test_id(id), "name": null}}));
    commit(&server, &bob(), json!(projects));
    server
}

/// Commits `ops` as `user`; panics when the write fails.
fn commit(server: &TestServer, user: &User, ops: Value) -> u64 {
    server.write_as(user, ops).unwrap_or_else(|failure| panic!("the write failed: {failure}"))
}

/// A note of bob in `p1`: public, not archived, rank 0, no body.
fn note(id: &str, title: &str) -> Value {
    json!({"op": "insert", "collection": NOTES, "row": {
        "id": test_id(id), "title": title, "body": null, "archived": false, "private": false, "rank": 0,
        "owner": test_id("bob"), "project": test_id("p1"), "secret": "s0"
    }})
}

/// `note` with other values: `fields` replaces the values of its keys.
fn note_with(id: &str, title: &str, fields: &Value) -> Value {
    let mut op = note(id, title);
    for (key, value) in fields.as_object().expect("an object") {
        op["row"][key] = value.clone();
    }
    op
}

fn task(id: &str, title: &str, project: &str) -> Value {
    json!({"op": "insert", "collection": TASKS, "row": {"id": test_id(id), "title": title, "project": test_id(project)}})
}

fn member(id: &str, project: &str, user: &str) -> Value {
    json!({"op": "insert", "collection": "notes/members", "row": {"id": test_id(id), "project": test_id(project), "user": test_id(user)}})
}

fn update(collection: &str, id: &str, set: Value) -> Value {
    json!([{"op": "update", "collection": collection, "id": test_id(id), "set": set}])
}

fn delete(collection: &str, id: &str) -> Value {
    json!([{"op": "delete", "collection": collection, "id": test_id(id)}])
}

fn id_desc() -> Value {
    json!([{"field": "id", "direction": "desc", "nulls": "last"}])
}

/// A `sub` with `search` on `notes` with no filter, in id order (descending), at most 10 rows.
fn search_sub(id: &str, search: Value) -> Value {
    json!({"t": "sub", "id": id, "collection": NOTES, "where": null, "search": search, "orderBy": id_desc(), "limit": 10})
}

/// Reads the frames up to and with the `commit` of `seq`, and returns them.
async fn until_commit(client: &mut Client, seq: u64) -> Vec<Value> {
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

/// The `change` frames among `frames`, as (event, id) in the order that they came. Each must carry `seq`, and a
/// `delete` names its id only.
fn changes(frames: &[Value], seq: u64) -> Vec<(String, String)> {
    frames
        .iter()
        .filter(|frame| frame["t"] == "change")
        .map(|frame| {
            assert_eq!(frame["seq"], seq, "{frame}");
            let event = frame["event"].as_str().expect("an event").to_string();
            let id = if event == "delete" {
                assert!(frame.get("row").is_none(), "{frame}");
                &frame["id"]
            } else {
                &frame["row"]["id"]
            };
            (event, id.as_str().expect("an id").to_string())
        })
        .collect()
}

fn change(event: &str, id: &str) -> (String, String) {
    (event.to_string(), test_id(id))
}

/// The ids of the rows of a frame, in order.
fn ids(rows: &Value) -> Vec<String> {
    rows.as_array().expect("rows").iter().map(|row| row["id"].as_str().expect("an id").to_string()).collect()
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| test_id(name)).collect()
}

/// The strings of a snippet list.
fn snippet(value: &Value) -> Vec<String> {
    value.as_array().expect("a snippet is a list").iter().map(|part| part.as_str().expect("a snippet part is text").to_string()).collect()
}

// ---------------------------------------------------------------------------------------------- the wire

#[tokio::test]
async fn the_json_of_the_spec_parses_and_the_snapshot_has_snippets() {
    let server = serve().await;
    let notes: Vec<Value> =
        (0..51).map(|i| note_with(&format!("n{i:03}"), "The quick fox", &json!({"body": "Then the quick brown fox went home"}))).collect();
    commit(&server, &bob(), json!(notes));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    // Section 8.1, as written.
    client
        .send_text(
            r#"{"t":"sub","id":"s7","collection":"notes/notes","where":{"archived":{"_eq":false}},
 "search":{"text":"quick fo","prefix":true,"fields":["title"],"snippets":[{"field":"body","tokens":16}]},
 "orderBy":[{"field":"id","direction":"desc","nulls":"last"}],"limit":50}"#
                .to_string(),
        )
        .await;
    let snapshot = client.answer_of("s7").await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    let mut expected: Vec<String> = (0..51).map(|i| test_id(&format!("n{i:03}"))).collect();
    expected.reverse();
    expected.truncate(50);
    assert_eq!(ids(&snapshot["rows"]), expected);
    assert_eq!(snapshot["until"], json!({"value": expected[49]}));
    assert!(snapshot.get("ignored").is_none(), "{snapshot}");
    for row in snapshot["rows"].as_array().unwrap() {
        // `fields` leaves `body` out of the match, so its snippet has no hit: one part of plain text.
        assert_eq!(snippet(&row["_snippets"]["body"]).concat(), "Then the quick brown fox went home", "{row}");
        assert!(row.get("secret").is_none(), "only the owner reads secret: {row}");
    }
}

#[tokio::test]
async fn a_hello_with_protocol_5_is_refused_with_min_6_and_max_6() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 5, "userId": test_id("alice")})).await;
    let error = client.next().await;
    assert_eq!(error["code"], "unsupported_protocol", "{error}");
    assert_eq!(error["supported"], json!({"min": 6, "max": 6}), "{error}");
    assert_eq!(client.close_code().await, Some(ferrobase_sync::server::CLOSE_UNSUPPORTED_PROTOCOL));
}

#[tokio::test]
async fn ready_names_protocol_6() {
    let server = serve().await;
    let (_client, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    assert_eq!(ready["protocol"], 6, "{ready}");
}

// ---------------------------------------------------------------------------------------------- invalid_search

/// Sends `sub` (with the id `s1`) and asserts that the answer is `invalid_search` with the id and with no search text in its
/// message; returns the message after its prefix `invalid search: `.
async fn invalid_search(sub: Value) -> String {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(sub).await;
    let error = client.answer_of("s1").await;
    assert_eq!(
        (error["t"].as_str(), error["code"].as_str(), error["id"].as_str()),
        (Some("error"), Some("invalid_search"), Some("s1")),
        "{error}"
    );
    let message = error["message"].as_str().expect("a message");
    assert!(!message.contains(TEXT), "{message}");
    message.strip_prefix("invalid search: ").unwrap_or_else(|| panic!("{message}")).to_string()
}

/// `search_sub("s1", ..)` with `key` set to `value`, or removed for `Value::Null`.
fn changed_sub(search: Value, key: &str, value: Value) -> Value {
    let mut sub = search_sub("s1", search);
    let object = sub.as_object_mut().unwrap();
    if value.is_null() {
        object.remove(key);
    } else {
        object.insert(key.to_string(), value);
    }
    sub
}

#[tokio::test]
async fn a_search_of_a_collection_with_no_index_is_invalid_search() {
    let mut sub = search_sub("s1", json!({"text": TEXT}));
    sub["collection"] = json!("notes/plain");
    assert_eq!(invalid_search(sub).await, r#"the collection "notes/plain" has no search index"#);
}

#[tokio::test]
async fn a_search_with_keys_is_invalid_search() {
    let sub = json!({"t": "sub", "id": "s1", "collection": NOTES, "keys": {"field": "owner", "values": [test_id("bob")]}, "search": {"text": TEXT}});
    assert_eq!(invalid_search(sub).await, "a sub with search has no keys");
}

#[tokio::test]
async fn a_search_with_expand_is_invalid_search() {
    let sub = changed_sub(json!({"text": TEXT}), "expand", json!(["project"]));
    assert_eq!(invalid_search(sub).await, "a sub with search has no expand");
}

#[tokio::test]
async fn a_search_with_until_is_invalid_search() {
    let mut sub = changed_sub(json!({"text": TEXT}), "limit", Value::Null);
    sub["until"] = json!({"value": test_id("n1")});
    assert_eq!(invalid_search(sub).await, "a sub with search has no until");
}

#[tokio::test]
async fn a_search_with_no_order_by_is_invalid_search() {
    let sub = changed_sub(json!({"text": TEXT}), "orderBy", Value::Null);
    assert_eq!(invalid_search(sub).await, "a sub with search needs orderBy and limit");
}

#[tokio::test]
async fn a_search_with_no_limit_is_invalid_search() {
    let sub = changed_sub(json!({"text": TEXT}), "limit", Value::Null);
    assert_eq!(invalid_search(sub).await, "a sub with search needs orderBy and limit");
}

#[tokio::test]
async fn a_text_of_257_bytes_is_invalid_search() {
    let text = format!("{TEXT}{}", "x".repeat(257 - TEXT.len()));
    assert_eq!(text.len(), 257);
    assert_eq!(invalid_search(search_sub("s1", json!({"text": text}))).await, "the search text is longer than 256 bytes");
}

#[tokio::test]
async fn a_text_with_a_nul_is_invalid_search() {
    let text = format!("{TEXT}\u{0}");
    assert_eq!(invalid_search(search_sub("s1", json!({"text": text}))).await, "the search text holds a NUL character");
}

#[tokio::test]
async fn a_text_of_17_pieces_is_invalid_search() {
    let text = vec![TEXT; 17].join(" ");
    assert_eq!(invalid_search(search_sub("s1", json!({"text": text}))).await, "the search text has more than 16 terms");
}

#[tokio::test]
async fn a_field_that_is_not_in_the_index_is_invalid_search() {
    let message = invalid_search(search_sub("s1", json!({"text": TEXT, "fields": ["archived"]}))).await;
    assert_eq!(message, r#""archived" is not a field of the search index"#);
}

#[tokio::test]
async fn a_field_given_two_times_is_invalid_search() {
    let message = invalid_search(search_sub("s1", json!({"text": TEXT, "fields": ["title", "title"]}))).await;
    assert_eq!(message, r#"the field "title" is given more than once"#);
}

#[tokio::test]
async fn an_empty_list_of_fields_is_invalid_search() {
    let message = invalid_search(search_sub("s1", json!({"text": TEXT, "fields": []}))).await;
    assert_eq!(message, "fields cannot be empty; leave the key out to search every field of the index");
}

#[tokio::test]
async fn three_snippets_are_invalid_search() {
    let snippets = json!([{"field": "title", "tokens": 4}, {"field": "body", "tokens": 4}, {"field": "title", "tokens": 8}]);
    let message = invalid_search(search_sub("s1", json!({"text": TEXT, "snippets": snippets}))).await;
    assert_eq!(message, "a search has at most 2 snippets");
}

#[tokio::test]
async fn a_snippet_of_a_field_that_is_not_in_the_index_is_invalid_search() {
    let message = invalid_search(search_sub("s1", json!({"text": TEXT, "snippets": [{"field": "secret", "tokens": 4}]}))).await;
    assert_eq!(message, r#""secret" is not a field of the search index"#);
}

#[tokio::test]
async fn a_snippet_of_0_or_65_tokens_is_invalid_search() {
    for tokens in [0, 65] {
        let message = invalid_search(search_sub("s1", json!({"text": TEXT, "snippets": [{"field": "body", "tokens": tokens}]}))).await;
        assert_eq!(message, format!(r#"the snippet of "body" asks for {tokens} tokens; the range is 1 to 64"#));
    }
}

#[tokio::test]
async fn an_unknown_key_of_search_and_a_null_are_invalid_message() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut null_fields = search_sub("s3", json!({"text": "a"}));
    null_fields["search"]["fields"] = Value::Null;
    for sub in [search_sub("s1", json!({"text": "a", "rank": true})), search_sub("s2", Value::Null), null_fields] {
        let id = sub["id"].as_str().unwrap().to_string();
        client.send(sub).await;
        let error = client.answer_of(&id).await;
        assert_eq!((error["t"].as_str(), error["code"].as_str()), (Some("error"), Some("invalid_message")), "{error}");
    }
}

#[tokio::test]
async fn limit_1001_is_invalid_order() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let error = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 1001).await;
    assert_eq!((error["code"].as_str(), error["id"].as_str()), (Some("invalid_order"), Some("s1")), "{error}");
}

#[tokio::test]
async fn a_bad_filter_beside_a_search_is_invalid_expression() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let error = client.sub_search("s1", NOTES, json!({"title": {"_like": "fox"}}), json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!((error["code"].as_str(), error["id"].as_str()), (Some("invalid_expression"), Some("s1")), "{error}");
}

// ---------------------------------------------------------------------------------------------- the limits

#[tokio::test]
async fn the_ninth_search_is_too_many_subscriptions_and_unsub_frees_a_place() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for n in 1..=8 {
        let answer = client.sub_search(&format!("s{n}"), NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
        assert_eq!(answer["t"], "snapshot", "{answer}");
    }
    let refused = client.sub_search("s9", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!((refused["code"].as_str(), refused["id"].as_str()), (Some("too_many_subscriptions"), Some("s9")), "{refused}");
    assert_eq!(refused["message"], "a connection holds at most 8 subscriptions with search; send unsub for one first");
    // A subscription with no search takes another place.
    client.send(json!({"t": "sub", "id": "p1", "collection": NOTES, "where": null})).await;
    assert_eq!(client.answer_of("p1").await["t"], "snapshot");
    client.send(json!({"t": "unsub", "id": "s1"})).await;
    let answer = client.sub_search("s9", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
}

#[tokio::test]
async fn a_search_counts_in_max_subscriptions() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for n in 0..99 {
        let id = format!("p{n}");
        client.send(json!({"t": "sub", "id": id, "collection": NOTES, "where": null})).await;
        assert_eq!(client.answer_of(&id).await["t"], "snapshot");
    }
    let answer = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    client.send(json!({"t": "sub", "id": "p99", "collection": NOTES, "where": null})).await;
    let refused = client.answer_of("p99").await;
    assert_eq!(refused["code"], "too_many_subscriptions", "{refused}");
    assert_eq!(refused["message"], "a connection holds at most 100 subscriptions; send unsub for one first");
    client.send(json!({"t": "unsub", "id": "s1"})).await;
    client.send(json!({"t": "sub", "id": "p99", "collection": NOTES, "where": null})).await;
    assert_eq!(client.answer_of("p99").await["t"], "snapshot");
}

// ---------------------------------------------------------------------------------------------- the live feed

#[tokio::test]
async fn a_row_enters_when_its_text_starts_to_match_and_leaves_when_it_stops() {
    let server = serve().await;
    commit(&server, &bob(), json!([note("n1", "slow dog")]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");
    let seq = commit(&server, &bob(), update(NOTES, "n1", json!({"title": "quick fox"})));
    let frames = until_commit(&mut client, seq).await;
    assert_eq!(changes(&frames, seq), [change("insert", "n1")]);
    let row = frames.iter().find(|frame| frame["t"] == "change").map(|frame| frame["row"].clone()).unwrap();
    assert_eq!(row["title"], "quick fox", "{row}");
    let seq = commit(&server, &bob(), update(NOTES, "n1", json!({"title": "slow dog"})));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("delete", "n1")]);
}

#[tokio::test]
async fn a_change_of_a_filter_field_and_of_a_rule_field_moves_the_row() {
    let server = serve().await;
    commit(&server, &bob(), json!([note("n1", "fox")]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let filter = json!({"archived": {"_eq": false}});
    let snapshot = client.sub_search("s1", NOTES, filter, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(ids(&snapshot["rows"]), names(&["n1"]));
    for (set, event) in [
        (json!({"archived": true}), "delete"),
        (json!({"archived": false}), "insert"),
        (json!({"private": true}), "delete"),
        (json!({"private": false}), "insert"),
    ] {
        let seq = commit(&server, &bob(), update(NOTES, "n1", set.clone()));
        assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change(event, "n1")], "{set}");
    }
}

#[tokio::test]
async fn a_change_of_the_text_gives_an_update_with_the_new_snippet() {
    let server = serve().await;
    commit(&server, &bob(), json!([note_with("n1", "fox", &json!({"body": "the fox runs"}))]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let search = json!({"text": "fox", "snippets": [{"field": "body", "tokens": 8}]});
    let snapshot = client.sub_search("s1", NOTES, Value::Null, search, id_desc(), 10).await;
    assert_eq!(snippet(&snapshot["rows"][0]["_snippets"]["body"]), ["the ", "fox", " runs"], "{snapshot}");
    let seq = commit(&server, &bob(), update(NOTES, "n1", json!({"body": "a fox sleeps now"})));
    let frames = until_commit(&mut client, seq).await;
    assert_eq!(changes(&frames, seq), [change("update", "n1")]);
    let row = frames.iter().find(|frame| frame["t"] == "change").map(|frame| frame["row"].clone()).unwrap();
    assert_eq!(snippet(&row["_snippets"]["body"]), ["a ", "fox", " sleeps now"], "{row}");
}

#[tokio::test]
async fn a_change_of_a_field_that_the_user_cannot_see_gives_no_frame() {
    let server = serve().await;
    commit(&server, &bob(), json!([note("n1", "fox")]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(ids(&snapshot["rows"]), names(&["n1"]));
    // Only bob reads `secret`: the row that alice holds does not change.
    let seq = commit(&server, &bob(), update(NOTES, "n1", json!({"secret": "s1"})));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), []);
    client.expect_nothing_before_pong().await;
    // The subscription is live: a change that alice sees comes.
    let seq = commit(&server, &bob(), update(NOTES, "n1", json!({"title": "fox two"})));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("update", "n1")]);
}

#[tokio::test]
async fn a_row_that_moves_across_the_end_of_the_window_leaves_and_enters() {
    let server = serve().await;
    let notes: Vec<Value> = (1..=3).map(|rank| note_with(&format!("n{rank}"), "fox", &json!({"rank": rank}))).collect();
    commit(&server, &bob(), json!(notes));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let order = json!([{"field": "rank", "direction": "asc", "nulls": "last"}]);
    let snapshot = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), order, 2).await;
    assert_eq!(ids(&snapshot["rows"]), names(&["n1", "n2"]));
    assert_eq!(snapshot["until"], json!({"value": 2}));
    for (id, rank, event) in [("n1", 5, "delete"), ("n3", 2, "insert"), ("n1", 0, "insert")] {
        let seq = commit(&server, &bob(), update(NOTES, id, json!({"rank": rank})));
        assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change(event, id)], "{id} to rank {rank}");
    }
}

#[tokio::test]
async fn a_delete_and_a_cascade_remove_the_row() {
    let server = serve().await;
    commit(&server, &bob(), json!([note("n1", "fox"), note_with("n2", "fox", &json!({"project": test_id("p2")}))]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(ids(&snapshot["rows"]), names(&["n2", "n1"]));
    let seq = commit(&server, &bob(), delete(NOTES, "n1"));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("delete", "n1")]);
    let seq = commit(&server, &bob(), delete("notes/projects", "p2"));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("delete", "n2")]);
}

#[tokio::test]
async fn a_delete_frame_names_only_an_id_that_the_server_sent() {
    let server = serve().await;
    commit(&server, &bob(), json!([note_with("n1", "fox", &json!({"private": true})), note("n2", "fox")]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(ids(&snapshot["rows"]), names(&["n2"]));
    let seq = commit(&server, &bob(), delete(NOTES, "n1"));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), []);
    client.expect_nothing_before_pong().await;
    let seq = commit(&server, &bob(), delete(NOTES, "n2"));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("delete", "n2")]);
}

#[tokio::test]
async fn a_search_on_a_dependent_collection_follows_a_change_of_its_dependency() {
    let server = serve().await;
    commit(
        &server,
        &bob(),
        json!([task("t1", "fox one", "p1"), task("t2", "fox two", "p1"), task("t3", "dog", "p1"), task("t4", "fox", "p2")]),
    );
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", TASKS, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");
    let seq = commit(&server, &bob(), json!([member("m1", "p1", "alice")]));
    let mut entered = changes(&until_commit(&mut client, seq).await, seq);
    entered.sort();
    assert_eq!(entered, [change("insert", "t1"), change("insert", "t2")]);
}

#[tokio::test]
async fn a_snapshot_names_the_ignored_short_trigram_terms() {
    let server = serve().await;
    commit(&server, &bob(), json!([{"op": "insert", "collection": "notes/grams", "row": {"id": test_id("g1"), "title": "the fox"}}]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let short = client.sub_search("s1", "notes/grams", Value::Null, json!({"text": "fox -ox zz"}), id_desc(), 10).await;
    assert_eq!(ids(&short["rows"]), names(&["g1"]));
    assert_eq!(short["ignored"], json!(["ox", "zz"]), "{short}");
    let long = client.sub_search("s2", "notes/grams", Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(long["t"], "snapshot", "{long}");
    assert!(long.get("ignored").is_none(), "{long}");
    let words = client.sub_search("s3", NOTES, Value::Null, json!({"text": "fox zz"}), id_desc(), 10).await;
    assert_eq!(words["t"], "snapshot", "{words}");
    assert!(words.get("ignored").is_none(), "{words}");
    // A `sub` with no search never has the key.
    client.send(json!({"t": "sub", "id": "s4", "collection": "notes/grams", "where": null})).await;
    let plain = client.answer_of("s4").await;
    assert_eq!(plain["t"], "snapshot", "{plain}");
    assert!(plain.get("ignored").is_none(), "{plain}");
}

#[tokio::test]
async fn a_text_with_no_term_gets_an_empty_snapshot_and_stays_empty() {
    let server = serve().await;
    commit(&server, &bob(), json!([note("n1", "dog")]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", NOTES, Value::Null, json!({"text": "-fox"}), id_desc(), 10).await;
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");
    let seq = commit(&server, &bob(), json!([note("n2", "fox")]));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), []);
    client.expect_nothing_before_pong().await;
}

#[tokio::test]
async fn a_sub_with_search_and_since_on_a_resumed_connection_gets_a_snapshot() {
    let server = serve().await;
    commit(&server, &bob(), json!([note("n1", "fox")]));
    let (mut first, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let snapshot = first.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    let since = snapshot["seq"].clone();
    drop(first);
    let session = ready["session"].as_str().unwrap();
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    // The same `since` gives a delta to a `sub` with no search.
    client.send(json!({"t": "sub", "id": "p1", "collection": NOTES, "where": null, "since": since})).await;
    assert_eq!(client.answer_of("p1").await["t"], "delta");
    let mut sub = search_sub("s1", json!({"text": "fox"}));
    sub["since"] = since;
    client.send(sub).await;
    let answer = client.answer_of("s1").await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    assert_eq!(ids(&answer["rows"]), names(&["n1"]));
}

#[tokio::test]
async fn too_many_rows_ends_a_live_search() {
    let server = serve_with(Limits { queried_rows: 3, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");
    for n in 1..=3 {
        let id = format!("n{n}");
        let seq = commit(&server, &bob(), json!([note(&id, "fox")]));
        assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("insert", &id)]);
    }
    let seq = commit(&server, &bob(), json!([note("n4", "fox")]));
    let frames = until_commit(&mut client, seq).await;
    assert_eq!(changes(&frames, seq), []);
    let error = frames.iter().find(|frame| frame["t"] == "error").expect("an error");
    assert_eq!(
        (error["code"].as_str(), error["id"].as_str(), error["limit"].as_str()),
        (Some("too_many_rows"), Some("s1"), Some("subscription"))
    );
    let seq = commit(&server, &bob(), json!([note("n5", "fox")]));
    assert_eq!(until_commit(&mut client, seq).await, [json!({"t": "commit", "seq": seq})]);
    client.expect_nothing_before_pong().await;
    // A snapshot of more rows than the limit is refused too.
    let refused = client.sub_search("s2", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 10).await;
    assert_eq!((refused["code"].as_str(), refused["limit"].as_str()), (Some("too_many_rows"), Some("subscription")), "{refused}");
}

/// Commits `count` notes of the title `title` as bob, in batches of 500, with ids `<prefix><number>`.
fn many_notes(server: &TestServer, prefix: &str, title: &str, count: usize) {
    let notes: Vec<Value> = (0..count).map(|i| note(&format!("{prefix}{i:05}"), title)).collect();
    for batch in notes.chunks(500) {
        commit(server, &bob(), json!(batch));
    }
}

#[tokio::test]
async fn a_search_over_its_budget_is_too_many_rows_with_limit_search() {
    let server = serve_with(Limits { search_ops: 20_000, ..Limits::default() }).await;
    many_notes(&server, "m", "many", 4000);
    many_notes(&server, "f", "few", 20);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let refused = client.sub_search("s1", NOTES, Value::Null, json!({"text": "many"}), id_desc(), 50).await;
    assert_eq!(
        (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str(), refused["limit"].as_str()),
        (Some("error"), Some("too_many_rows"), Some("s1"), Some("search")),
        "{refused}"
    );
    assert_eq!(refused["message"], "the search reads too many rows; narrow the search");
    let answer = client.sub_search("s2", NOTES, Value::Null, json!({"text": "few"}), id_desc(), 50).await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    assert_eq!(answer["rows"].as_array().map(Vec::len), Some(20));
}

#[tokio::test]
async fn a_live_search_that_passes_its_budget_ends_with_the_error() {
    let server = serve_with(Limits { search_ops: 20_000, ..Limits::default() }).await;
    let mut first: Vec<Value> = vec![member("m1", "p1", "alice")];
    first.extend((0..20).map(|i| task(&format!("a{i:04}"), "many", "p1")));
    commit(&server, &bob(), json!(first));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let snapshot = client.sub_search("s1", TASKS, Value::Null, json!({"text": "many"}), id_desc(), 50).await;
    assert_eq!(snapshot["rows"].as_array().map(Vec::len), Some(20), "{snapshot}");
    // 40 batches of 100 tasks in a project of which alice is not a member: each id query stays under the budget.
    for batch in 0..40 {
        let tasks: Vec<Value> = (0..100).map(|i| task(&format!("b{:04}", batch * 100 + i), "many", "p2")).collect();
        let seq = commit(&server, &bob(), json!(tasks));
        assert_eq!(until_commit(&mut client, seq).await, [json!({"t": "commit", "seq": seq})], "batch {batch}");
    }
    // Alice joins p2: the full query reads the 4020 rows of the word and passes the budget.
    let seq = commit(&server, &bob(), json!([member("m2", "p2", "alice")]));
    let frames = until_commit(&mut client, seq).await;
    assert_eq!(changes(&frames, seq), []);
    let error = frames.iter().find(|frame| frame["t"] == "error").expect("an error");
    assert_eq!(
        (error["code"].as_str(), error["id"].as_str(), error["limit"].as_str()),
        (Some("too_many_rows"), Some("s1"), Some("search")),
        "{error}"
    );
    let seq = commit(&server, &bob(), json!([task("c0001", "many", "p1")]));
    assert_eq!(until_commit(&mut client, seq).await, [json!({"t": "commit", "seq": seq})]);
    client.expect_nothing_before_pong().await;
}
