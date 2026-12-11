//! What a search can show to a user who may not read a row (1d spec sections 8.7, 9 and 15), over a real WebSocket. These
//! tests were security probes of the review of PR group 4: a hidden row in a snapshot, in the live feed, after a change of
//! the rule field and after a reconnect; the marks of a snippet; the order of the errors and the end of one search by its
//! budget; the bit that the budget tells; the refusals of the wire.
//!
//! The tests run on tokio's current-thread runtime. `TestServer::write_as` blocks that thread until the commit; each test
//! then reads the frames up to the `commit` of the write.
use ferrobase_data::{Hooks, HooksFactory, NoHooks, User};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    test_support::{Client, SEARCH_SCHEMA, TestServer, start, start_with_config, test_id},
};
use serde_json::{Value, json};

const NOTES: &str = "notes/notes";
const TASKS: &str = "notes/tasks";

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn bob() -> User {
    User { id: test_id("bob").into(), role: "member".into() }
}

/// A server with the projects `p1` and `p2`.
async fn serve() -> TestServer {
    with_projects(start(SEARCH_SCHEMA, no_hooks()).await)
}

/// A server with `limits` and the projects `p1` and `p2`.
async fn serve_with(limits: Limits) -> TestServer {
    with_projects(start_with_config(SEARCH_SCHEMA, no_hooks(), HubConfig { limits, ..HubConfig::default() }).await)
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

/// A private note of bob: only bob reads it.
fn private_note(id: &str, title: &str) -> Value {
    let mut op = note(id, title);
    op["row"]["private"] = json!(true);
    op
}

fn task(id: &str, title: &str, project: &str) -> Value {
    json!({"op": "insert", "collection": TASKS, "row": {"id": test_id(id), "title": title, "project": test_id(project)}})
}

fn member(id: &str, project: &str, user: &str) -> Value {
    json!({"op": "insert", "collection": "notes/members", "row": {"id": test_id(id), "project": test_id(project), "user": test_id(user)}})
}

fn update(id: &str, set: Value) -> Value {
    json!([{"op": "update", "collection": NOTES, "id": test_id(id), "set": set}])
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

/// Alice's search for `zebra` (with a snippet of the title), on a server with bob's private `h1` and public `v1`.
async fn zebra() -> (TestServer, Client, Value) {
    let server = serve().await;
    commit(&server, &bob(), json!([private_note("h1", "zebra hidden"), note("v1", "zebra visible")]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let search = json!({"text": "zebra", "snippets": [{"field": "title", "tokens": 8}]});
    let snapshot = client.sub_search("s1", NOTES, Value::Null, search, id_desc(), 10).await;
    (server, client, snapshot)
}

#[tokio::test]
async fn a_snapshot_has_no_hidden_row_and_no_hidden_field() {
    let (_server, _client, snapshot) = zebra().await;
    assert_eq!(ids(&snapshot["rows"]), names(&["v1"]), "{snapshot}");
    for row in snapshot["rows"].as_array().unwrap() {
        assert!(row.get("secret").is_none(), "only the owner reads secret: {row}");
    }
}

#[tokio::test]
async fn a_hidden_row_gives_no_live_frame() {
    let (server, mut client, _) = zebra().await;
    // A hidden insert, and a change of the indexed text of a hidden row.
    let seq = commit(&server, &bob(), json!([private_note("h2", "zebra")]));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), []);
    let seq = commit(&server, &bob(), update("h1", json!({"title": "zebra zebra"})));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), []);
    client.expect_nothing_before_pong().await;
}

#[tokio::test]
async fn a_change_of_the_rule_field_moves_a_row_in_and_out_and_a_hidden_row_stays_silent() {
    let (server, mut client, _) = zebra().await;
    let seq = commit(&server, &bob(), update("h1", json!({"private": false})));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("insert", "h1")]);
    let seq = commit(&server, &bob(), update("h1", json!({"private": true})));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), [change("delete", "h1")]);
    let seq = commit(&server, &bob(), update("h1", json!({"title": "zebra again"})));
    assert_eq!(changes(&until_commit(&mut client, seq).await, seq), []);
}

#[tokio::test]
async fn a_snapshot_after_a_reconnect_has_only_readable_rows() {
    let (server, client, snapshot) = zebra().await;
    drop(client);
    commit(&server, &bob(), json!([private_note("h2", "zebra")]));
    let (mut again, _) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let mut sub = search_sub("s9", json!({"text": "zebra"}));
    sub["since"] = snapshot["seq"].clone();
    again.send(sub).await;
    let answer = again.answer_of("s9").await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    assert_eq!(ids(&answer["rows"]), names(&["v1"]), "{answer}");
    // The owner reads all three.
    let mut owner = Client::connect(server.port, &test_id("bob")).await;
    let all = owner.sub_search("s1", NOTES, Value::Null, json!({"text": "zebra"}), id_desc(), 10).await;
    assert_eq!(ids(&all["rows"]).len(), 3, "{all}");
}

/// Spec 8.6 accepts it: a field value that holds the marks U+0001 and U+0002 splits into parts as if it held a hit. The
/// parts are text, never markup; this pins the split.
#[tokio::test]
async fn a_snippet_of_a_value_with_the_mark_characters_splits_as_the_spec_accepts() {
    let server = serve().await;
    commit(&server, &bob(), json!([note("n1", "zebra \u{1}forged\u{2} tail")]));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let search = json!({"text": "zebra", "snippets": [{"field": "title", "tokens": 16}]});
    let snapshot = client.sub_search("s1", NOTES, Value::Null, search, id_desc(), 10).await;
    let parts: Vec<&str> = snapshot["rows"][0]["_snippets"]["title"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
    assert_eq!(parts.concat(), "zebra forged tail", "{snapshot}");
    assert_eq!(parts, SPLIT_WITH_MARKS, "{snapshot}");
}

/// The parts of the snippet of `zebra \u{1}forged\u{2} tail` for `zebra`: the forged marks read as a second hit.
const SPLIT_WITH_MARKS: [&str; 5] = ["", "zebra", " ", "forged", " tail"];

/// Decision 31 accepts this bit: with a budget, rows that alice cannot read decide between `too_many_rows` and an empty
/// snapshot.
#[tokio::test]
async fn a_word_in_many_hidden_rows_gives_too_many_rows_and_an_absent_word_an_empty_snapshot() {
    let server = serve_with(Limits { search_ops: 20_000, ..Limits::default() }).await;
    let notes: Vec<Value> = (0..3000).map(|i| private_note(&format!("h{i:05}"), "zebra")).collect();
    for batch in notes.chunks(500) {
        commit(&server, &bob(), json!(batch));
    }
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let hidden = client.sub_search("s1", NOTES, Value::Null, json!({"text": "zebra"}), id_desc(), 10).await;
    assert_eq!((hidden["code"].as_str(), hidden["limit"].as_str()), (Some("too_many_rows"), Some("search")), "{hidden}");
    let absent = client.sub_search("s2", NOTES, Value::Null, json!({"text": "okapi"}), id_desc(), 10).await;
    assert_eq!((absent["t"].as_str(), &absent["rows"]), (Some("snapshot"), &json!([])), "{absent}");
}

/// The end of one search by its budget in the live feed is one `error` for that search only: the other subscriptions of
/// the connection go on, with their frames of the same commit.
#[tokio::test]
async fn the_end_of_one_search_by_its_budget_leaves_the_other_subscriptions_live() {
    let server = serve_with(Limits { search_ops: 20_000, ..Limits::default() }).await;
    let mut first: Vec<Value> = vec![member("m1", "p1", "alice")];
    first.extend((0..20).map(|i| task(&format!("a{i:04}"), "many", "p1")));
    commit(&server, &bob(), json!(first));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let s1 = client.sub_search("s1", TASKS, Value::Null, json!({"text": "many"}), id_desc(), 50).await;
    assert_eq!(s1["t"], "snapshot", "{s1}");
    let s2 = client.sub_search("s2", NOTES, Value::Null, json!({"text": "fox"}), id_desc(), 50).await;
    assert_eq!(s2["t"], "snapshot", "{s2}");
    client.send(json!({"t": "sub", "id": "p", "collection": TASKS, "where": null})).await;
    assert_eq!(client.answer_of("p").await["t"], "snapshot");
    for batch in 0..40 {
        let tasks: Vec<Value> = (0..100).map(|i| task(&format!("b{:04}", batch * 100 + i), "many", "p2")).collect();
        let seq = commit(&server, &bob(), json!(tasks));
        until_commit(&mut client, seq).await;
    }
    let seq = commit(&server, &bob(), json!([member("m2", "p2", "alice")]));
    let frames = until_commit(&mut client, seq).await;
    let errors: Vec<&Value> = frames.iter().filter(|frame| frame["t"] == "error").collect();
    assert_eq!(errors.len(), 1, "{frames:?}");
    assert_eq!((errors[0]["id"].as_str(), errors[0]["limit"].as_str()), (Some("s1"), Some("search")));
    let plain_inserts = frames.iter().filter(|frame| frame["t"] == "change" && frame["sub"] == "p").count();
    assert_eq!(plain_inserts, 4000, "the plain subscription gets the tasks of p2");
    let seq = commit(&server, &bob(), json!([note("n1", "fox")]));
    let frames = until_commit(&mut client, seq).await;
    assert_eq!(changes(&frames, seq), [change("insert", "n1")], "s2 stays live");
}

/// A null or an unknown key inside the members of `search` makes the frame `invalid_message`.
#[tokio::test]
async fn a_null_or_an_unknown_key_inside_search_is_invalid_message() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let cases = [
        json!({"text": "fox", "fields": null}),
        json!({"text": "fox", "snippets": null}),
        json!({"text": "fox", "prefix": null}),
        json!({"text": null}),
        json!({"text": "fox", "snippets": [{"field": "title", "tokens": 4, "x": 1}]}),
        json!({"text": "fox", "snippets": [{"field": "title"}]}),
        json!({"text": "fox", "fields": ["title", null]}),
        json!({"prefix": true}),
    ];
    for (n, search) in cases.into_iter().enumerate() {
        let id = format!("s{n}");
        client.send(search_sub(&id, search.clone())).await;
        let answer = client.next().await;
        assert_eq!(answer["code"], "invalid_message", "{search}: {answer}");
    }
}
