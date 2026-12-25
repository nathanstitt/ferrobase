//! The text of a Yjs document in its derived search field (plan 2d-3 Task 14; spec 2d section 17): written after
//! `yjs.textDelayMs` with no append, and at park, with one row update; the same text moves only the mark.
use std::time::Duration;

use ferrobase_data::{Authority, CollectionName, RowId, Value as Scalar, yjs::BatchSource, yjs::DocTarget, yjs::DocumentId};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    rooms::AppendOptions,
    test_support::{Client, TestClock, TestServer, start_with_config_and_clock, test_id},
};
use serde_json::{Value, json};

/// `docs`: every user reads and writes; the root text `t` of `body` goes to the derived `body_text`, which the search
/// index holds.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "docs": {
            "fields": {
                "title": { "type": "text", "required": true },
                "body": { "type": "yjs", "required": true, "protectedKeys": [],
                          "text": { "field": "body_text", "from": "text:t" } },
                "body_text": { "type": "text", "required": false, "derived": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} },
            "search": { "fields": ["title", "body_text"], "analyzer": "words", "prefixIndex": true }
        }
    }
}"#;

const MS: Duration = Duration::from_millis(1);

fn delay() -> Duration {
    YjsLimits::default().text_delay
}

async fn serve(yjs: YjsLimits) -> (TestServer, TestClock) {
    let clock = TestClock::at(1_800_000_000_000);
    let config = HubConfig { limits: Limits { yjs, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config_and_clock(SCHEMA, config, clock.clone()).await;
    insert(&server, "d1");
    (server, clock)
}

fn insert(server: &TestServer, name: &str) -> u64 {
    let row = json!({"id": test_id(name), "title": "plan", "body": document(name).as_str()});
    server.write_full(json!([{"op": "insert", "collection": "notes/docs", "row": row}])).unwrap()
}

fn document(name: &str) -> DocumentId {
    DocumentId::from(test_id(&format!("b{name}")))
}

fn docs() -> CollectionName {
    CollectionName::parse("notes/docs").unwrap()
}

/// A lib0 unsigned varint.
fn varuint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap();
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// A lib0 string.
fn varstring(text: &str, out: &mut Vec<u8>) {
    varuint(u64::try_from(text.len()).unwrap(), out);
    out.extend_from_slice(text.as_bytes());
}

/// A Yjs v1 update of the client `client`: `text` (ASCII) in the root text `root`, from clock 0.
fn text_update(client: u64, root: &str, text: &str) -> Vec<u8> {
    let mut update = Vec::new();
    varuint(1, &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(0, &mut update);
    update.push(4);
    varuint(1, &mut update);
    varstring(root, &mut update);
    varstring(text, &mut update);
    varuint(0, &mut update);
    update
}

/// Appends `update` to the document of `name` through its room, and gives the document sequence after the commit.
async fn append(server: &TestServer, name: &str, update: Vec<u8>) -> u64 {
    let target = DocTarget { collection: docs(), record: RowId::from(test_id(name).as_str()), field: "body".into() };
    let options = AppendOptions {
        expect_seq: None,
        version_label: None,
        notify_from: None,
        check_server_id: true,
        source: BatchSource::Server { notify_from: None },
    };
    server.hub.rooms().server_append(&target, update, options).await.unwrap()
}

/// The stored field `field` of the row `name`.
fn field(server: &TestServer, name: &str, field: &str) -> Option<Scalar> {
    let id = RowId::from(test_id(name).as_str());
    let row = server.database.get_record(&Authority::Full, &docs(), &id).unwrap().unwrap();
    row.get(field).cloned().filter(|value| *value != Scalar::Null)
}

fn body_text(server: &TestServer, name: &str) -> Option<Scalar> {
    field(server, name, "body_text")
}

fn text(value: &str) -> Option<Scalar> {
    Some(Scalar::Text(value.to_string()))
}

fn text_seq(server: &TestServer, name: &str) -> u64 {
    server.database.yjs_load(&document(name)).unwrap().text_seq
}

/// Waits until `count` text passes have ended.
async fn passes(server: &TestServer, count: usize) {
    server.hub.rooms().until("the text passes end", |rooms| rooms.text_passes() >= count).await;
}

/// X1.
#[tokio::test]
async fn text_is_written_after_the_delay() {
    let (server, clock) = serve(YjsLimits::default()).await;
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    clock.advance(delay() - MS);
    assert_eq!((body_text(&server, "d1"), text_seq(&server, "d1")), (None, 0), "no write before the delay");
    assert_eq!(server.hub.rooms().text_passes(), 0);
    clock.advance(MS);
    passes(&server, 1).await;
    assert_eq!((body_text(&server, "d1"), text_seq(&server, "d1")), (text("quokka"), 1));
}

/// X2.
#[tokio::test]
async fn typing_during_the_delay_writes_once() {
    let (server, clock) = serve(YjsLimits::default()).await;
    let first = insert(&server, "probe1");
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    clock.advance(delay() - MS);
    append(&server, "d1", text_update(8, "t", " sleeps")).await;
    // Past the delay of the first append: the second one started the delay again.
    clock.advance(MS);
    // A round of the Yjs writer: a pass that was due would have run before this append.
    append(&server, "d1", text_update(9, "t", " now")).await;
    assert_eq!((body_text(&server, "d1"), server.hub.rooms().text_passes()), (None, 0), "no write while the user types");
    clock.advance(delay());
    passes(&server, 1).await;
    assert_eq!(body_text(&server, "d1"), text("quokka sleeps now"));
    assert_eq!(text_seq(&server, "d1"), 3);
    assert_eq!(insert(&server, "probe2"), first + 2, "one text write between the two probes");
}

/// X3.
#[tokio::test]
async fn park_writes_the_text() {
    let park_after = delay() / 2;
    let (server, clock) = serve(YjsLimits { park_after, ..YjsLimits::default() }).await;
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    assert_eq!(body_text(&server, "d1"), None);
    clock.advance(park_after);
    passes(&server, 1).await;
    assert_eq!((body_text(&server, "d1"), text_seq(&server, "d1")), (text("quokka"), 1));
}

/// Reads the frames up to the next `commit`.
async fn until_commit(client: &mut Client) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = client.next().await;
        let done = frame["t"] == "commit";
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

/// X4.
#[tokio::test]
async fn a_search_finds_the_text_and_the_row_has_no_text() {
    let (server, clock) = serve(YjsLimits::default()).await;
    let mut searcher = Client::connect(server.port, &test_id("alice")).await;
    searcher
        .send(json!({"t": "sub", "id": "q", "collection": "notes/docs", "where": null,
                     "search": {"text": "quokka", "snippets": [{"field": "body_text", "tokens": 8}]},
                     "orderBy": [{"field": "id", "direction": "asc", "nulls": "last"}], "limit": 10}))
        .await;
    let empty = searcher.next().await;
    assert_eq!((empty["t"].as_str(), empty["rows"].as_array().map(Vec::len)), (Some("snapshot"), Some(0)), "{empty}");
    let mut lister = Client::connect(server.port, &test_id("alice")).await;
    lister.send(json!({"t": "sub", "id": "l", "collection": "notes/docs", "where": null})).await;
    assert_eq!(lister.next().await["t"], "snapshot");
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    clock.advance(delay());
    passes(&server, 1).await;
    assert_eq!(body_text(&server, "d1"), text("quokka"), "the text is in the row");
    let found = until_commit(&mut searcher).await;
    let snippet = found.iter().find_map(|frame| frame["row"]["_snippets"]["body_text"].as_array()).expect("a snippet of the text");
    assert!(snippet.iter().any(|part| part.as_str().is_some_and(|part| part.contains("quokka"))), "{found:?}");
    // The row enters the search results with a `change` that has no text.
    let changes: Vec<&Value> = found.iter().filter(|frame| frame["t"] == "change").collect();
    assert_eq!(changes.len(), 1, "{found:?}");
    assert_eq!(changes[0]["row"]["title"], "plan", "{found:?}");
    assert!(changes[0]["row"].get("body_text").is_none(), "{found:?}");
    // For a plain subscription only the derived field changed: the commit comes with no `change` (Task 5).
    let listed = until_commit(&mut lister).await;
    assert_eq!(listed.iter().map(|frame| frame["t"].clone()).collect::<Vec<_>>(), [json!("commit")], "{listed:?}");
}

/// X5.
#[tokio::test]
async fn the_same_text_moves_only_the_mark() {
    let (server, clock) = serve(YjsLimits::default()).await;
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    clock.advance(delay());
    passes(&server, 1).await;
    let version = field(&server, "d1", "_version");
    let first = insert(&server, "probe1");
    // A change of another root: the text stays the same.
    append(&server, "d1", text_update(8, "other", "sleeps")).await;
    clock.advance(delay());
    passes(&server, 2).await;
    assert_eq!(text_seq(&server, "d1"), 2, "the mark moved");
    assert_eq!(field(&server, "d1", "_version"), version, "the row did not change");
    assert_eq!(insert(&server, "probe2"), first + 1, "no commit between the two probes");
}
