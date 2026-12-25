//! The text of a Yjs document in its derived search field (plan 2d-3 Task 14; spec 2d section 17): written after
//! `yjs.textDelayMs` with no append, and at park, with one row update; the same text moves only the mark.
use std::time::Duration;

use ferrobase_data::Extractor;
use ferrobase_data::{
    Authority, Clock as _, CollectionName, RowId, Value as Scalar, yjs::AppendBatch, yjs::BatchSource, yjs::DocTarget, yjs::DocumentId,
};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    rooms::{AppendOptions, ServerAppendError},
    test_support::{Client, Frame, Held, TestClock, TestServer, start_with_config_and_clock, test_id},
    yjs_wire::{ChunkHeader, FrameKind, YjsFrame, chunk_ack_payload, read_state_reply},
};
use ferrobase_yjs::{YDoc, apply_with_roots, extract_text};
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

fn millis(length: Duration) -> i64 {
    i64::try_from(length.as_millis()).unwrap()
}

/// Two writes through the Yjs writer to the document `d2`: a text pass that was due when the call started has run when it
/// ends, because the second write goes in a writer round that starts after the first one.
async fn settle(server: &TestServer) {
    for client in [90, 91] {
        append(server, "d2", text_update(client, "t", "probe")).await;
    }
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
    insert(&server, "d2");
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    clock.advance(delay() - MS);
    settle(&server).await;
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
    insert(&server, "d2");
    let first = insert(&server, "probe1");
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    clock.advance(delay() - MS);
    append(&server, "d1", text_update(8, "t", " sleeps")).await;
    let due = server.hub.rooms().text_deadline(&document("d1"));
    assert_eq!(due, Some(clock.now_ms() + millis(delay())), "the second append started the delay again");
    // Past the delay of the first append.
    clock.advance(MS);
    settle(&server).await;
    assert_eq!((body_text(&server, "d1"), server.hub.rooms().text_passes()), (None, 0), "no write while the user types");
    append(&server, "d1", text_update(9, "t", " now")).await;
    clock.advance(delay());
    passes(&server, 2).await;
    assert_eq!(body_text(&server, "d1"), text("quokka sleeps now"));
    assert_eq!(text_seq(&server, "d1"), 3);
    assert_eq!(insert(&server, "probe2"), first + 3, "one text write of each document between the two probes");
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
    // A plain subscription, and one with a window: the server decides their changes on two paths.
    let mut listers = Vec::new();
    for sub in [
        json!({"t": "sub", "id": "l", "collection": "notes/docs", "where": null}),
        json!({"t": "sub", "id": "w", "collection": "notes/docs", "where": null,
               "orderBy": [{"field": "id", "direction": "asc", "nulls": "last"}], "limit": 10}),
    ] {
        let mut lister = Client::connect(server.port, &test_id("alice")).await;
        lister.send(sub).await;
        assert_eq!(lister.next().await["t"], "snapshot");
        listers.push(lister);
    }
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
    // The text write is a row change (spec 17): each subscriber of the row gets an `update` with no text.
    for lister in &mut listers {
        let listed = until_commit(lister).await;
        let changes: Vec<&Value> = listed.iter().filter(|frame| frame["t"] == "change").collect();
        assert_eq!(changes.len(), 1, "{listed:?}");
        assert_eq!((changes[0]["event"].as_str(), changes[0]["row"]["title"].as_str()), (Some("update"), Some("plan")), "{listed:?}");
        assert!(changes[0]["row"].get("body_text").is_none(), "{listed:?}");
    }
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

/// Appends to the document of `name` in the store, with no room and no notice: as a row transaction whose notice was
/// lost. It gives the notice to hand to the rooms.
fn append_in_store(server: &TestServer, name: &str, update: Vec<u8>) -> Vec<ferrobase_data::yjs::Appended> {
    let batch = AppendBatch {
        document: document(name),
        data: update,
        source: BatchSource::Server { notify_from: None },
        expect_seq: None,
        version: None,
        database_id: None,
    };
    let appended = server.database.yjs_append(vec![batch]).unwrap();
    assert!(appended[0].outcome.is_ok(), "{appended:?}");
    appended
}

async fn open(client: &mut Client, name: &str) {
    let document = ferrobase_sync::yjs_wire::ulid_bytes(&document(name)).unwrap();
    let request = YjsFrame { kind: FrameKind::StateRequest, document, seq: 0, payload: bytes::Bytes::from_static(&[0]) };
    client.send_yjs(&request).await;
}

/// Ruling 63: a room that opens writes the text that a lost timer did not.
#[tokio::test]
async fn an_open_writes_a_stale_text() {
    let (server, _clock) = serve(YjsLimits::default()).await;
    append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    open(&mut client, "d1").await;
    // The `commit` of the text write can come before the state reply.
    let reply = loop {
        if let Frame::Binary(reply) = client.next_frame().await {
            break reply;
        }
    };
    assert_eq!(reply.kind, FrameKind::StateReply);
    insert(&server, "d2");
    settle(&server).await;
    assert_eq!((body_text(&server, "d1"), text_seq(&server, "d1")), (text("quokka"), 1));
}

/// Ruling 63: the start of the server writes the text that a stop during the delay left.
#[tokio::test]
async fn a_start_of_the_server_writes_a_stale_text() {
    let (server, _clock) = serve(YjsLimits::default()).await;
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    assert_eq!(body_text(&server, "d1"), None);
    let server = server.restart(ferrobase_sync::test_support::TEST_SCHEMA_VERSION, None).await;
    insert(&server, "d2");
    settle(&server).await;
    assert_eq!((body_text(&server, "d1"), text_seq(&server, "d1")), (text("quokka"), 1));
}

/// The start-up pass runs at `Hub::write_stale_texts` and not at the attach: the backend calls it after its pool has the
/// database. The appends to `d2` go through the writer of the second hub, so a pass that was due has run when they end.
#[tokio::test]
async fn the_start_up_pass_waits_for_its_call() {
    let (server, _clock) = serve(YjsLimits::default()).await;
    insert(&server, "d2");
    // The pass of the first hub ends before `d1` has an old text.
    settle(&server).await;
    append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    let second = server.serve_again(ferrobase_sync::test_support::TEST_SCHEMA_VERSION).await;
    for client in [92, 93] {
        append(&second, "d2", text_update(client, "t", "probe")).await;
    }
    assert_eq!((body_text(&server, "d1"), text_seq(&server, "d1")), (None, 0));
    second.hub.write_stale_texts();
    for client in [94, 95] {
        append(&second, "d2", text_update(client, "t", "probe")).await;
    }
    assert_eq!((body_text(&server, "d1"), text_seq(&server, "d1")), (text("quokka"), 1));
}

/// Writes the pass of `d1` after a busy answer: a new timer runs, and it writes.
async fn written_after_a_retry(server: &TestServer, clock: &TestClock) {
    passes(server, 1).await;
    assert_eq!((body_text(server, "d1"), text_seq(server, "d1")), (None, 0));
    let due = server.hub.rooms().text_deadline(&document("d1"));
    assert_eq!(due, Some(clock.now_ms() + millis(delay())), "a busy answer starts the delay again");
    clock.advance(delay());
    passes(server, 2).await;
    assert_eq!((body_text(server, "d1"), text_seq(server, "d1")), (text("quokka"), 1));
}

/// Ruling 64: a busy row write is tried again.
#[tokio::test]
async fn a_busy_row_write_is_tried_again() {
    let (server, clock) = serve(YjsLimits::default()).await;
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    server.hub.rooms().fail_next_text_write();
    clock.advance(delay());
    written_after_a_retry(&server, &clock).await;
}

/// Ruling 64: a row read that a stop round stopped is tried again.
#[tokio::test]
async fn a_stopped_row_read_is_tried_again() {
    let (server, clock) = serve(YjsLimits::default()).await;
    append(&server, "d1", text_update(7, "t", "quokka")).await;
    // The reads of the pass: the marks of the document, its load, and then the row.
    server.database.script_reads_for_tests(&[false, false, true]);
    clock.advance(delay());
    written_after_a_retry(&server, &clock).await;
}

/// The warnings so far that name the document of `name`.
fn warnings_of(name: &str) -> Vec<crate::events::Logged> {
    crate::events::with_field("document", document(name).as_str()).into_iter().filter(|event| event.level == tracing::Level::WARN).collect()
}

/// Ruling 64: another failure is logged with the document and the code, with no text, and tried again only at the next
/// append. The failure is real: the app is read-only when the timer ends, so the row write is refused.
#[tokio::test]
async fn a_failed_write_is_logged_and_tried_at_the_next_append() {
    crate::events::start();
    let (server, clock) = serve(YjsLimits::default()).await;
    insert(&server, "dfail");
    append(&server, "dfail", text_update(7, "t", "quokka")).await;
    server.database.enter_read_only().await.unwrap();
    clock.advance(delay());
    passes(&server, 1).await;
    server.database.leave_read_only();
    let warnings = warnings_of("dfail");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].fields.get("code").map(String::as_str), Some("read_only"), "{warnings:?}");
    assert!(warnings[0].fields.values().all(|value| !value.contains("quokka")), "{warnings:?}");
    assert_eq!(server.hub.rooms().text_deadline(&document("dfail")), None, "no retry with no append");
    append(&server, "dfail", text_update(8, "t", " sleeps")).await;
    clock.advance(delay());
    passes(&server, 2).await;
    assert_eq!((body_text(&server, "dfail"), text_seq(&server, "dfail")), (text("quokka sleeps"), 2));
}

/// A deleted row has no text to write: no warning and no timer.
#[tokio::test]
async fn a_deleted_row_ends_its_timer_with_no_warning() {
    crate::events::start();
    let (server, clock) = serve(YjsLimits::default()).await;
    insert(&server, "dgone");
    append(&server, "dgone", text_update(7, "t", "quokka")).await;
    server.write_full(json!([{"op": "delete", "collection": "notes/docs", "id": test_id("dgone")}])).unwrap();
    clock.advance(delay());
    passes(&server, 1).await;
    let warnings: Vec<_> = crate::events::with_field("code", "unknown_document")
        .into_iter()
        .filter(|event| event.fields.get("message").is_some_and(|message| message.contains("text of a document")))
        .collect();
    assert!(warnings.is_empty() && warnings_of("dgone").is_empty(), "{warnings:?}");
    assert_eq!(server.hub.rooms().text_deadline(&document("dgone")), None);
}

/// A document that is heavier than the whole apply budget: one warning, and no retry until the next append.
#[tokio::test]
async fn a_document_over_the_apply_budget_is_not_tried_again() {
    crate::events::start();
    // One update of one struct weighs 400 bytes: each append fits, and the two stored batches do not.
    let (server, clock) = serve(YjsLimits { apply_budget_bytes: 500, ..YjsLimits::default() }).await;
    insert(&server, "dheavy");
    append(&server, "dheavy", text_update(7, "t", "quokka")).await;
    append(&server, "dheavy", text_update(8, "t", " sleeps")).await;
    clock.advance(delay());
    passes(&server, 1).await;
    let warnings = warnings_of("dheavy");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].fields.get("code").map(String::as_str), Some("document_too_large"), "{warnings:?}");
    assert_eq!(server.hub.rooms().text_deadline(&document("dheavy")), None, "no retry");
}

/// The notice of a row transaction starts the timer, also with no room.
#[tokio::test]
async fn a_store_notice_starts_the_timer() {
    let (server, clock) = serve(YjsLimits::default()).await;
    let appended = append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    let waits = clock.waits();
    server.hub.rooms().store_notice(&appended);
    insert(&server, "d2");
    settle(&server).await;
    assert!(clock.waits() > waits);
    assert_eq!(server.hub.rooms().text_deadline(&document("d1")), Some(clock.now_ms() + millis(delay())));
    clock.advance(delay());
    server.hub.rooms().until("the text of d1", |_| text_seq(&server, "d1") == 1).await;
    assert_eq!(body_text(&server, "d1"), text("quokka"));
}

/// The notice of a room that still loads starts the timer too.
#[tokio::test]
async fn a_store_notice_for_a_loading_room_starts_the_timer() {
    let (server, clock) = serve(YjsLimits::default()).await;
    insert(&server, "d2");
    let gate = server.hub.rooms().hold_next_load();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    open(&mut client, "d1").await;
    gate.reached().await;
    let appended = append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    server.hub.rooms().store_notice(&appended);
    settle(&server).await;
    assert_eq!(server.hub.rooms().text_deadline(&document("d1")), Some(clock.now_ms() + millis(delay())));
    gate.release();
    // The `commit` of an append of `settle` can come before the state reply.
    let reply = loop {
        if let Frame::Binary(reply) = client.next_frame().await {
            break reply;
        }
    };
    assert_eq!(reply.kind, FrameKind::StateReply);
}

/// The next binary frame; the `commit` text frames of appends are skipped.
async fn binary(client: &mut Client) -> YjsFrame {
    loop {
        if let Frame::Binary(frame) = client.next_frame().await {
            return frame;
        }
    }
}

/// A chunked `update` transfer of the server: its transfer number, its chunk count and its payload, with no ack.
async fn chunked_update(client: &mut Client) -> (u32, u32, Vec<u8>) {
    let mut payload = Vec::new();
    loop {
        let frame = binary(client).await;
        assert_eq!(frame.kind, FrameKind::Chunk, "the frame has {} bytes", frame.payload.len());
        let (header, data) = ChunkHeader::read(&frame.payload).unwrap();
        assert_eq!(header.inner, FrameKind::Update);
        payload.extend_from_slice(data);
        if header.index + 1 == header.count {
            assert_eq!(u64::try_from(payload.len()).unwrap(), header.total_bytes);
            return (header.transfer, header.count, payload);
        }
    }
}

/// Appends a text of 300,000 letters by `client_id` in the store, compacts it away and gives the notice.
async fn append_and_prune(server: &TestServer, client_id: u64, root: &str) {
    let appended = append_in_store(server, "d1", text_update(client_id, root, &"a".repeat(300_000)));
    let (state, seq) = server.hub.rooms().committed_state(&document("d1")).unwrap();
    server.database.yjs_compact(&document("d1"), seq, state).unwrap();
    server.hub.rooms().store_notice(&appended);
}

/// Review M3: a row that a compaction pruned goes as the full state, in chunks when it is large; a later one waits for
/// the end of the transfer.
#[tokio::test]
async fn a_pruned_row_of_a_transaction_goes_in_chunks() {
    let (server, _clock) = serve(YjsLimits::default()).await;
    insert(&server, "d2");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    open(&mut client, "d1").await;
    assert_eq!(binary(&mut client).await.kind, FrameKind::StateReply);
    let id = ferrobase_sync::yjs_wire::ulid_bytes(&document("d1")).unwrap();
    append_and_prune(&server, 7, "t").await;
    let (transfer, count, first) = chunked_update(&mut client).await;
    append_and_prune(&server, 8, "u").await;
    settle(&server).await;
    let ack = chunk_ack_payload(transfer, count - 1).to_vec();
    client.send_yjs(&YjsFrame { kind: FrameKind::ChunkAck, document: id, seq: 0, payload: ack.into() }).await;
    let (_, _, second) = chunked_update(&mut client).await;
    let doc = YDoc::new(1);
    for update in [first, second] {
        let scanned = doc.scan(&update).unwrap();
        assert!(!apply_with_roots(&doc, &scanned).unwrap().pending);
    }
    for root in ["t", "u"] {
        assert_eq!(extract_text(&doc, &Extractor::parse(&format!("text:{root}")).unwrap()).unwrap().len(), 300_000, "{root}");
    }
}

/// The code of the next binary frame of `client`, which is the `closed` of `d1`: the state request of `d2` is a probe,
/// so a connection that got no `closed` answers it with a `state_reply` first.
async fn closed_before_probe(client: &mut Client) -> String {
    open(client, "d2").await;
    let frame = binary(client).await;
    assert_eq!(frame.kind, FrameKind::Close, "the member got no `closed`");
    assert_eq!(Some(frame.document), ferrobase_sync::yjs_wire::ulid_bytes(&document("d1")));
    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
    body["code"].as_str().unwrap().to_string()
}

/// Ruling 69: the apply budget has no room for the full state of a pruned row, so the members open the document again.
#[tokio::test]
async fn a_busy_budget_closes_the_document_of_the_members() {
    let (server, _clock) = serve(YjsLimits { apply_budget_bytes: 1, ..YjsLimits::default() }).await;
    insert(&server, "d2");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    open(&mut client, "d1").await;
    assert_eq!(binary(&mut client).await.kind, FrameKind::StateReply);
    let appended = append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    let doc = YDoc::new(1);
    let update = text_update(7, "t", "quokka");
    apply_with_roots(&doc, &doc.scan(&update).unwrap()).unwrap();
    server.database.yjs_compact(&document("d1"), 1, doc.encode_state().unwrap()).unwrap();
    server.hub.rooms().store_notice(&appended);
    // The budget refuses a server append too: the writer is past the notice of d1 when it starts the text timer of the
    // later notice of d2.
    server.hub.rooms().store_notice(&append_in_store(&server, "d2", text_update(8, "t", "probe")));
    server.hub.rooms().until("the notice of d2", |rooms| rooms.text_deadline(&document("d2")).is_some()).await;
    assert_eq!(closed_before_probe(&mut client).await, "server_busy");
    assert_eq!(server.hub.rooms().room(&document("d1")).map(|room| room.connections()), Some(0));
}

/// Ruling 69: the load of the appended rows fails, so the members open the document again.
#[tokio::test]
async fn a_failed_load_closes_the_document_of_the_members() {
    let (server, _clock) = serve(YjsLimits::default()).await;
    insert(&server, "d2");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    open(&mut client, "d1").await;
    assert_eq!(binary(&mut client).await.kind, FrameKind::StateReply);
    server.hub.rooms().fail_next_sent_load();
    let appended = append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    server.hub.rooms().store_notice(&appended);
    settle(&server).await;
    assert_eq!(closed_before_probe(&mut client).await, "storage");
}

/// Review I2: a notice that comes after the load read the store, and before the room is open, reaches the joiner.
#[tokio::test]
async fn a_notice_of_a_commit_after_the_read_of_a_load_reaches_the_joiner() {
    let (server, _clock) = serve(YjsLimits::default()).await;
    insert(&server, "d2");
    let gate = server.hub.rooms().hold_next_loaded();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    open(&mut client, "d1").await;
    gate.reached().await;
    let appended = append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    server.hub.rooms().store_notice(&appended);
    settle(&server).await;
    gate.release();
    // The writer can rebuild the room before the joiner is in it or after: the text is in the reply or in an `update`.
    let reply = binary(&mut client).await;
    assert_eq!(reply.kind, FrameKind::StateReply);
    let doc = YDoc::new(1);
    let read = |update: &[u8]| {
        assert!(!apply_with_roots(&doc, &doc.scan(update).unwrap()).unwrap().pending);
        extract_text(&doc, &Extractor::parse("text:t").unwrap()).unwrap()
    };
    let mut found = read(read_state_reply(&reply.payload).unwrap().diff);
    if found.is_empty() {
        let update = binary(&mut client).await;
        assert_eq!((update.kind, update.seq), (FrameKind::Update, 1));
        found = read(&update.payload);
    }
    assert_eq!(found, "quokka");
}

/// Review M2: an update that is over `yjs.maxStateBytes` is refused before it is split.
#[tokio::test]
async fn an_apply_over_the_state_limit_is_refused_before_it_is_split() {
    let (server, _clock) = serve(YjsLimits { max_state_bytes: 1_000, ..YjsLimits::default() }).await;
    let rooms = server.hub.rooms();
    let large = text_update(7, "t", &"a".repeat(2_000));
    assert_eq!(rooms.server_slices(&document("d1"), &large), Err(ServerAppendError::TooLarge));
    assert!(rooms.server_slices(&document("d1"), &text_update(7, "t", &"a".repeat(500))).is_ok());
}

/// Review M2: the split takes its memory from the apply budget.
#[tokio::test]
async fn the_split_of_an_apply_takes_its_memory_from_the_apply_budget() {
    let (server, _clock) = serve(YjsLimits { apply_budget_bytes: 1_000, ..YjsLimits::default() }).await;
    let rooms = server.hub.rooms();
    let large = text_update(7, "t", &"a".repeat(2_000));
    assert_eq!(rooms.server_slices(&document("d1"), &large), Err(ServerAppendError::ServerBusy));
    assert!(rooms.server_slices(&document("d1"), &text_update(7, "t", &"a".repeat(500))).is_ok());
    assert_eq!(rooms.apply_used(), 0);
}

/// Review M6: a restore on the copy of a row transaction takes its memory from the apply budget.
#[tokio::test]
async fn a_restore_in_a_transaction_takes_its_memory_from_the_apply_budget() {
    for (budget, refused) in [(1_000_000, true), (YjsLimits::default().apply_budget_bytes, false)] {
        let (server, _clock) = serve(YjsLimits { apply_budget_bytes: budget, ..YjsLimits::default() }).await;
        append_in_store(&server, "d1", text_update(7, "t", &"a".repeat(300_000)));
        let loaded = server.database.yjs_load(&document("d1")).unwrap();
        let (state, _) = server.hub.rooms().committed_state(&document("d1")).unwrap();
        let restored = server.hub.rooms().copy_restore(&loaded, &state);
        assert_eq!(matches!(restored, Err(ServerAppendError::ServerBusy)), refused, "{budget}");
        assert_eq!(restored.is_ok(), !refused, "{budget}");
    }
}

/// Ruling 65: a start scan that finds the store busy is tried again after the text delay, with no open and no append.
#[tokio::test]
async fn a_busy_start_scan_is_tried_again() {
    let (server, clock) = serve(YjsLimits::default()).await;
    append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    let rooms = server.hub.rooms().clone();
    rooms.fail_next_stale_scan();
    server.hub.write_stale_texts();
    rooms.until("the scan fails", |rooms| rooms.stale_scan_fails() == 1).await;
    clock.advance(delay());
    rooms.until("the text of d1", |_| text_seq(&server, "d1") == 1).await;
    assert_eq!(body_text(&server, "d1"), text("quokka"));
}

/// As `SCHEMA`, with a read rule that depends on `members` and a field read rule.
const GUARDED: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "members": {
            "fields": { "project": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "docs": {
            "fields": {
                "title": { "type": "text", "required": true },
                "secret": { "type": "text", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } },
                "body": { "type": "yjs", "required": true, "protectedKeys": [],
                          "text": { "field": "body_text", "from": "text:t" } },
                "body_text": { "type": "text", "required": false, "derived": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "title" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

/// Ruling 65: a full query that read the state after a text write does not skip that write's commit, so a subscriber of a
/// collection with a field read rule does not keep the old `_version`.
#[tokio::test]
async fn a_full_query_does_not_skip_the_commit_of_a_text_write() {
    let config = HubConfig::default();
    let server = start_with_config_and_clock(GUARDED, config, TestClock::at(1_800_000_000_000)).await;
    let member = |name: &str| json!([{"op": "insert", "collection": "notes/members", "row": {"id": test_id(name), "project": "plan"}}]);
    server.write_full(member("m1")).unwrap();
    insert(&server, "d1");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    client.send(json!({"t": "sub", "id": "s", "collection": "notes/docs", "where": null})).await;
    loop {
        let message = client.next().await;
        held.apply(&message);
        if message["t"] == "snapshot" {
            break;
        }
    }
    let permits = server.hub.hold_feed_permits().await;
    // A change of the dependency: a full query, which waits for a permit while the text is written.
    server.write_full(member("m2")).unwrap();
    append_in_store(&server, "d1", text_update(7, "t", "quokka"));
    server.hub.write_stale_texts();
    server.hub.rooms().until("the text of d1", |_| text_seq(&server, "d1") == 1).await;
    let last = server.write_full(member("m3")).unwrap();
    drop(permits);
    client.apply_until_commit(&mut held, last).await;
    let row = &held.subs["s"][test_id("d1").as_str()];
    let Some(Scalar::Int(version)) = field(&server, "d1", "_version") else { panic!("a row has a version") };
    assert_eq!(row["_version"].as_i64(), Some(version), "{row}");
}
