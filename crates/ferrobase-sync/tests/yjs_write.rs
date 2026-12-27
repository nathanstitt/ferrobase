//! The Yjs write path (plan 2d-3 Task 10; spec 2d sections 11.2, 11.3, 15.1): the batch of a room, its commit with the
//! ack after it, the refusals of a client update, the rebuild, compaction and park, and the server appends and restores.
//! Each refusal has a pass twin. The batch window and the park time run on a `TestClock`; the Yjs client ids are fixed.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Duration,
};

use bytes::Bytes;
use ferrobase_data::{
    test_user,
    yjs::{AppendBatch, BatchSource, DocTarget, DocumentId, VersionKind},
};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    rooms::{AppendOptions, ServerAppendError},
    test_support::{Client, Frame, TestClock, TestServer, start_with_config_and_clock, test_id},
    yjs_wire::{
        ChunkHeader, FrameKind, HEADER_BYTES, YjsFrame, chunk_ack_payload, read_ack, read_chunk_ack, read_state_reply, ulid_bytes,
        ulid_text,
    },
};
use ferrobase_yjs::{YDoc, server_client_id};
use serde_json::{Value, json};

/// `docs`: the owner reads and edits. `shared`: every user reads, the owner edits. `guarded`: as `docs`, with the
/// protected root `meta`.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "docs": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "body": { "type": "yjs", "required": true, "protectedKeys": [] }
            },
            "indexes": [],
            "rules": { "read": { "owner": { "_eq": { "_user": "id" } } }, "create": {},
                       "update": { "owner": { "_eq": { "_user": "id" } } }, "delete": {} }
        },
        "shared": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "body": { "type": "yjs", "required": true, "protectedKeys": [] }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": { "owner": { "_eq": { "_user": "id" } } }, "delete": {} }
        },
        "guarded": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "body": { "type": "yjs", "required": true, "protectedKeys": ["meta"] }
            },
            "indexes": [],
            "rules": { "read": { "owner": { "_eq": { "_user": "id" } } }, "create": {},
                       "update": { "owner": { "_eq": { "_user": "id" } } }, "delete": {} }
        },
        "pair": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "editor": { "type": "text", "required": true },
                "body": { "type": "yjs", "required": true, "protectedKeys": [] }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {},
                       "update": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "editor": { "_eq": { "_user": "id" } } }] },
                       "delete": {} }
        }
    }
}"#;

/// The batch window of the tests.
const WINDOW: Duration = Duration::from_millis(20);

/// The fixed Yjs client ids of the two clients of the tests.
const A_ID: u64 = 7;
const B_ID: u64 = 8;

/// A server whose Yjs limits are the defaults with the window `WINDOW`, changed by `tune`, on a test clock.
async fn server_with(tune: impl FnOnce(&mut YjsLimits)) -> (TestServer, TestClock) {
    server_with_limits(|limits| tune(&mut limits.yjs)).await
}

/// A server whose limits are the defaults with the window `WINDOW`, changed by `tune`, on a test clock.
async fn server_with_limits(tune: impl FnOnce(&mut Limits)) -> (TestServer, TestClock) {
    let clock = TestClock::at(1_800_000_000_000);
    let mut limits = Limits { yjs: YjsLimits { batch_window: WINDOW, ..YjsLimits::default() }, ..Limits::default() };
    tune(&mut limits);
    let config = HubConfig { limits, ..HubConfig::default() };
    (start_with_config_and_clock(SCHEMA, config, clock.clone()).await, clock)
}

/// The document id of the row `name`.
fn document_of(name: &str) -> String {
    test_id(&format!("b{name}"))
}

/// The 128 bits of a document id.
fn bits(document: &str) -> [u8; 16] {
    ulid_bytes(&DocumentId::from(document)).expect("a test id is a ULID")
}

/// Inserts the rows `names` of `collection`, owned by `owner`.
fn insert(server: &TestServer, collection: &str, names: &[&str], owner: &str) {
    let ops: Vec<Value> = names
        .iter()
        .map(|name| {
            let row = json!({"id": test_id(name), "owner": test_id(owner), "body": document_of(name)});
            json!({"op": "insert", "collection": format!("notes/{collection}"), "row": row})
        })
        .collect();
    server.write_full(Value::Array(ops)).unwrap();
}

/// Inserts the row `name` of `pair`, owned by `owner`, with the editor `editor`.
fn insert_pair(server: &TestServer, name: &str, owner: &str, editor: &str) {
    let row = json!({"id": test_id(name), "owner": test_id(owner), "editor": test_id(editor), "body": document_of(name)});
    server.write_full(json!([{"op": "insert", "collection": "notes/pair", "row": row}])).unwrap();
}

/// Gives the row `name` of `collection` to `owner`: the update rule of the row changes.
async fn give(server: &TestServer, collection: &str, name: &str, owner: &str) {
    let op = json!({"op": "update", "collection": format!("notes/{collection}"), "id": test_id(name), "set": {"owner": test_id(owner)}});
    write_rechecked(server, json!([op])).await;
}

/// Writes `ops` with full authority, and waits until the rooms have checked the access of their connections again
/// after the commit (Task 12): each connection whose role changed has its new `state_reply` in its queue.
async fn write_rechecked(server: &TestServer, ops: Value) {
    let seq = server.write_full(ops).unwrap();
    server.hub.rooms().until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
}

/// Reads the `state_reply` of a role change (Task 12), and gives its read-only flag.
async fn role(client: &mut Client) -> bool {
    let reply = next_yjs(client).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    read_state_reply(&reply.payload).unwrap().read_only
}

/// Reads the frames of ruling 48 that follow a lasting `not_allowed`: the read-only `state_reply`, then the `error`
/// `refused_read_only` with seq 0.
async fn refused_for_good(client: &mut Client) {
    assert!(role(client).await, "the connection is read-only until it opens the document again");
    assert_eq!(error_code(&next_yjs(client).await, 0), "refused_read_only");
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

/// A Yjs v1 update of one string item (ASCII `text`) of `client` at `clock`: after `origin`, or at the start of the
/// root `root` when there is none. Its delete set is empty.
fn item_in(root: &str, client: u64, clock: u64, origin: Option<(u64, u64)>, text: &str) -> Vec<u8> {
    let mut update = Vec::new();
    varuint(1, &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(clock, &mut update);
    match origin {
        Some((origin_client, origin_clock)) => {
            update.push(4 | 0x80);
            varuint(origin_client, &mut update);
            varuint(origin_clock, &mut update);
        }
        None => {
            update.push(4);
            varuint(1, &mut update);
            varstring(root, &mut update);
        }
    }
    varstring(text, &mut update);
    varuint(0, &mut update);
    update
}

/// [`item_in`] of the root `t`.
fn item(client: u64, clock: u64, origin: Option<(u64, u64)>, text: &str) -> Vec<u8> {
    item_in("t", client, clock, origin, text)
}

/// A Yjs v1 update with no struct and one delete range: `len` clocks of `client` from `clock`.
fn delete(client: u64, clock: u64, len: u64) -> Vec<u8> {
    let mut update = Vec::new();
    varuint(0, &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(1, &mut update);
    varuint(clock, &mut update);
    varuint(len, &mut update);
    update
}

/// A frame of the client.
fn frame(kind: FrameKind, document: &str, seq: u64, payload: Vec<u8>) -> YjsFrame {
    YjsFrame { kind, document: bits(document), seq, payload: Bytes::from(payload) }
}

/// Opens `document` with the empty state vector and gives the `state_reply`.
async fn open(client: &mut Client, document: &str) -> YjsFrame {
    client.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    let reply = next_yjs(client).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    reply
}

/// The next binary frame; the `commit` frames of the row writes of a test come between and are skipped.
async fn next_yjs(client: &mut Client) -> YjsFrame {
    loop {
        match client.next_frame().await {
            Frame::Binary(frame) => return frame,
            Frame::Json(message) if message["t"] == "commit" => {}
            Frame::Json(message) => panic!("expected a binary frame, got {message}"),
        }
    }
}

/// Sends a `ping`, and gives the binary frames that came before its `pong` (with no `commit` frame).
async fn before_pong(client: &mut Client) -> Vec<YjsFrame> {
    client.send(json!({"t": "ping"})).await;
    let mut frames = Vec::new();
    loop {
        match client.next_frame().await {
            Frame::Json(message) if message == json!({"t": "pong"}) => return frames,
            Frame::Json(message) if message["t"] == "commit" => {}
            Frame::Json(message) => panic!("an unexpected message {message}"),
            Frame::Binary(frame) => frames.push(frame),
        }
    }
}

/// Asserts that nothing came: the `pong` of a probe is the next frame.
async fn probe(client: &mut Client) {
    let frames = before_pong(client).await;
    assert!(frames.is_empty(), "a frame came before the pong: {frames:?}");
}

/// A probe of `document`: sends a `chunk_ack` that names no transfer, and gives the binary frames that came before its
/// `error` `transfer_order` (seq 0). The frames of a document wait behind an update of it that runs (I-4), so the answer
/// comes after the end of each update of the document sent before it.
async fn settle(client: &mut Client, document: &str) -> Vec<YjsFrame> {
    client.send_yjs(&frame(FrameKind::ChunkAck, document, 0, chunk_ack_payload(0, 0).to_vec())).await;
    let mut frames = Vec::new();
    loop {
        let next = next_yjs(client).await;
        let body: Option<Value> = serde_json::from_slice(&next.payload).ok();
        let code = body.as_ref().and_then(|body| body["code"].as_str());
        if (next.kind, next.seq, next.document, code) == (FrameKind::Error, 0, bits(document), Some("transfer_order")) {
            return frames;
        }
        frames.push(next);
    }
}

/// Sends the update `update` with the counter `counter`, and asserts that the server took it (no frame came before the
/// end of its apply).
async fn send(client: &mut Client, document: &str, counter: u64, update: Vec<u8>) {
    client.send_yjs(&frame(FrameKind::Update, document, counter, update)).await;
    let frames = settle(client, document).await;
    assert!(frames.is_empty(), "a frame came for the update: {frames:?}");
}

/// Sends the update `update` with the counter `counter`, and gives the code of its `error`.
async fn refused(client: &mut Client, document: &str, counter: u64, update: Vec<u8>) -> String {
    client.send_yjs(&frame(FrameKind::Update, document, counter, update)).await;
    let frames = settle(client, document).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    error_code(&frames[0], counter)
}

/// The code of an `error` frame with the counter `counter`.
fn error_code(frame: &YjsFrame, counter: u64) -> String {
    assert_eq!((frame.kind, frame.seq), (FrameKind::Error, counter), "{frame:?}");
    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
    body["code"].as_str().unwrap().to_string()
}

/// Reads the `ack` of the counter `counter`, and gives its document sequence.
async fn ack(client: &mut Client, counter: u64) -> u64 {
    let ack = next_yjs(client).await;
    assert_eq!((ack.kind, ack.seq), (FrameKind::Ack, counter), "{ack:?}");
    read_ack(&ack.payload).unwrap()
}

/// Reads an `update` of the room, and gives its document sequence.
async fn broadcast(client: &mut Client) -> u64 {
    let update = next_yjs(client).await;
    assert_eq!(update.kind, FrameKind::Update, "{update:?}");
    update.seq
}

/// As [`broadcast`], for an `update` over `yjs.chunkBytes`: reads its chunks (spec 12.4), acks each one and gives the
/// document sequence.
async fn chunked_broadcast(client: &mut Client, document: &str) -> u64 {
    loop {
        let chunk = next_yjs(client).await;
        assert_eq!(chunk.kind, FrameKind::Chunk, "{chunk:?}");
        let (header, _) = ChunkHeader::read(&chunk.payload).unwrap();
        assert_eq!(header.inner, FrameKind::Update);
        let ack = chunk_ack_payload(header.transfer, header.index).to_vec();
        client.send_yjs(&frame(FrameKind::ChunkAck, document, 0, ack)).await;
        if header.index + 1 == header.count {
            return chunk.seq;
        }
    }
}

/// Sends `data` as the chunks of one `update` with the counter `seq`, `size` bytes each, and reads each `chunk_ack`.
async fn send_chunked(client: &mut Client, document: &str, seq: u64, transfer: u32, data: &[u8], size: usize) {
    let parts: Vec<&[u8]> = data.chunks(size).collect();
    let count = u32::try_from(parts.len()).unwrap();
    for (index, part) in parts.iter().enumerate() {
        let index = u32::try_from(index).unwrap();
        let header = ChunkHeader { inner: FrameKind::Update, transfer, index, count, total_bytes: u64::try_from(data.len()).unwrap() };
        client.send_yjs(&frame(FrameKind::Chunk, document, seq, header.write(part))).await;
        let chunk_ack = next_yjs(client).await;
        assert_eq!(chunk_ack.kind, FrameKind::ChunkAck, "{chunk_ack:?}");
        assert_eq!(read_chunk_ack(&chunk_ack.payload).unwrap(), (transfer, index));
    }
}

/// The rows of the log of `document`.
fn rows(server: &TestServer, document: &str) -> u64 {
    server.database.yjs_load(&DocumentId::from(document)).unwrap().log_rows
}

/// The state vector of the committed state of `document`, loaded from the store.
fn stored(server: &TestServer, document: &str) -> Vec<u8> {
    let loaded = server.database.yjs_load(&DocumentId::from(document)).unwrap();
    let log: Vec<Vec<u8>> = loaded.log.into_iter().map(|(_, data)| data).collect();
    let doc = YDoc::load(1, loaded.checkpoint.as_deref(), &log).unwrap();
    assert!(!doc.has_pending().unwrap(), "no row holds pending content");
    doc.state_vector().unwrap()
}

/// The text of the root `t` of the committed state of `document`, loaded from the store.
fn stored_text(server: &TestServer, document: &str) -> String {
    let loaded = server.database.yjs_load(&DocumentId::from(document)).unwrap();
    let log: Vec<Vec<u8>> = loaded.log.into_iter().map(|(_, data)| data).collect();
    let doc = YDoc::load(1, loaded.checkpoint.as_deref(), &log).unwrap();
    ferrobase_yjs::extract_text(&doc, &ferrobase_data::Extractor::Text("t".to_string())).unwrap()
}

/// The state vector of the document of the room of `document`.
fn in_room(server: &TestServer, document: &str) -> Vec<u8> {
    let room = server.hub.rooms().room(&DocumentId::from(document)).expect("the room is open");
    let state = room.encode_state().expect("the room is loaded");
    YDoc::load(1, Some(&state), &[]).unwrap().state_vector().unwrap()
}

/// The target of the document of the row `name`.
fn target(server: &TestServer, name: &str) -> DocTarget {
    server.database.yjs_target(&DocumentId::from(document_of(name))).unwrap()
}

/// The options of a server-code `apply` with full authority.
fn server_options() -> AppendOptions {
    AppendOptions { expect_seq: None, version_label: None, check_server_id: true, source: BatchSource::Server }
}

/// Appends `update` to `document` in the store, as the server and with no room (a commit whose notice has not come).
fn store_append(server: &TestServer, document: &str, update: Vec<u8>) -> u64 {
    let batch = AppendBatch {
        document: DocumentId::from(document),
        data: update,
        source: BatchSource::Server,
        expect_seq: None,
        version: None,
        database_id: None,
    };
    server.database.yjs_append(vec![batch]).unwrap()[0].outcome.unwrap()
}

/// The server id that a room of `server` takes at its load.
fn server_id(server: &TestServer) -> u64 {
    server_client_id(server.database.database_id().unwrap())
}

/// A server with the row `d1` of `collection` owned by alice, and two connections of alice that have its document open.
async fn two_clients(collection: &str, tune: impl FnOnce(&mut YjsLimits)) -> (TestServer, TestClock, String, Client, Client) {
    let (server, clock) = server_with(tune).await;
    insert(&server, collection, &["d1"], "alice");
    let document = document_of("d1");
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    open(&mut b, &document).await;
    (server, clock, document, a, b)
}

/// W1: no ack and no broadcast go out before the commit; after it the sender gets its ack and the other its update.
#[tokio::test]
async fn ack_and_broadcast_after_the_commit() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |_| {}).await;
    let gate = server.hub.rooms().hold_next_append();
    send(&mut a, &document, 5, item(A_ID, 0, None, "hi")).await;
    clock.advance(WINDOW);
    gate.reached().await;
    probe(&mut a).await;
    probe(&mut b).await;
    assert_eq!(rows(&server, &document), 0, "the append waits at the gate");
    gate.release();
    assert_eq!(ack(&mut a, 5).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
    probe(&mut a).await;
    assert_eq!(rows(&server, &document), 1);
}

/// W2: three updates in the window make one row and one broadcast.
#[tokio::test]
async fn a_batch_merges_updates_in_the_window() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |_| {}).await;
    send(&mut a, &document, 1, item(A_ID, 0, None, "a")).await;
    clock.advance(Duration::from_millis(5));
    send(&mut a, &document, 2, item(A_ID, 1, Some((A_ID, 0)), "b")).await;
    clock.advance(Duration::from_millis(5));
    send(&mut a, &document, 3, item(A_ID, 2, Some((A_ID, 1)), "c")).await;
    probe(&mut b).await;
    clock.advance(Duration::from_millis(10));
    for counter in 1..=3 {
        assert_eq!(ack(&mut a, counter).await, 1);
    }
    assert_eq!(broadcast(&mut b).await, 1);
    probe(&mut b).await;
    assert_eq!(rows(&server, &document), 1);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// W3: a read-only connection gets one `read_only` error, and its later updates are dropped with none; the owner
/// writes.
#[tokio::test]
async fn a_read_only_update_is_dropped_with_one_error() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "shared", &["d1"], "alice");
    let document = document_of("d1");
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert!(read_state_reply(&open(&mut bob, &document).await.payload).unwrap().read_only);
    open(&mut alice, &document).await;
    assert_eq!(refused(&mut bob, &document, 1, item(B_ID, 0, None, "x")).await, "read_only");
    send(&mut bob, &document, 2, item(B_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    probe(&mut bob).await;
    assert_eq!(rows(&server, &document), 0);
    // The twin: the owner writes.
    send(&mut alice, &document, 1, item(A_ID, 0, None, "y")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut alice, 1).await, 1);
    assert_eq!(broadcast(&mut bob).await, 1);
}

/// W4: a client update of a protected root is `protected_key`; another root passes.
#[tokio::test]
async fn a_protected_root_from_a_client_is_refused() {
    let (server, clock, document, mut a, mut b) = two_clients("guarded", |_| {}).await;
    assert_eq!(refused(&mut a, &document, 1, item_in("meta", A_ID, 0, None, "x")).await, "protected_key");
    clock.advance(WINDOW);
    probe(&mut b).await;
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
    send(&mut a, &document, 2, item_in("t", A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 2).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
}

/// W5: the batch of a user who lost the update right is `not_allowed`; the batch of another room in the same window
/// commits.
#[tokio::test]
async fn a_user_who_lost_the_right_is_refused_and_others_commit() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "shared", &["s1", "s2"], "alice");
    let (first, second) = (document_of("s1"), document_of("s2"));
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    open(&mut alice, &first).await;
    open(&mut alice, &second).await;
    open(&mut bob, &first).await;
    send(&mut alice, &first, 1, item(A_ID, 0, None, "x")).await;
    send(&mut alice, &second, 2, item(A_ID, 0, None, "y")).await;
    give(&server, "shared", "s1", "bob").await;
    assert!(role(&mut alice).await, "alice no longer edits s1");
    assert!(!role(&mut bob).await, "bob edits s1 now");
    clock.advance(WINDOW);
    // The frames of each document keep their order; the two documents' frames can mix.
    let mut frames = Vec::new();
    for _ in 0..4 {
        frames.push(next_yjs(&mut alice).await);
    }
    let (of_first, of_second): (Vec<YjsFrame>, Vec<YjsFrame>) = frames.into_iter().partition(|frame| frame.document == bits(&first));
    assert_eq!(of_first.len(), 3, "{of_first:?}");
    assert_eq!(error_code(&of_first[0], 1), "not_allowed");
    assert_eq!(of_first[1].kind, FrameKind::StateReply, "ruling 48: {:?}", of_first[1]);
    assert_eq!(error_code(&of_first[2], 0), "refused_read_only");
    assert_eq!((of_second[0].kind, read_ack(&of_second[0].payload).unwrap()), (FrameKind::Ack, 1), "{of_second:?}");
    probe(&mut bob).await;
    assert_eq!((rows(&server, &first), rows(&server, &second)), (0, 1));
    assert_eq!(stored(&server, &first), in_room(&server, &first), "the refused room rebuilt");
}

/// W6: a transaction that rolls back gives `storage`; the room's state is the store's, and the client sends again.
#[tokio::test]
async fn a_rollback_rebuilds_and_storage_is_sent() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |_| {}).await;
    server.database.mark_yjs_append_fault();
    send(&mut a, &document, 1, item(A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(error_code(&next_yjs(&mut a).await, 1), "storage");
    probe(&mut b).await;
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
    send(&mut a, &document, 2, item(A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 2).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
}

/// W7: a whole update over `yjs.maxUpdateBytes` is `update_too_large`, also a chunked one after the first diff; the first
/// update after a `state_reply`, through chunks, passes.
#[tokio::test]
async fn update_too_large_outside_the_first_diff() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |yjs| {
        yjs.max_update_bytes = 64;
        yjs.chunk_bytes = 100;
    })
    .await;
    let large = "x".repeat(120);
    assert_eq!(refused(&mut a, &document, 1, item(A_ID, 0, None, &large)).await, "update_too_large");
    // The twin: the first update of b after its state reply, through chunks.
    send_chunked(&mut b, &document, 1, 1, &item(B_ID, 0, None, &large), 100).await;
    assert!(settle(&mut b, &document).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut b, 1).await, 1);
    assert_eq!(chunked_broadcast(&mut a, &document).await, 1);
    // After the first diff, a chunked update over the bound is refused.
    send_chunked(&mut b, &document, 2, 2, &item(B_ID, 120, Some((B_ID, 119)), &large), 100).await;
    let frames = settle(&mut b, &document).await;
    assert_eq!(frames.len(), 1, "the chunked update after the first diff is refused: {frames:?}");
    assert_eq!(error_code(&frames[0], 2), "update_too_large");
    assert_eq!(rows(&server, &document), 1);
}

/// W8: an update that takes the state over `yjs.maxStateBytes` is `document_too_large`; one under it passes.
#[tokio::test]
async fn document_too_large() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |yjs| yjs.max_state_bytes = 60).await;
    send(&mut a, &document, 1, item(A_ID, 0, None, "short")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
    let long = "y".repeat(80);
    assert_eq!(refused(&mut a, &document, 2, item(A_ID, 5, Some((A_ID, 4)), &long)).await, "document_too_large");
    clock.advance(WINDOW);
    probe(&mut b).await;
    assert_eq!(rows(&server, &document), 1);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// W9: compaction runs while the client types: the acks keep their order, and a new client loads the same state.
#[tokio::test]
async fn compaction_during_constant_typing() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |yjs| yjs.compact_max_rows = 3).await;
    for counter in 0..8u64 {
        let origin = counter.checked_sub(1).map(|before| (A_ID, before));
        send(&mut a, &document, counter + 1, item(A_ID, counter, origin, "k")).await;
        clock.advance(WINDOW);
        assert_eq!(ack(&mut a, counter + 1).await, counter + 1, "the acks keep their order");
        assert_eq!(broadcast(&mut b).await, counter + 1);
    }
    let rooms = server.hub.rooms().clone();
    rooms.until("a compaction", |rooms| rooms.checkpoints() >= 2).await;
    let loaded = server.database.yjs_load(&DocumentId::from(document.as_str())).unwrap();
    assert!(loaded.checkpoint.is_some(), "a checkpoint was written");
    assert!(loaded.log_rows < 8, "the log was pruned: {}", loaded.log_rows);
    let mut c = Client::connect(server.port, &test_id("alice")).await;
    let reply = open(&mut c, &document).await;
    let parts = read_state_reply(&reply.payload).unwrap();
    assert_eq!(parts.state_vector, stored(&server, &document).as_slice());
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// W10: a room parks after the park time and writes a checkpoint of its log; a room with no log writes none.
#[tokio::test]
async fn park_writes_a_checkpoint() {
    let park = Duration::from_secs(60);
    let (server, clock) = server_with(|yjs| yjs.park_after = park).await;
    insert(&server, "docs", &["d1", "d2"], "alice");
    let (written, empty) = (document_of("d1"), document_of("d2"));
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &written).await;
    open(&mut a, &empty).await;
    send(&mut a, &written, 1, item(A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    a.send_yjs(&frame(FrameKind::Close, &written, 0, Vec::new())).await;
    a.send_yjs(&frame(FrameKind::Close, &empty, 0, Vec::new())).await;
    probe(&mut a).await;
    clock.advance(park);
    let rooms = server.hub.rooms().clone();
    rooms.until("the parks", |rooms| rooms.count() == 0 && rooms.checkpoints() == 1).await;
    let loaded = server.database.yjs_load(&DocumentId::from(written.as_str())).unwrap();
    assert!(loaded.checkpoint.is_some());
    assert_eq!(loaded.log_rows, 0, "the checkpoint pruned the log");
    assert!(server.database.yjs_load(&DocumentId::from(empty.as_str())).unwrap().checkpoint.is_none(), "an empty log writes none");
}

/// W11: a server append with a stale `expect_seq` is `Stale { seq }` and sends nothing; with the right one it commits.
#[tokio::test]
async fn server_append_with_a_stale_expect_seq() {
    let (server, _clock, document, mut a, _b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    let options = AppendOptions { expect_seq: Some(5), ..server_options() };
    let stale = rooms.server_append(&target(&server, "d1"), item(9, 0, None, "s"), options).await;
    assert_eq!(stale, Err(ServerAppendError::Stale { seq: 0 }));
    probe(&mut a).await;
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
    let options = AppendOptions { expect_seq: Some(0), ..server_options() };
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 0, None, "s"), options).await, Ok(1));
    assert_eq!(broadcast(&mut a).await, 1);
}

/// W12: a client update with a new block of the room's server id is `invalid_update`; another id commits, and a block of
/// the server id that the room holds is a duplicate that passes.
#[tokio::test]
async fn a_client_block_of_the_current_server_id_is_invalid_update() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let id = server_id(&server);
    store_append(&server, &document, item(id, 0, None, "s"));
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    open(&mut b, &document).await;
    assert_eq!(server.hub.rooms().server_id(&DocumentId::from(document.as_str())), Some(id));
    let (before, decodes) = (in_room(&server, &document), server.hub.rooms().decodes());
    assert_eq!(refused(&mut a, &document, 1, item(id, 1, Some((id, 0)), "n")).await, "invalid_update");
    assert_eq!(server.hub.rooms().decodes(), decodes, "refused by the scan, before the engine");
    clock.advance(WINDOW);
    probe(&mut b).await;
    assert_eq!((rows(&server, &document), in_room(&server, &document)), (1, before));
    // The twins: another id commits; the block that the room holds passes.
    send(&mut a, &document, 2, item(A_ID, 0, None, "c")).await;
    send(&mut a, &document, 3, item(id, 0, None, "s")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 2).await, 2);
    assert_eq!(ack(&mut a, 3).await, 2);
    assert_eq!(broadcast(&mut b).await, 2);
}

/// W14: a client id of `server_id + 2^53`, whole and through chunks, is `invalid_update` before any engine decode; a
/// client id below 2^53 commits.
#[tokio::test]
async fn a_client_id_of_2_pow_53_plus_the_server_id_is_refused_before_any_engine_decode() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |yjs| yjs.chunk_bytes = 16).await;
    let rooms = server.hub.rooms().clone();
    let id = server_id(&server) + (1 << 53);
    let decodes = rooms.decodes();
    assert_eq!(refused(&mut a, &document, 1, item(id, 0, None, "x")).await, "invalid_update");
    send_chunked(&mut a, &document, 2, 1, &item(id, 0, None, "xxxxxxxxxxxxxxxxxx"), 16).await;
    let frames = settle(&mut a, &document).await;
    assert_eq!(error_code(&frames[0], 2), "invalid_update");
    assert_eq!(rooms.decodes(), decodes, "no engine decode ran");
    clock.advance(WINDOW);
    probe(&mut b).await;
    assert_eq!(rows(&server, &document), 0);
    send(&mut a, &document, 3, item((1 << 53) - 1, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 3).await, 1);
    assert_eq!(chunked_broadcast(&mut b, &document).await, 1);
}

/// W15: a client delete of clocks of the server id beyond the room's state is `invalid_update` before any engine decode;
/// a delete of a server item that the room holds commits.
#[tokio::test]
async fn a_client_delete_beyond_the_state_of_the_server_id_is_invalid_update() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let id = server_id(&server);
    store_append(&server, &document, item(id, 0, None, "abc"));
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    open(&mut b, &document).await;
    let rooms = server.hub.rooms().clone();
    let (decodes, before) = (rooms.decodes(), in_room(&server, &document));
    assert_eq!(refused(&mut a, &document, 1, delete(id, 2, 5)).await, "invalid_update");
    assert_eq!(rooms.decodes(), decodes, "no engine decode ran");
    clock.advance(WINDOW);
    probe(&mut b).await;
    assert_eq!((rows(&server, &document), in_room(&server, &document)), (1, before));
    send(&mut a, &document, 2, delete(id, 1, 1)).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 2).await, 2);
    assert_eq!(broadcast(&mut b).await, 2);
}

/// W17: a server append with the source of a user who lost the update right is `NotAllowed`; before the change it
/// commits, and with the source of the server after it.
#[tokio::test]
async fn a_server_append_of_a_user_who_lost_the_right_is_not_allowed() {
    let (server, _clock, document, mut a, _b) = two_clients("shared", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    let as_alice = || AppendOptions { source: BatchSource::Users(vec![test_user(test_id("alice"), "user")]), ..server_options() };
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 0, None, "a"), as_alice()).await, Ok(1));
    assert_eq!(broadcast(&mut a).await, 1);
    give(&server, "shared", "d1", "bob").await;
    assert!(role(&mut a).await, "alice no longer edits d1");
    let before = in_room(&server, &document);
    let refused = rooms.server_append(&target(&server, "d1"), item(9, 1, Some((9, 0)), "b"), as_alice()).await;
    assert_eq!(refused, Err(ServerAppendError::NotAllowed));
    probe(&mut a).await;
    assert_eq!((rows(&server, &document), in_room(&server, &document)), (1, before));
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 1, Some((9, 0)), "b"), server_options()).await, Ok(2));
    assert_eq!(broadcast(&mut a).await, 2);
}

/// W20: an apply whose weight takes the applies over `yjs.applyBudgetBytes` is `server_busy` at once; sent again after
/// the first, it commits.
#[tokio::test]
async fn an_apply_over_the_budget_is_server_busy() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |yjs| yjs.apply_budget_bytes = 600).await;
    let rooms = server.hub.rooms().clone();
    let gate = rooms.hold_next_apply();
    a.send_yjs(&frame(FrameKind::Update, &document, 1, item(A_ID, 0, None, "a"))).await;
    gate.reached().await;
    assert_eq!(refused(&mut b, &document, 1, item(B_ID, 0, None, "b")).await, "server_busy");
    gate.release();
    assert!(settle(&mut a, &document).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
    send(&mut b, &document, 2, item(B_ID, 0, None, "b")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut b, 2).await, 2);
    assert_eq!(rows(&server, &document), 2);
}

/// W20, the pass twin: with room in the budget, the second apply waits for the first and both commit in one batch.
#[tokio::test]
async fn an_apply_under_the_budget_waits_and_commits() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |yjs| yjs.apply_budget_bytes = 1_000).await;
    let rooms = server.hub.rooms().clone();
    let gate = rooms.hold_next_apply();
    a.send_yjs(&frame(FrameKind::Update, &document, 1, item(A_ID, 0, None, "a"))).await;
    gate.reached().await;
    b.send_yjs(&frame(FrameKind::Update, &document, 1, item(B_ID, 0, None, "b"))).await;
    gate.release();
    assert!(settle(&mut a, &document).await.is_empty());
    assert!(settle(&mut b, &document).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    assert_eq!(ack(&mut b, 1).await, 1);
    assert_eq!(rows(&server, &document), 1);
}

/// W-pending: an update with a struct after a missing clock, and one that deletes missing clocks, are `invalid_update`
/// with no row; with held origins and ranges they commit. A server append whose origin never comes is `InvalidUpdate`,
/// and an honest client update then commits.
#[tokio::test]
async fn a_pending_update_is_refused_and_the_room_rebuilds() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |_| {}).await;
    assert_eq!(refused(&mut a, &document, 1, item(9, 2, Some((9, 1)), "z")).await, "invalid_update");
    assert_eq!(refused(&mut a, &document, 2, delete(9, 0, 1)).await, "invalid_update");
    clock.advance(WINDOW);
    probe(&mut b).await;
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
    send(&mut a, &document, 3, item(9, 0, None, "ab")).await;
    send(&mut a, &document, 4, delete(9, 0, 1)).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 3).await, 1);
    assert_eq!(ack(&mut a, 4).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
    let rooms = server.hub.rooms().clone();
    let pending = rooms.server_append(&target(&server, "d1"), item(10, 0, Some((12, 0)), "q"), server_options()).await;
    assert_eq!(pending, Err(ServerAppendError::InvalidUpdate));
    probe(&mut a).await;
    assert_eq!(rows(&server, &document), 1);
    send(&mut a, &document, 5, item(A_ID, 0, None, "h")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 5).await, 2);
    assert_eq!(broadcast(&mut b).await, 2);
}

/// W23: a server append whose origin is in content that the store committed with no notice yet: the room loads first
/// and the append commits. The twin: an origin in content that the room holds commits with no load.
#[tokio::test]
async fn a_server_append_after_a_transaction_reloads_first() {
    let (server, _clock, document, mut a, _b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    assert_eq!(rooms.loads(), 1);
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 0, None, "r"), server_options()).await, Ok(1));
    assert_eq!(broadcast(&mut a).await, 1);
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 1, Some((9, 0)), "s"), server_options()).await, Ok(2));
    assert_eq!(broadcast(&mut a).await, 2);
    assert_eq!(rooms.loads(), 1, "content that the room holds needs no load");
    store_append(&server, &document, item(11, 0, None, "t"));
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 2, Some((11, 0)), "u"), server_options()).await, Ok(4));
    assert_eq!(rooms.loads(), 2, "the room loaded first");
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// M2, N1: a join and the bookkeeping of a commit take the same lock. Whether the store has the commit before the join
/// copies the committed state or after, the reply and the updates after it hold each commit once, in order.
/// - The store commits after the copy: the reply is of the state before the commit, and the commit's update follows.
/// - The store commits before the copy, while the bookkeeping waits for the join's lock: the reply holds the commit,
///   and its update does not come again (the CI failure of `fa527c0ad`).
#[tokio::test]
async fn a_join_and_a_commit_do_not_cross() {
    for committed_first in [false, true] {
        let (server, clock) = server_with(|_| {}).await;
        insert(&server, "docs", &["d1"], "alice");
        let document = document_of("d1");
        let mut a = Client::connect(server.port, &test_id("alice")).await;
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        open(&mut a, &document).await;
        let rooms = server.hub.rooms().clone();
        let append = rooms.hold_next_append();
        let committed = rooms.hold_next_committed();
        send(&mut a, &document, 1, item(A_ID, 0, None, "x")).await;
        clock.advance(WINDOW);
        append.reached().await;
        let copy = rooms.hold_next_join_copy();
        b.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
        // The join holds the work lock at the copy.
        copy.reached().await;
        if committed_first {
            append.release();
            committed.reached().await;
            committed.release();
            copy.release();
        } else {
            copy.release();
        }
        let reply = next_yjs(&mut b).await;
        assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
        let seen = YDoc::new(99);
        seen.apply(read_state_reply(&reply.payload).unwrap().diff).unwrap();
        assert_eq!(reply.seq, u64::from(committed_first), "committed first {committed_first}: {reply:?}");
        if !committed_first {
            assert_eq!(seen.state_vector().unwrap(), vec![0], "the reply holds no content that is not committed");
            append.release();
            committed.reached().await;
            committed.release();
        }
        assert_eq!(ack(&mut a, 1).await, 1);
        let mut after = Vec::new();
        // The ack of `a` goes before the update to the other members, so a probe of `b` can be answered before that
        // update. The barrier is a later commit: the writer ends the bookkeeping of commit 1 before it commits the
        // update of `b`, and the frames of a room reach `b` in order, so all of commit 1 comes before the ack of `b`.
        let own = item(B_ID, 0, None, "y");
        b.send_yjs(&frame(FrameKind::Update, &document, 1, own.clone())).await;
        after.extend(settle(&mut b, &document).await);
        clock.advance(WINDOW);
        loop {
            let next = next_yjs(&mut b).await;
            if (next.kind, next.seq) == (FrameKind::Ack, 1) {
                break;
            }
            after.push(next);
        }
        seen.apply(&own).unwrap();
        let kinds: Vec<(FrameKind, u64)> = after.iter().map(|frame| (frame.kind, frame.seq)).collect();
        let expected: &[(FrameKind, u64)] = if committed_first { &[] } else { &[(FrameKind::Update, 1)] };
        assert_eq!(kinds, expected, "committed first {committed_first}: the commit comes once");
        for update in &after {
            seen.apply(&update.payload).unwrap();
        }
        assert_eq!(stored(&server, &document), seen.state_vector().unwrap(), "committed first {committed_first}");
    }
}

/// Final review I2: a join while a batch is in progress and the store holds a transaction append whose notice has not
/// come: the reply has the appended content, so the room must have it too. The joiner deletes it and the delete
/// commits.
#[tokio::test]
async fn a_join_ahead_of_the_room_loads_the_room_first() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    send(&mut a, &document, 1, item(A_ID, 0, None, "x")).await;
    let server_id = server_id(&server);
    store_append(&server, &document, item(server_id, 0, None, "r"));
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    let reply = open(&mut b, &document).await;
    let seen = YDoc::new(99);
    seen.apply(read_state_reply(&reply.payload).unwrap().diff).unwrap();
    assert_eq!(text_of(&seen), "r", "the reply holds the committed state of the store");
    send(&mut b, &document, 1, delete(server_id, 0, 1)).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 2);
    assert_eq!(ack(&mut b, 1).await, 2);
    assert_eq!(stored_text(&server, &document), "x");
}

/// Fix 7c review M1: a connection that joins between a transaction append and its notice gets the appended row in its
/// reply, and not again when the notice comes. A member that was there before gets the row from the notice.
#[tokio::test]
async fn a_join_before_the_notice_of_a_transaction_append_gets_its_row_once() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    let seq = store_append(&server, &document, item(server_id(&server), 0, None, "r"));
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    let reply = open(&mut b, &document).await;
    assert_eq!(reply.seq, seq, "{reply:?}");
    let seen = YDoc::new(99);
    seen.apply(read_state_reply(&reply.payload).unwrap().diff).unwrap();
    assert_eq!(text_of(&seen), "r", "the reply holds the appended row");
    let appended = ferrobase_data::yjs::Appended { document: DocumentId::from(document.as_str()), outcome: Ok(seq) };
    server.hub.rooms().store_notice(&[appended]);
    let update = next_yjs(&mut a).await;
    assert_eq!((update.kind, update.seq), (FrameKind::Update, seq), "the member before the join gets the row");
    // The writer sent the notice to each member before `a` got it, and runs it before the next batch: no frame of it
    // comes to `b` before the end of the apply of its update, nor before the ack of that update.
    send(&mut b, &document, 1, item(B_ID, 0, None, "y")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut b, 1).await, seq + 1, "the joiner does not get the row again");
}

/// Final review M2: a batch that commits over a transaction append whose notice has not come: the room loads after the
/// commit, so that it does not skip the append.
#[tokio::test]
async fn a_commit_over_a_transaction_append_loads_the_room() {
    let (server, clock, document, mut a, _b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    let gate = rooms.hold_next_append();
    send(&mut a, &document, 1, item(A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    gate.reached().await;
    store_append(&server, &document, item(11, 0, None, "t"));
    gate.release();
    assert_eq!(ack(&mut a, 1).await, 2);
    // The writer commits one after the other: at the ack of the next update, the first one's work has ended.
    send(&mut a, &document, 2, item(A_ID, 1, Some((A_ID, 0)), "y")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 2).await, 3);
    assert_eq!(in_room(&server, &document), stored(&server, &document), "the room holds the committed state");
}

/// Final review M1: a document that is gone when the server loads the appended rows for the members closes with
/// `unknown_document`, so that the client keeps its recoverable work.
#[tokio::test]
async fn a_gone_document_closes_with_unknown_document() {
    let (server, _clock, document, mut a, _b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    let seq = store_append(&server, &document, item(9, 0, None, "v"));
    rooms.lose_next_sent_load();
    rooms.store_notice(&[ferrobase_data::yjs::Appended { document: DocumentId::from(document.as_str()), outcome: Ok(seq) }]);
    let closed = next_yjs(&mut a).await;
    assert_eq!(closed.kind, FrameKind::Close, "{closed:?}");
    let body: Value = serde_json::from_slice(&closed.payload).unwrap();
    assert_eq!(body["code"], "unknown_document");
}

/// The text of one update of [`big`]: 1,000 bytes.
const BIG: usize = 1_000;

/// The size of the text of each update of the frame budget tests: three fit in the margin of the budget, four do not.
const HUGE: usize = 300_000;

/// The update `index` of a chain of updates of the client 9, each of [`HUGE`] bytes of text.
fn huge(index: u64) -> Vec<u8> {
    let origin = index.checked_sub(1).map(|last| (9, last * HUGE as u64 + HUGE as u64 - 1));
    item(9, index * HUGE as u64, origin, &"f".repeat(HUGE))
}

/// The limits of a frame budget a little over 1 MiB, with each update of [`huge`] in one frame.
fn small_frame_budget(limits: &mut YjsLimits) {
    limits.max_transfer_bytes = 2_000;
    limits.chunk_bytes = 400_000;
}

/// A server with that budget, the row `d1`, and two connections of alice that have its document open.
async fn small_bound() -> (TestServer, String, Client, Client) {
    let (server, _clock, document, a, b) = two_clients("docs", small_frame_budget).await;
    (server, document, a, b)
}

/// Appends the updates `range` of the chain of [`huge`] to `d1` as server code.
async fn append_range(server: &TestServer, range: std::ops::Range<u64>) {
    let rooms = server.hub.rooms().clone();
    for index in range {
        assert_eq!(rooms.server_append(&target(server, "d1"), huge(index), server_options()).await, Ok(index + 1));
    }
}

/// Appends the first `count` updates of the chain of [`huge`] to `d1` as server code, then one small update; `reader` gets
/// each one. The writer commits one after the other, so at the answer of the small one the frames of the others are sent.
async fn append_big(server: &TestServer, reader: &mut Client, count: u64) {
    let rooms = server.hub.rooms().clone();
    let updates = (0..count).map(huge).chain([item(11, 0, None, "p")]);
    for (seq, update) in (1..).zip(updates) {
        assert_eq!(rooms.server_append(&target(server, "d1"), update, server_options()).await, Ok(seq));
        assert_eq!(broadcast(reader).await, seq);
    }
}

/// Ruling 85: a slow reader whose frames pass the frame budget is closed with `fell_behind`; the other member gets all.
/// The twin: under the budget the slow reader gets all.
#[tokio::test]
async fn a_slow_reader_past_the_byte_bound_falls_behind() {
    for (count, kept) in [(3, true), (5, false)] {
        let (server, _document, mut a, mut b) = small_bound().await;
        // B's task waits at the gate of its next client frame, so it does not read the frames of the room.
        let hold = server.hub.hold_frame_handles().await;
        b.send(json!({"t": "ping"})).await;
        server.hub.clone().until("the ping waits at the gate", |hub| hub.frames_at_handle() == 1).await;
        append_big(&server, &mut a, count).await;
        assert_eq!(server.hub.connection_count(), if kept { 2 } else { 1 }, "{count} updates");
        if kept {
            drop(hold);
            let mut seen = Vec::new();
            while seen.len() < 4 {
                match b.next_frame().await {
                    Frame::Binary(update) => seen.push(update.seq),
                    Frame::Json(message) => assert!(message["t"] == "pong" || message["t"] == "commit", "{message}"),
                }
            }
            assert_eq!(seen, [1, 2, 3, 4]);
        } else {
            drop(hold);
            let (frames, code) = b.frames_until_close().await;
            assert_eq!(code, Some(1013), "{frames:?}");
        }
    }
}

/// Ruling 83: the frames that the connection holds behind a `state_reply` count against the same bound.
#[tokio::test]
async fn the_held_frames_of_an_open_count_against_the_byte_bound() {
    for (count, kept) in [(3, true), (5, false)] {
        let (server, document, mut a, _b) = small_bound().await;
        let rooms = server.hub.rooms().clone();
        let mut c = Client::connect(server.port, &test_id("alice")).await;
        let gate = rooms.hold_next_open_answer();
        c.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
        gate.reached().await;
        append_big(&server, &mut a, count).await;
        assert_eq!(server.hub.connection_count(), if kept { 3 } else { 2 }, "{count} updates");
        gate.release();
        if kept {
            assert_eq!(next_yjs(&mut c).await.kind, FrameKind::StateReply);
            for seq in 1..=count + 1 {
                assert_eq!(broadcast(&mut c).await, seq);
            }
        } else {
            let (frames, code) = c.frames_until_close().await;
            assert_eq!(code, Some(1013), "{frames:?}");
        }
    }
}

/// Ruling 85: a transfer does not take from the frame budget, so a reader with a large transfer open gets the room frames
/// of its other documents. The frame budget here is 2,200 bytes and the transfers 2,500.
#[tokio::test]
async fn a_reader_with_a_transfer_open_gets_room_frames() {
    let (server, _clock) = server_with(|limits| {
        chunked_replies(limits, 2_500, 1_100);
        limits.chunk_bytes = 800;
    })
    .await;
    let documents = large_documents(&server, 4);
    insert(&server, "docs", &["small"], "alice");
    let small = document_of("small");
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &small).await;
    // Transfers of 1,000 bytes and no `chunk_ack`: with one budget for all, four of them leave less than one frame.
    for (answered, document) in (2..).zip(&documents) {
        b.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
        server.hub.rooms().until("the open is answered", |rooms| rooms.answered_opens() >= answered).await;
    }
    let first = before_pong(&mut b).await;
    assert!(!first.is_empty(), "a transfer is open");
    let rooms = server.hub.rooms().clone();
    let update = item(12, 0, None, &"g".repeat(700));
    assert_eq!(rooms.server_append(&target(&server, "small"), update, server_options()).await, Ok(1));
    let frame = next_yjs(&mut b).await;
    assert_eq!((frame.kind, frame.document, frame.seq), (FrameKind::Update, bits(&small), 1));
}

/// Ruling 85: a room update that goes in chunks and does not fit in the transfer budget waits, with the later frames of
/// its document, and goes out when a transfer ends. The connection is not closed.
#[tokio::test]
async fn a_large_room_update_waits_for_the_transfer_budget() {
    let (server, _clock) = server_with(|limits| chunked_replies(limits, 1_500, 1_100)).await;
    let documents = large_documents(&server, 1);
    insert(&server, "docs", &["small"], "alice");
    let small = document_of("small");
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &small).await;
    b.send_yjs(&frame(FrameKind::StateRequest, &documents[0], 0, vec![0])).await;
    let mut chunk = next_yjs(&mut b).await;
    let rooms = server.hub.rooms().clone();
    let target = target(&server, "small");
    assert_eq!(rooms.server_append(&target, item(12, 0, None, &"g".repeat(1_000)), server_options()).await, Ok(1));
    assert_eq!(rooms.server_append(&target, item(13, 0, None, "p"), server_options()).await, Ok(2));
    probe(&mut b).await;
    while !acknowledge(&mut b, &chunk).await.1 {
        chunk = next_yjs(&mut b).await;
    }
    assert_eq!(chunked_broadcast(&mut b, &small).await, 1);
    assert_eq!(broadcast(&mut b).await, 2);
    assert_eq!(server.hub.connection_count(), 1);
}

/// Ruling 85: a reply that is larger than the transfer budget goes when no other transfer holds bytes, and never waits
/// with no end.
#[tokio::test]
async fn a_reply_larger_than_the_transfer_budget_goes_alone() {
    let (server, _clock) = server_with(|limits| chunked_replies(limits, 500, 1_100)).await;
    let documents = large_documents(&server, 1);
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    b.send_yjs(&frame(FrameKind::StateRequest, &documents[0], 0, vec![0])).await;
    server.hub.rooms().until("the open is answered", |rooms| rooms.answered_opens() >= 1).await;
    let frames = before_pong(&mut b).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
}

/// Ruling 85: one `state_reply` of a connection is built at a time, and the other opens wait in order. They count as
/// documents of the connection. The twin: with one place more the third one waits too.
#[tokio::test]
async fn one_state_reply_is_built_at_a_time() {
    for (most, kept) in [(3, true), (2, false)] {
        let (server, _clock) = server_with(|limits| limits.max_documents_per_connection = most).await;
        for name in ["d1", "d2", "d3"] {
            insert(&server, "docs", &[name], "alice");
        }
        let rooms = server.hub.rooms().clone();
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        let gate = rooms.hold_next_open_answer();
        b.send_yjs(&frame(FrameKind::StateRequest, &document_of("d1"), 0, vec![0])).await;
        gate.reached().await;
        for name in ["d2", "d3"] {
            b.send_yjs(&frame(FrameKind::StateRequest, &document_of(name), 0, vec![0])).await;
        }
        let refused = before_pong(&mut b).await;
        assert_eq!(rooms.peak_opens(), 1, "the opens that ran at one time");
        assert_eq!(refused.len(), usize::from(!kept), "{refused:?}");
        for closed in &refused {
            let body: Value = serde_json::from_slice(&closed.payload).unwrap();
            assert_eq!((closed.document, &body["code"]), (bits(&document_of("d3")), &json!("too_many_documents")));
        }
        gate.release();
        for name in ["d1", "d2", "d3"].into_iter().take(most) {
            let reply = next_yjs(&mut b).await;
            assert_eq!((reply.kind, reply.document), (FrameKind::StateReply, bits(&document_of(name))));
        }
        // Nothing of a refused document waits: the next reply is the one of a new request.
        b.send_yjs(&frame(FrameKind::StateRequest, &document_of("d1"), 0, vec![0])).await;
        let again = next_yjs(&mut b).await;
        assert_eq!((again.kind, again.document), (FrameKind::StateReply, bits(&document_of("d1"))));
    }
}

/// Ruling 84: the frames that are on their way to the socket count against the bound until their send ends. The twin:
/// under the bound the connection gets all.
#[tokio::test]
async fn frames_on_their_way_to_the_socket_count_against_the_byte_bound() {
    for (count, kept) in [(3, true), (4, false)] {
        let (server, _clock) = server_with(small_frame_budget).await;
        insert(&server, "docs", &["d1"], "alice");
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        open(&mut b, &document_of("d1")).await;
        let sends = server.hub.hold_binary_sends().await;
        append_range(&server, 0..1).await;
        server.hub.clone().until("the first frame is on its way", |hub| hub.binary_sends_held() == 1).await;
        append_range(&server, 1..count).await;
        // The writer commits one after the other: at this answer the frames of the others are sent.
        let rooms = server.hub.rooms().clone();
        assert_eq!(rooms.server_append(&target(&server, "d1"), item(11, 0, None, "p"), server_options()).await, Ok(count + 1));
        assert_eq!(server.hub.connection_count(), usize::from(kept), "{count} updates");
        drop(sends);
        if kept {
            for seq in 1..=count + 1 {
                assert_eq!(broadcast(&mut b).await, seq);
            }
        } else {
            let (frames, code) = b.frames_until_close().await;
            assert_eq!(code, Some(1013), "{frames:?}");
        }
    }
}

/// The rows `d0` to `d<count - 1>` of alice, each with a text of [`BIG`] bytes in the store; their documents.
fn large_documents(server: &TestServer, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| {
            let name = format!("d{index}");
            insert(server, "docs", &[&name], "alice");
            let document = document_of(&name);
            store_append(server, &document, item(11, 0, None, &"f".repeat(BIG)));
            document
        })
        .collect()
}

/// The limits of chunked state replies, one chunk at a time, with a transfer budget of `state` bytes and
/// `yjs.maxTransferBytes` of `transfer`.
fn chunked_replies(limits: &mut YjsLimits, state: u64, transfer: u64) {
    limits.max_state_bytes = state;
    limits.max_transfer_bytes = transfer;
    limits.chunk_bytes = 100;
    limits.chunk_window = 1;
    limits.rate_burst = 10_000;
}

/// Acknowledges `chunk` of a `state_reply`; gives the bytes of its transfer and true for the last chunk.
async fn acknowledge(client: &mut Client, chunk: &YjsFrame) -> (u64, bool) {
    assert_eq!(chunk.kind, FrameKind::Chunk, "{chunk:?}");
    let (header, _) = ChunkHeader::read(&chunk.payload).unwrap();
    assert_eq!(header.inner, FrameKind::StateReply);
    let ack = chunk_ack_payload(header.transfer, header.index).to_vec();
    client.send_yjs(&frame(FrameKind::ChunkAck, ulid_text(chunk.document).as_str(), 0, ack)).await;
    (header.total_bytes, header.index + 1 == header.count)
}

/// Ruling 84: the state replies of a client that is slow to acknowledge them hold at most the byte bound. A reply past it
/// waits, the connection is not closed, and each one goes out as the client acknowledges.
#[tokio::test]
async fn large_state_replies_of_a_slow_client_hold_at_most_the_byte_bound() {
    const BOUND: u64 = 2_000;
    let (server, _clock) = server_with(|limits| chunked_replies(limits, 2_000, 1_500)).await;
    let documents = large_documents(&server, 32);
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    for document in &documents {
        b.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    }
    server.hub.rooms().until("each open is answered", |rooms| rooms.answered_opens() >= 32).await;
    let mut queue: VecDeque<YjsFrame> = before_pong(&mut b).await.into();
    // The bytes of the transfers that started and did not end.
    let mut held: HashMap<[u8; 16], u64> = HashMap::new();
    let mut done = HashSet::new();
    while done.len() < documents.len() {
        let chunk = match queue.pop_front() {
            Some(chunk) => chunk,
            None => next_yjs(&mut b).await,
        };
        let (header, _) = ChunkHeader::read(&chunk.payload).unwrap();
        held.insert(chunk.document, header.total_bytes);
        let total: u64 =
            held.values().sum::<u64>() + queue.iter().filter(|other| !held.contains_key(&other.document)).map(total_of).sum::<u64>();
        assert!(total <= BOUND, "{total} bytes of state replies are held");
        if acknowledge(&mut b, &chunk).await.1 {
            held.remove(&chunk.document);
            assert!(done.insert(chunk.document));
        }
    }
    probe(&mut b).await;
    assert_eq!(server.hub.connection_count(), 1);
}

/// The bytes of the transfer of a chunk.
fn total_of(chunk: &YjsFrame) -> u64 {
    ChunkHeader::read(&chunk.payload).unwrap().0.total_bytes
}

/// Ruling 84: a second transfer that would pass the bound waits, and goes out after the first one ended. A third one that
/// would fit does not go before it.
#[tokio::test]
async fn a_second_transfer_waits_for_the_first_one() {
    let (server, _clock) = server_with(|limits| chunked_replies(limits, 1_500, 100)).await;
    let documents = large_documents(&server, 2);
    insert(&server, "docs", &["small"], "alice");
    let small = document_of("small");
    store_append(&server, &small, item(11, 0, None, &"f".repeat(300)));
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    b.send_yjs(&frame(FrameKind::StateRequest, &documents[0], 0, vec![0])).await;
    let mut first = next_yjs(&mut b).await;
    for (document, answered) in [(&documents[1], 2), (&small, 3)] {
        b.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
        server.hub.rooms().until("the open is answered", |rooms| rooms.answered_opens() >= answered).await;
        probe(&mut b).await;
    }
    while !acknowledge(&mut b, &first).await.1 {
        first = next_yjs(&mut b).await;
        assert_eq!(first.document, bits(&documents[0]), "{first:?}");
    }
    let (mut started, mut ended) = (Vec::new(), 0);
    while ended < 2 {
        let chunk = next_yjs(&mut b).await;
        if !started.contains(&chunk.document) {
            started.push(chunk.document);
        }
        ended += usize::from(acknowledge(&mut b, &chunk).await.1);
    }
    assert_eq!(started, [bits(&documents[1]), bits(&small)]);
    probe(&mut b).await;
}

/// Final re-review 2 (I1): the client frames that wait for the opens and the updates of a connection hold at most
/// `yjs.maxTransferBytes` in all. A frame past it gets `rate_limited` and is not kept. The twin: under the bound each one
/// is applied, in order.
#[tokio::test]
async fn the_client_frames_that_wait_hold_at_most_max_transfer_bytes() {
    for (transfer, kept) in [(1_000, true), (500, false)] {
        let (server, clock) = server_with(|limits| chunked_replies(limits, 1_500, transfer)).await;
        let documents = large_documents(&server, 3);
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        b.send_yjs(&frame(FrameKind::StateRequest, &documents[0], 0, vec![0])).await;
        let first = next_yjs(&mut b).await;
        for (document, answered) in [(&documents[1], 2), (&documents[2], 3)] {
            b.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
            server.hub.rooms().until("the open is answered", |rooms| rooms.answered_opens() >= answered).await;
        }
        // The two replies wait for the transfer budget. Each update frame is about 135 bytes: the four are over 500.
        for (client, document, seq) in [(20, 1, 1), (21, 2, 1), (22, 1, 2), (23, 2, 2)] {
            let update = item(client, 0, None, &"g".repeat(100));
            b.send_yjs(&frame(FrameKind::Update, &documents[document], seq, update)).await;
        }
        let refused = before_pong(&mut b).await;
        assert_eq!(refused.len(), usize::from(!kept), "{refused:?}");
        for error in &refused {
            assert_eq!((error.document, error_code(error, 2)), (bits(&documents[2]), "rate_limited".to_string()));
        }
        let (mut replies, mut chunk) = (0, first);
        loop {
            replies += usize::from(acknowledge(&mut b, &chunk).await.1);
            if replies == 3 {
                break;
            }
            chunk = next_yjs(&mut b).await;
        }
        for document in &documents[1..] {
            assert!(settle(&mut b, document).await.is_empty());
        }
        clock.advance(WINDOW);
        let mut applied: HashMap<[u8; 16], Vec<u64>> = HashMap::new();
        for _ in 0..3 + usize::from(kept) {
            let ack = next_yjs(&mut b).await;
            assert_eq!(ack.kind, FrameKind::Ack, "{ack:?}");
            applied.entry(ack.document).or_default().push(ack.seq);
        }
        assert_eq!(applied[&bits(&documents[1])], [1, 2]);
        assert_eq!(applied[&bits(&documents[2])], if kept { vec![1, 2] } else { vec![1] });
        probe(&mut b).await;
    }
}

/// Ruling 87: the bytes of an update that the server applies, single or reassembled, count against the same
/// `yjs.maxTransferBytes` as the frames that wait, until the apply ends. A frame past it gets `rate_limited`: an update
/// of another document, the first chunk of a transfer, and a frame that would wait behind the apply. The twin: under the
/// bound the other update is applied; after the apply ends, the refused one is.
#[tokio::test]
async fn the_bytes_of_an_update_that_is_applied_count_against_the_inbound_bound() {
    for (chunked, most, kept) in [(false, 1_000, true), (false, 400, false), (true, 1_000, true), (true, 400, false)] {
        let (server, _clock) = server_with(|limits| {
            limits.max_transfer_bytes = most;
            limits.rate_burst = 10_000;
        })
        .await;
        insert(&server, "docs", &["d1"], "alice");
        insert(&server, "docs", &["d2"], "alice");
        let (first, second) = (document_of("d1"), document_of("d2"));
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        open(&mut b, &first).await;
        open(&mut b, &second).await;
        let [one, two] = [20, 21].map(|client| item(client, 0, None, &"g".repeat(200)));
        let gate = server.hub.rooms().hold_next_apply();
        if chunked {
            send_chunked(&mut b, &first, 1, 1, &one, 100).await;
        } else {
            b.send_yjs(&frame(FrameKind::Update, &first, 1, one.clone())).await;
        }
        gate.reached().await;
        b.send_yjs(&frame(FrameKind::Update, &second, 1, two.clone())).await;
        // A refusal goes at once, so it comes before the pong.
        let frames = before_pong(&mut b).await;
        assert_eq!(frames.len(), usize::from(!kept), "chunked {chunked}, bound {most}: {frames:?}");
        if !kept {
            assert_eq!(error_code(&frames[0], 1), "rate_limited");
            let total = u64::try_from(two.len()).unwrap();
            let header = ChunkHeader { inner: FrameKind::Update, transfer: 2, index: 0, count: 1, total_bytes: total };
            b.send_yjs(&frame(FrameKind::Chunk, &second, 2, header.write(&two))).await;
            let frames = before_pong(&mut b).await;
            assert_eq!(frames.len(), 1, "{frames:?}");
            assert_eq!(error_code(&frames[0], 2), "rate_limited");
            b.send_yjs(&frame(FrameKind::Update, &first, 3, two.clone())).await;
            let frames = before_pong(&mut b).await;
            assert_eq!(frames.len(), 1, "{frames:?}");
            assert_eq!(error_code(&frames[0], 3), "rate_limited");
        }
        gate.release();
        assert!(settle(&mut b, &first).await.is_empty());
        if !kept {
            send(&mut b, &second, 4, two).await;
        }
    }
}

/// Ruling 88: a `close` and a `chunk_ack` are exempt from the inbound bound. With the bound full, both wait for the
/// open of their document with no error, and after the reply the document closes.
#[tokio::test]
async fn a_close_and_a_chunk_ack_wait_at_a_full_inbound_bound() {
    let (server, _clock) = server_with(|limits| limits.max_transfer_bytes = 240).await;
    insert(&server, "docs", &["d1"], "alice");
    insert(&server, "docs", &["d2"], "alice");
    let (first, second) = (document_of("d1"), document_of("d2"));
    let rooms = server.hub.rooms().clone();
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &second).await;
    // The held apply of `d2` fills the bound.
    let apply = rooms.hold_next_apply();
    b.send_yjs(&frame(FrameKind::Update, &second, 1, item(20, 0, None, &"g".repeat(200)))).await;
    apply.reached().await;
    let answer = rooms.hold_next_open_answer();
    b.send_yjs(&frame(FrameKind::StateRequest, &first, 0, vec![0])).await;
    answer.reached().await;
    b.send_yjs(&frame(FrameKind::ChunkAck, &first, 0, chunk_ack_payload(0, 0).to_vec())).await;
    b.send_yjs(&frame(FrameKind::Close, &first, 0, Vec::new())).await;
    let refused = before_pong(&mut b).await;
    assert!(refused.is_empty(), "{refused:?}");
    answer.release();
    assert_eq!(next_yjs(&mut b).await.kind, FrameKind::StateReply);
    assert_eq!(error_code(&next_yjs(&mut b).await, 0), "transfer_order");
    probe(&mut b).await;
    let room = rooms.room(&DocumentId::from(first.as_str())).expect("the room is loaded");
    assert_eq!(room.connections(), 0, "the document closed");
    apply.release();
}

/// Ruling 88: a chunk of a running transfer that waits behind an apply counts one time only, as its transfer declared its
/// bytes. A chunk past the declared bytes counts.
#[tokio::test]
async fn a_waiting_chunk_of_a_running_transfer_counts_one_time() {
    let (server, _clock) = server_with(|limits| limits.max_transfer_bytes = 300).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &document).await;
    let data = item(21, 0, None, &"g".repeat(200));
    let parts: Vec<&[u8]> = data.chunks(data.len().div_ceil(2)).collect();
    let total = u64::try_from(data.len()).unwrap();
    let chunk = |index: u32| {
        let header = ChunkHeader { inner: FrameKind::Update, transfer: 1, index, count: 2, total_bytes: total };
        frame(FrameKind::Chunk, &document, 2, header.write(parts[index as usize]))
    };
    b.send_yjs(&chunk(0)).await;
    assert_eq!(next_yjs(&mut b).await.kind, FrameKind::ChunkAck);
    let gate = server.hub.rooms().hold_next_apply();
    b.send_yjs(&frame(FrameKind::Update, &document, 1, item(22, 0, None, "p"))).await;
    gate.reached().await;
    b.send_yjs(&chunk(1)).await;
    let refused = before_pong(&mut b).await;
    assert!(refused.is_empty(), "{refused:?}");
    b.send_yjs(&chunk(1)).await;
    let refused = before_pong(&mut b).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(error_code(&refused[0], 2), "rate_limited");
    gate.release();
    let frames = settle(&mut b, &document).await;
    let kinds: Vec<FrameKind> = frames.iter().map(|frame| frame.kind).collect();
    assert_eq!(kinds, [FrameKind::ChunkAck], "{frames:?}");
}

/// Re-review 3 I1: the frames of a line that drains at the end of its open stay counted until they run. A chunk 0 in the
/// line, followed by updates, gets `rate_limited` when the updates after it and its declared bytes pass the bound.
#[tokio::test]
async fn a_chunk_0_of_a_draining_line_counts_the_frames_after_it() {
    let data = item(21, 0, None, &"g".repeat(200));
    let half = data.len().div_ceil(2);
    let total = u64::try_from(data.len()).unwrap();
    let header = ChunkHeader { inner: FrameKind::Update, transfer: 1, index: 0, count: 2, total_bytes: total };
    let cost = |frame: &YjsFrame| u64::try_from(frame.payload.len() + HEADER_BYTES).unwrap();
    let document = document_of("d1");
    let chunk = frame(FrameKind::Chunk, &document, 1, header.write(&data[..half]));
    let updates = [2, 3].map(|seq| frame(FrameKind::Update, &document, seq, item(20 + seq, 0, None, &"h".repeat(200))));
    let after = updates.iter().map(cost).sum::<u64>();
    // The line fits the bound exactly; the updates after the chunk and its declared bytes do not.
    let line = cost(&chunk) + after;
    assert!(after + total > line);
    let (server, _clock) = server_with(|limits| limits.max_transfer_bytes = line).await;
    insert(&server, "docs", &["d1"], "alice");
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    let answer = server.hub.rooms().hold_next_open_answer();
    b.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    answer.reached().await;
    b.send_yjs(&chunk).await;
    for update in &updates {
        b.send_yjs(update).await;
    }
    let refused = before_pong(&mut b).await;
    assert!(refused.is_empty(), "the line fits: {refused:?}");
    answer.release();
    assert_eq!(next_yjs(&mut b).await.kind, FrameKind::StateReply);
    let frames = settle(&mut b, &document).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(error_code(&frames[0], 1), "rate_limited");
}

/// Re-review 4 M1: when a chunk 0 runs from a line that drains, the later chunks of its transfer in that line count one
/// time, inside its declared bytes (ruling 88). With the bound just over the transfer, the transfer is accepted.
#[tokio::test]
async fn the_later_chunks_of_a_draining_chunk_0_count_one_time() {
    let data = item(21, 0, None, &"g".repeat(200));
    let parts: Vec<&[u8]> = data.chunks(data.len().div_ceil(2)).collect();
    let total = u64::try_from(data.len()).unwrap();
    let cost = |frame: &YjsFrame| u64::try_from(frame.payload.len() + HEADER_BYTES).unwrap();
    let document = document_of("d1");
    let chunks: Vec<YjsFrame> = (0..2_u32)
        .map(|index| {
            let header = ChunkHeader { inner: FrameKind::Update, transfer: 1, index, count: 2, total_bytes: total };
            frame(FrameKind::Chunk, &document, 2, header.write(parts[index as usize]))
        })
        .collect();
    let small = frame(FrameKind::Update, &document, 1, item(22, 0, None, "p"));
    // The apply and the line fit exactly. Counted at full size, the second chunk and the transfer do not.
    let bound = cost(&small) + chunks.iter().map(cost).sum::<u64>();
    assert!(cost(&chunks[1]) + total > bound);
    let (server, _clock) = server_with(|limits| limits.max_transfer_bytes = bound).await;
    insert(&server, "docs", &["d1"], "alice");
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &document).await;
    let gate = server.hub.rooms().hold_next_apply();
    b.send_yjs(&small).await;
    gate.reached().await;
    for chunk in &chunks {
        b.send_yjs(chunk).await;
    }
    let refused = before_pong(&mut b).await;
    assert!(refused.is_empty(), "the line fits: {refused:?}");
    gate.release();
    let frames = settle(&mut b, &document).await;
    let kinds: Vec<FrameKind> = frames.iter().map(|frame| frame.kind).collect();
    assert_eq!(kinds, [FrameKind::ChunkAck, FrameKind::ChunkAck], "{frames:?}");
}

/// Re-review 3 M1: a transfer over `yjs.maxTransferBytes` is `transfer_too_large`, also while other bytes count against
/// the inbound bound. The twin: with nothing counted, the same code.
#[tokio::test]
async fn an_oversize_transfer_is_too_large_at_any_inbound_bytes() {
    let (server, _clock) = server_with(|limits| limits.max_transfer_bytes = 240).await;
    insert(&server, "docs", &["d1"], "alice");
    insert(&server, "docs", &["d2"], "alice");
    let (first, second) = (document_of("d1"), document_of("d2"));
    let rooms = server.hub.rooms().clone();
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &first).await;
    open(&mut b, &second).await;
    let oversize = ChunkHeader { inner: FrameKind::Update, transfer: 1, index: 0, count: 1, total_bytes: 241 };
    let chunk = frame(FrameKind::Chunk, &first, 2, oversize.write(&[0; 10]));
    b.send_yjs(&chunk).await;
    let frames = before_pong(&mut b).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(error_code(&frames[0], 2), "transfer_too_large", "with nothing counted");
    // The held apply of `d2` counts against the bound.
    let apply = rooms.hold_next_apply();
    b.send_yjs(&frame(FrameKind::Update, &second, 1, item(20, 0, None, &"g".repeat(200)))).await;
    apply.reached().await;
    b.send_yjs(&chunk).await;
    let frames = before_pong(&mut b).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(error_code(&frames[0], 2), "transfer_too_large", "with an apply counted");
    apply.release();
    assert!(settle(&mut b, &second).await.is_empty());
}

/// Ruling 87: an apply that ends with an error gives its bytes back too.
#[tokio::test]
async fn a_refused_update_gives_back_its_bytes_of_the_inbound_bound() {
    let (server, _clock) = server_with(|limits| limits.max_transfer_bytes = 400).await;
    insert(&server, "docs", &["d1"], "alice");
    insert(&server, "docs", &["d2"], "alice");
    let (first, second) = (document_of("d1"), document_of("d2"));
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &first).await;
    open(&mut b, &second).await;
    assert_eq!(refused(&mut b, &first, 1, vec![0xff; 200]).await, "invalid_update");
    send(&mut b, &second, 1, item(21, 0, None, &"g".repeat(200))).await;
}

/// Final re-review 2 (Item 2): two room updates of `yjs.maxTransferBytes` fit in the frame budget.
#[tokio::test]
async fn two_maximal_room_updates_fit_in_the_frame_budget() {
    let text = "g".repeat(100_000);
    let updates = [item(12, 0, None, &text), item(13, 0, None, &text)];
    let most = u64::try_from(updates[0].len()).unwrap();
    let (server, _clock) = server_with(|limits| limits.max_transfer_bytes = most).await;
    insert(&server, "docs", &["small"], "alice");
    let small = document_of("small");
    let rooms = server.hub.rooms().clone();
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    let gate = rooms.hold_next_open_answer();
    b.send_yjs(&frame(FrameKind::StateRequest, &small, 0, vec![0])).await;
    gate.reached().await;
    let target = target(&server, "small");
    for (seq, update) in (1..).zip(updates) {
        assert_eq!(rooms.server_append(&target, update, server_options()).await, Ok(seq));
    }
    gate.release();
    assert_eq!(next_yjs(&mut b).await.kind, FrameKind::StateReply);
    assert_eq!(broadcast(&mut b).await, 1);
    assert_eq!(broadcast(&mut b).await, 2);
}

/// Final re-review 2 (M1): a large room `update` does not take the transfer budget from a reply that waited and runs
/// again, neither one that comes then nor one that waited behind the reply.
#[tokio::test]
async fn a_large_update_does_not_take_the_budget_of_a_resumed_reply() {
    for waits_before in [false, true] {
        let (server, _clock) = server_with(|limits| chunked_replies(limits, 1_500, 1_100)).await;
        let documents = large_documents(&server, 2);
        insert(&server, "docs", &["small"], "alice");
        let small = document_of("small");
        let rooms = server.hub.rooms().clone();
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        open(&mut b, &small).await;
        b.send_yjs(&frame(FrameKind::StateRequest, &documents[0], 0, vec![0])).await;
        let mut chunk = next_yjs(&mut b).await;
        b.send_yjs(&frame(FrameKind::StateRequest, &documents[1], 0, vec![0])).await;
        rooms.until("the open is answered", |rooms| rooms.answered_opens() >= 3).await;
        probe(&mut b).await;
        let target = target(&server, "small");
        let update = item(12, 0, None, &"g".repeat(1_000));
        if waits_before {
            assert_eq!(rooms.server_append(&target, update.clone(), server_options()).await, Ok(1));
            probe(&mut b).await;
        }
        // The resumed open of the second document waits before it takes the budget.
        let gate = rooms.hold_next_join();
        while !acknowledge(&mut b, &chunk).await.1 {
            chunk = next_yjs(&mut b).await;
        }
        gate.reached().await;
        if !waits_before {
            assert_eq!(rooms.server_append(&target, update, server_options()).await, Ok(1));
        }
        probe(&mut b).await;
        probe(&mut b).await;
        gate.release();
        let mut reply = next_yjs(&mut b).await;
        assert_eq!(reply.document, bits(&documents[1]), "{reply:?}");
        while !acknowledge(&mut b, &reply).await.1 {
            reply = next_yjs(&mut b).await;
        }
        assert_eq!(chunked_broadcast(&mut b, &small).await, 1);
    }
}

/// A `close` of a document whose large `update` waits drops the update, and nothing waits behind it: the next reply that
/// fits goes at once.
#[tokio::test]
async fn a_close_drops_the_room_update_that_waits() {
    let (server, _clock) = server_with(|limits| chunked_replies(limits, 2_500, 1_100)).await;
    let documents = large_documents(&server, 2);
    insert(&server, "docs", &["small"], "alice");
    let small = document_of("small");
    let rooms = server.hub.rooms().clone();
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &small).await;
    b.send_yjs(&frame(FrameKind::StateRequest, &documents[0], 0, vec![0])).await;
    let mut first = next_yjs(&mut b).await;
    let target = target(&server, "small");
    assert_eq!(rooms.server_append(&target, item(12, 0, None, &"g".repeat(1_800)), server_options()).await, Ok(1));
    probe(&mut b).await;
    b.send_yjs(&frame(FrameKind::Close, &small, 0, Vec::new())).await;
    b.send_yjs(&frame(FrameKind::StateRequest, &documents[1], 0, vec![0])).await;
    rooms.until("the open is answered", |rooms| rooms.answered_opens() >= 3).await;
    let frames = before_pong(&mut b).await;
    let [second] = frames.as_slice() else { panic!("the first chunk of the second reply: {frames:?}") };
    assert_eq!((second.kind, second.document), (FrameKind::Chunk, bits(&documents[1])), "{second:?}");
    let mut second = second.clone();
    for chunk in [&mut first, &mut second] {
        while !acknowledge(&mut b, chunk).await.1 {
            *chunk = next_yjs(&mut b).await;
        }
    }
    probe(&mut b).await;
}

/// A reply that waited and does not fit when it runs again (its document grew) goes back to the front: the ones behind it
/// stay behind.
#[tokio::test]
async fn a_resumed_reply_that_does_not_fit_again_stays_first() {
    let (server, _clock) = server_with(|limits| chunked_replies(limits, 2_500, 1_100)).await;
    let documents = large_documents(&server, 3);
    insert(&server, "docs", &["small"], "alice");
    let small = document_of("small");
    store_append(&server, &small, item(11, 0, None, &"f".repeat(300)));
    let rooms = server.hub.rooms().clone();
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    // Two transfers of 1,000 bytes leave 500; the third reply and the small one behind it wait.
    for document in &documents[..2] {
        b.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    }
    let mut chunks = vec![next_yjs(&mut b).await, next_yjs(&mut b).await];
    for (document, answered) in [(&documents[2], 3), (&small, 4)] {
        b.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
        rooms.until("the open is answered", |rooms| rooms.answered_opens() >= answered).await;
    }
    probe(&mut b).await;
    store_append(&server, &documents[2], item(30, 0, None, &"f".repeat(900)));
    // The first transfer ends: the third reply runs again, is larger than the 1,500 bytes that are free, and waits.
    while !chunks.is_empty() && chunks[0].document == bits(&documents[0]) {
        if acknowledge(&mut b, &chunks[0]).await.1 {
            chunks.remove(0);
        } else {
            chunks[0] = next_yjs(&mut b).await;
        }
    }
    rooms.until("the open ran again", |rooms| rooms.answered_opens() >= 5).await;
    probe(&mut b).await;
    let mut chunk = chunks.remove(0);
    while !acknowledge(&mut b, &chunk).await.1 {
        chunk = next_yjs(&mut b).await;
    }
    let mut next = next_yjs(&mut b).await;
    assert_eq!(next.document, bits(&documents[2]), "{next:?}");
    while !acknowledge(&mut b, &next).await.1 {
        next = next_yjs(&mut b).await;
    }
}

/// A reply that waits counts against `yjs.maxDocumentsPerConnection`: with the most documents open or waiting, the next
/// one is `too_many_documents`. The twin: with one place more it waits too.
#[tokio::test]
async fn a_waiting_reply_counts_as_a_document_of_the_connection() {
    for (most, kept) in [(3, true), (2, false)] {
        let (server, _clock) = server_with(|limits| {
            chunked_replies(limits, 1_500, 100);
            limits.max_documents_per_connection = most;
        })
        .await;
        let documents = large_documents(&server, 3);
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        b.send_yjs(&frame(FrameKind::StateRequest, &documents[0], 0, vec![0])).await;
        next_yjs(&mut b).await;
        for (document, answered) in [(&documents[1], 2), (&documents[2], 3)] {
            b.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
            server.hub.rooms().until("the open is answered", |rooms| rooms.answered_opens() >= answered).await;
        }
        let frames = before_pong(&mut b).await;
        if kept {
            assert!(frames.is_empty(), "{frames:?}");
        } else {
            let [closed] = frames.as_slice() else { panic!("one closed: {frames:?}") };
            let body: Value = serde_json::from_slice(&closed.payload).unwrap();
            assert_eq!(
                (closed.kind, closed.document, &body["code"]),
                (FrameKind::Close, bits(&documents[2]), &json!("too_many_documents"))
            );
        }
    }
}

/// Final re-review: a transaction append that commits after the join read the store's sequence and before it loaded its
/// copy: the room loads again, so that it holds all that the reply holds.
#[tokio::test]
async fn an_append_during_the_copy_of_a_join_loads_the_room() {
    let (server, clock, document, mut a, _b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    send(&mut a, &document, 1, item(A_ID, 0, None, "x")).await;
    let mut c = Client::connect(server.port, &test_id("alice")).await;
    let gate = rooms.hold_next_join_copy();
    c.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    gate.reached().await;
    let server_id = server_id(&server);
    store_append(&server, &document, item(server_id, 0, None, "r"));
    gate.release();
    let reply = next_yjs(&mut c).await;
    let seen = YDoc::new(99);
    seen.apply(read_state_reply(&reply.payload).unwrap().diff).unwrap();
    assert_eq!(text_of(&seen), "r", "the reply holds the committed state of the store");
    send(&mut c, &document, 1, delete(server_id, 0, 1)).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 2);
    assert_eq!(ack(&mut c, 1).await, 2);
    assert_eq!(stored_text(&server, &document), "x");
}

/// Ruling 44: the `closed` of a room that breaks is never lost: a connection whose queue is full is closed with
/// `fell_behind`. The twin: with room in its queue it gets `closed` `storage`.
#[tokio::test]
async fn a_full_queue_closes_with_fell_behind() {
    let (server, _clock) = server_with_limits(|limits| limits.commit_buffer = 1).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut b, &document).await;
    let rooms = server.hub.rooms().clone();
    // The twin first: the room breaks with room in the queue.
    rooms.fail_next_loads(1);
    rooms.reload_all();
    let closed = next_yjs(&mut b).await;
    assert_eq!(closed.kind, FrameKind::Close, "{closed:?}");
    let body: Value = serde_json::from_slice(&closed.payload).unwrap();
    assert_eq!(body["code"], "storage");
    open(&mut b, &document).await;
    // B's task waits at the gate of its next client frame, so it does not read the frames of the room.
    let hold = server.hub.hold_frame_handles().await;
    b.send(json!({"t": "ping"})).await;
    let hub = server.hub.clone();
    hub.until("the ping waits at the gate", |hub| hub.frames_at_handle() == 1).await;
    // One update fills the queue of one frame.
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 0, None, "f"), server_options()).await, Ok(1));
    rooms.fail_next_loads(1);
    rooms.reload_all();
    rooms.until("the room breaks", |rooms| rooms.count() == 0).await;
    hub.until("the full queue drops the connection", |hub| hub.connection_count() == 0).await;
    drop(hold);
    let (frames, code) = b.frames_until_close().await;
    assert_eq!(code, Some(1013), "{frames:?}");
}

/// Ruling 42: an update of an impersonation connection whose actor ended is refused with the close of spec 9.3; the
/// twin of a live actor commits.
#[tokio::test]
async fn an_impersonation_update_whose_actor_ended_is_refused() {
    use ferrobase_sync::{auth::SessionKind, test_support::TestAuthenticator};
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1"], "alice");
    let alice = test_id("alice");
    let good = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "good");
    let gone = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "gone");
    server.authenticator.mark_session(&good);
    server.authenticator.mark_session(&gone);
    let (mut twin, _) = Client::connect_with_token(server.port, &good).await;
    let (mut client, _) = Client::connect_with_token(server.port, &gone).await;
    let document = document_of("d1");
    open(&mut twin, &document).await;
    open(&mut client, &document).await;
    server.authenticator.end_actor(&gone);
    client.send_yjs(&frame(FrameKind::Update, &document, 1, item(A_ID, 0, None, "x"))).await;
    let Frame::Json(answer) = client.next_frame().await else { panic!("a JSON refusal") };
    assert_eq!(answer["code"].as_str(), Some("session_ended"), "{answer}");
    assert_eq!(client.next_or_close().await.err(), Some(Some(4003)), "the connection closes");
    send(&mut twin, &document, 1, item(A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut twin, 1).await, 1);
    assert_eq!(rows(&server, &document), 1);
}

/// W13: after an unclean start the database has a new id; a client block of the old server id commits.
#[tokio::test]
async fn a_client_block_of_an_old_server_id_is_accepted() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let old = server_id(&server);
    store_append(&server, &document, item(old, 0, None, "o"));
    let server = server.restart_unclean(ferrobase_sync::test_support::TEST_SCHEMA_VERSION).await;
    assert_ne!(server_id(&server), old);
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    open(&mut b, &document).await;
    send(&mut a, &document, 1, item(old, 1, Some((old, 0)), "p")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 2);
    assert_eq!(broadcast(&mut b).await, 2);
}

/// One update of `client`: a string of `2 n + 1` characters at the start of `t`, and `n` delete ranges inside it. The
/// scan sees one struct; the integration splits the item `2 n + 1` times.
fn split_by_deletes(client: u64, n: u64) -> Vec<u8> {
    let mut update = Vec::new();
    varuint(1, &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(0, &mut update);
    update.push(4);
    varuint(1, &mut update);
    varstring("t", &mut update);
    varstring(&"a".repeat(usize::try_from(2 * n + 1).unwrap()), &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(n, &mut update);
    for index in 0..n {
        varuint(2 * index + 1, &mut update);
        varuint(1, &mut update);
    }
    update
}

/// W16 (ruling 27): an update that passes the scan and fails the integration poisons the document: its sender gets
/// `invalid_update`, the room loads again, and the update of the other client in the window commits. The twin, with
/// fewer splits, commits. The room's `max_structs` is 1,000, so its step budget is 32,000 (I-3, ruling 28): an update
/// that splits one item 20,000 times (40,001 steps) passes the decode and fails the budget. The second twin: the same
/// update with the default limits commits.
#[tokio::test]
async fn an_integration_error_poisons_and_reloads_the_room() {
    let small = |yjs: &mut YjsLimits| {
        yjs.max_update_bytes = 1 << 20;
        yjs.read_limits.max_structs = 1_000;
    };
    let (server, clock, document, mut a, mut b) = two_clients("docs", small).await;
    let rooms = server.hub.rooms().clone();
    send(&mut b, &document, 1, item(B_ID, 0, None, "b")).await;
    assert_eq!(refused(&mut a, &document, 1, split_by_deletes(A_ID, 20_000)).await, "invalid_update");
    assert_eq!((rooms.poisons(), rooms.loads()), (1, 2));
    clock.advance(WINDOW);
    assert_eq!(ack(&mut b, 1).await, 1);
    assert_eq!(broadcast(&mut a).await, 1);
    assert_eq!(rows(&server, &document), 1);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
    let (server, clock, document, mut a, _b) = two_clients("docs", small).await;
    send(&mut a, &document, 1, split_by_deletes(A_ID, 1_000)).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    assert_eq!(server.hub.rooms().poisons(), 0);
    let (server, clock, document, mut a, _b) = two_clients("docs", |yjs| yjs.max_update_bytes = 1 << 20).await;
    send(&mut a, &document, 1, split_by_deletes(A_ID, 20_000)).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    assert_eq!(server.hub.rooms().poisons(), 0, "the default budget takes the same update");
}

/// W-rebuild: B's update and a server append built on A's content that is not committed; A's batch is refused, B gets
/// `storage`, and the server append is `InvalidUpdate` (it depends only on the committed state).
#[tokio::test]
async fn a_dependant_of_a_refused_batch_is_not_committed() {
    for refuse in [true, false] {
        let (server, clock) = server_with(|_| {}).await;
        insert(&server, "shared", &["d1"], "alice");
        let document = document_of("d1");
        let rooms = server.hub.rooms().clone();
        let mut a = Client::connect(server.port, &test_id("alice")).await;
        let mut b = Client::connect(server.port, &test_id("alice")).await;
        open(&mut a, &document).await;
        let gate = rooms.hold_next_append();
        send(&mut a, &document, 1, item(A_ID, 0, None, "a")).await;
        clock.advance(WINDOW);
        gate.reached().await;
        let reply = open(&mut b, &document).await;
        let seen = YDoc::new(99);
        seen.apply(read_state_reply(&reply.payload).unwrap().diff).unwrap();
        assert_eq!(seen.state_vector().unwrap(), vec![0], "the reply holds no content that is not committed (ruling 47)");
        // B builds on A's content as a client that saw it another way would (a client cannot get it from the reply).
        send(&mut b, &document, 1, item(B_ID, 0, Some((A_ID, 0)), "b")).await;
        // The answer comes at once; a server append that took A's content would wait for a commit behind the gate.
        let d1 = target(&server, "d1");
        let on_a = rooms.server_append(&d1, item(9, 0, Some((A_ID, 0)), "s"), server_options());
        let on_a =
            tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, on_a).await.expect("the server append waited for a commit");
        assert_eq!(on_a, Err(ServerAppendError::InvalidUpdate), "a server append depends only on the committed state");
        if refuse {
            give(&server, "shared", "d1", "bob").await;
            assert!(role(&mut a).await && role(&mut b).await, "alice no longer edits d1");
        }
        gate.release();
        if refuse {
            assert_eq!(error_code(&next_yjs(&mut a).await, 1), "not_allowed");
            assert_eq!(error_code(&next_yjs(&mut b).await, 1), "storage");
            assert_eq!(rooms.loads(), 2, "the pending update leaves its batch with no second load (M-6)");
            clock.advance(WINDOW);
            probe(&mut b).await;
            assert_eq!(rows(&server, &document), 0);
        } else {
            assert_eq!(ack(&mut a, 1).await, 1);
            assert_eq!(broadcast(&mut b).await, 1);
            let committed = rooms.server_append(&target(&server, "d1"), item(9, 0, Some((A_ID, 0)), "s"), server_options()).await;
            assert_eq!(committed, Ok(2));
            assert_eq!(broadcast(&mut a).await, 2);
            assert_eq!(broadcast(&mut b).await, 2);
            clock.advance(WINDOW);
            assert_eq!(ack(&mut b, 1).await, 3);
            assert_eq!(broadcast(&mut a).await, 3);
            assert_eq!(rows(&server, &document), 3);
        }
        // `stored` asserts that no row holds pending content.
        assert_eq!(stored(&server, &document), in_room(&server, &document));
    }
}

/// W-rebuild, the I-1 case: two closed batches of one room, the second built on the first, never go in one append call:
/// A's is refused, and B's gets `storage` and does not commit.
#[tokio::test]
async fn one_append_call_holds_one_batch_of_a_room() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "shared", &["d1"], "alice");
    insert(&server, "docs", &["d2"], "alice");
    let (document, other) = (document_of("d1"), document_of("d2"));
    let rooms = server.hub.rooms().clone();
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    let mut c = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    open(&mut c, &other).await;
    let gate = rooms.hold_next_append();
    send(&mut c, &other, 1, item(9, 0, None, "c")).await;
    clock.advance(WINDOW);
    gate.reached().await;
    send(&mut a, &document, 1, item(A_ID, 0, None, "a")).await;
    clock.advance(WINDOW);
    open(&mut b, &document).await;
    send(&mut b, &document, 1, item(B_ID, 0, Some((A_ID, 0)), "b")).await;
    clock.advance(WINDOW);
    rooms
        .until("both batches close", |rooms| rooms.room(&DocumentId::from(document.as_str())).is_some_and(|room| room.uncommitted() == 2))
        .await;
    give(&server, "shared", "d1", "bob").await;
    assert!(role(&mut a).await && role(&mut b).await, "alice no longer edits d1");
    gate.release();
    assert_eq!(ack(&mut c, 1).await, 1);
    assert_eq!(error_code(&next_yjs(&mut a).await, 1), "not_allowed");
    assert_eq!(error_code(&next_yjs(&mut b).await, 1), "storage");
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// W-noloop, case 2 (ruling 37): an update that a rebuild applies again and that now meets a protected root gets
/// `protected_key`, not `storage`. The twin: B's dependent update gets `storage`, and its diff sent again, with the
/// content that it depends on, commits.
#[tokio::test]
async fn a_lasting_refusal_in_a_rebuild_is_not_storage() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    let gate = rooms.hold_next_append();
    send(&mut a, &document, 1, item(A_ID, 0, None, "a")).await;
    clock.advance(WINDOW);
    gate.reached().await;
    send(&mut b, &document, 1, item_in("u", B_ID, 0, None, "u")).await;
    send(&mut b, &document, 2, item(B_ID + 1, 0, Some((A_ID, 0)), "d")).await;
    rooms.set_protected_roots(vec!["u".to_string()]);
    server.database.mark_yjs_append_fault();
    gate.release();
    assert_eq!(error_code(&next_yjs(&mut a).await, 1), "storage");
    let mut codes = [next_yjs(&mut b).await, next_yjs(&mut b).await];
    codes.sort_by_key(|frame| frame.seq);
    assert_eq!(error_code(&codes[0], 1), "protected_key", "a lasting refusal keeps its code");
    assert_eq!(error_code(&codes[1], 2), "storage", "a pending one is storage");
    // B syncs again: its diff carries A's content too, and commits.
    send(&mut b, &document, 3, item(A_ID, 0, None, "a")).await;
    send(&mut b, &document, 4, item(B_ID + 1, 0, Some((A_ID, 0)), "d")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut b, 3).await, 1);
    assert_eq!(ack(&mut b, 4).await, 1);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// The state of a version that holds the text `text` of the client 9 in `t`.
fn version_of(text: &str) -> Vec<u8> {
    // A document takes no update with blocks of its own client id: the copy has another.
    let version = YDoc::new(1);
    version.apply(&item(9, 0, None, text)).unwrap();
    version.encode_state().unwrap()
}

/// The options of a restore.
fn restore_options() -> AppendOptions {
    AppendOptions { check_server_id: false, ..server_options() }
}

/// Task 15 (Task 7 review M7): a restore takes a weight for the memory of its states from the apply budget, and writes a
/// `before_restore` version of the state before it. The twin: a budget with room.
#[tokio::test]
async fn a_restore_weighs_its_states_and_keeps_the_state_before_it() {
    for (budget, expected, versions) in [(200_000, Err(ServerAppendError::ServerBusy), 0), (2_000_000, Ok(2), 1)] {
        let (server, _clock) = server_with(|yjs| yjs.apply_budget_bytes = budget).await;
        insert(&server, "docs", &["d1"], "alice");
        let rooms = server.hub.rooms().clone();
        // The load of this state takes 400 bytes of the budget (one struct); the restore takes more than 500,000.
        let long = item(A_ID, 0, None, &"s".repeat(100_000));
        assert_eq!(rooms.server_append(&target(&server, "d1"), long, server_options()).await, Ok(1));
        assert_eq!(rooms.server_restore(&target(&server, "d1"), version_of("v"), restore_options()).await, expected, "{budget}");
        let kept = server.database.yjs_versions(&DocumentId::from(document_of("d1"))).unwrap();
        assert_eq!(
            kept.iter().map(|version| (version.kind, version.seq)).collect::<Vec<_>>(),
            vec![(VersionKind::BeforeRestore, 1); versions]
        );
    }
}

/// W21 (I-2): a restore beside an open client batch is built on the committed state and commits, and the client edit
/// commits after it. A second restore while the first is in commit is `ServerBusy` at once, and commits sent again.
#[tokio::test]
async fn a_restore_is_built_on_the_committed_state() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    send(&mut a, &document, 1, item(A_ID, 0, None, "a")).await;
    assert_eq!(rooms.server_restore(&target(&server, "d1"), version_of("v"), restore_options()).await, Ok(1));
    assert_eq!(broadcast(&mut a).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 2);
    assert_eq!(broadcast(&mut b).await, 2);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
    let text = stored_text(&server, &document);
    assert!(text.contains('v') && text.contains('a'), "the version's content and the client edit: {text:?}");
    let gate = rooms.hold_next_append();
    let first = {
        let (rooms, target) = (rooms.clone(), target(&server, "d1"));
        ferrobase_spawn::spawn(async move { rooms.server_restore(&target, version_of("w"), restore_options()).await })
    };
    gate.reached().await;
    // The answer comes at once: a second restore that the room took would wait for a commit behind the gate.
    let d1 = target(&server, "d1");
    let second = rooms.server_restore(&d1, version_of("x"), restore_options());
    let second = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, second).await.expect("the second restore waited");
    assert_eq!(second, Err(ServerAppendError::ServerBusy), "one open server edit batch for each room");
    gate.release();
    assert_eq!(first.await.unwrap(), Ok(3));
    assert_eq!(rooms.server_restore(&target(&server, "d1"), version_of("x"), restore_options()).await, Ok(4));
    assert_eq!(rooms.poisons(), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// W22 (I-3): a rebuild applies an open restore batch again with `apply_server_edit`: no poison, and it commits. The
/// twin: a server append that a rebuild drops (its load fails) is `Storage`.
#[tokio::test]
async fn a_rebuild_keeps_an_open_restore_batch() {
    for fails in [false, true] {
        let (server, clock) = server_with(|_| {}).await;
        insert(&server, "shared", &["d1"], "alice");
        let document = document_of("d1");
        let rooms = server.hub.rooms().clone();
        let mut a = Client::connect(server.port, &test_id("alice")).await;
        open(&mut a, &document).await;
        let gate = rooms.hold_next_append();
        send(&mut a, &document, 1, item(A_ID, 0, None, "a")).await;
        clock.advance(WINDOW);
        gate.reached().await;
        let edit = {
            let (rooms, target) = (rooms.clone(), target(&server, "d1"));
            ferrobase_spawn::spawn(async move {
                if fails {
                    rooms.server_append(&target, item(9, 0, None, "s"), server_options()).await
                } else {
                    rooms.server_restore(&target, version_of("v"), restore_options()).await
                }
            })
        };
        rooms
            .until("the edit batch closes", |rooms| {
                rooms.room(&DocumentId::from(document.as_str())).is_some_and(|room| room.uncommitted() == 2)
            })
            .await;
        give(&server, "shared", "d1", "bob").await;
        assert!(role(&mut a).await, "alice no longer edits d1");
        if fails {
            rooms.fail_next_loads(1);
        }
        gate.release();
        let answer = next_yjs(&mut a).await;
        if fails {
            // The load of the rebuild failed: the room broke, and its connection got `closed` `storage`.
            assert_eq!(answer.kind, FrameKind::Close, "{answer:?}");
        } else {
            assert_eq!(error_code(&answer, 1), "not_allowed");
        }
        if fails {
            assert_eq!(edit.await.unwrap(), Err(ServerAppendError::Storage));
            assert_eq!(rows(&server, &document), 0);
        } else {
            assert_eq!(edit.await.unwrap(), Ok(1));
            assert_eq!(rooms.poisons(), 0, "the restore was applied again with apply_server_edit");
            assert_eq!(stored(&server, &document), in_room(&server, &document));
        }
    }
}

/// W19 (ruling 31 (f), ruling 14): the notice of an append that a row transaction committed makes the room load again
/// from the store; then a client edit and a server append commit, with no poison.
#[tokio::test]
async fn a_store_notice_reloads_the_room() {
    let (server, clock, document, mut a, mut b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    let seq = store_append(&server, &document, item(9, 0, None, "v"));
    rooms.store_notice(&[ferrobase_data::yjs::Appended { document: DocumentId::from(document.as_str()), outcome: Ok(seq) }]);
    // The load counts before its document goes into the room: wait for the document.
    rooms.until("the reload", |_| stored(&server, &document) == in_room(&server, &document)).await;
    assert_eq!(rooms.loads(), 2);
    // Each member gets the content of the transaction.
    assert_eq!((broadcast(&mut a).await, broadcast(&mut b).await), (1, 1));
    send(&mut a, &document, 1, item(A_ID, 0, Some((9, 0)), "a")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 2);
    assert_eq!(broadcast(&mut b).await, 2);
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 1, Some((9, 0)), "s"), server_options()).await, Ok(3));
    assert_eq!(rooms.poisons(), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// Ruling 43: `reload_all` loads each open room again from the store, as after a data step of a migration.
#[tokio::test]
async fn reload_all_loads_each_open_room_again() {
    let (server, _clock, document, _a, _b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    store_append(&server, &document, item(9, 0, None, "m"));
    assert_ne!(stored(&server, &document), in_room(&server, &document));
    rooms.reload_all();
    // The load counts before its document goes into the room: wait for the document.
    rooms.until("the reload", |_| stored(&server, &document) == in_room(&server, &document)).await;
    assert_eq!(rooms.loads(), 2);
}

/// The text of the root `t` of `doc`.
fn text_of(doc: &YDoc) -> String {
    ferrobase_yjs::extract_text(doc, &ferrobase_data::Extractor::Text("t".to_string())).unwrap()
}

/// The clock of `client` in the committed state of `document` (0 for none).
fn stored_clock(server: &TestServer, document: &str, client: u64) -> u64 {
    ferrobase_yjs::clocks_of(&stored(server, document)).unwrap().get(&client).copied().unwrap_or(0)
}

/// A Yjs v1 update of one map entry: the key `key` of the root map `root` set to the string `text` by `client` at
/// `clock`, with no origin.
fn map_entry(root: &str, key: &str, client: u64, clock: u64, text: &str) -> Vec<u8> {
    let mut update = Vec::new();
    varuint(1, &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(clock, &mut update);
    update.push(4 | 0x20);
    varuint(1, &mut update);
    varstring(root, &mut update);
    varstring(key, &mut update);
    varstring(text, &mut update);
    varuint(0, &mut update);
    update
}

/// C-1: the checkpoint of a park runs on the Yjs writer task, so a compaction of the room that opens again never comes
/// between its read and its write, and no acked edit is lost. The checkpoint waits at a test gate after its read.
#[tokio::test]
async fn a_late_park_checkpoint_loses_no_acked_edit() {
    let park = Duration::from_secs(60);
    let (server, clock) = server_with(|yjs| {
        yjs.park_after = park;
        yjs.compact_max_rows = 1;
    })
    .await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    send(&mut a, &document, 1, item(A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    a.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    probe(&mut a).await;
    let gate = rooms.hold_next_park();
    clock.advance(park);
    gate.reached().await;
    // The room left the hub: a new open loads it again while the park checkpoint (at seq 1) waits after its read.
    open(&mut a, &document).await;
    send(&mut a, &document, 2, item(A_ID, 1, Some((A_ID, 0)), "y")).await;
    clock.advance(WINDOW);
    rooms
        .until("a compaction after the read of the park, or the park on the writer", |rooms| {
            rooms.checkpoints() >= 1 || rooms.parks_on_writer() >= 1
        })
        .await;
    assert_eq!(rooms.checkpoints(), 0, "no compaction comes between the read and the write of the park checkpoint");
    gate.release();
    assert_eq!(ack(&mut a, 2).await, 2);
    rooms.until("the park checkpoint and the compaction", |rooms| rooms.checkpoints() >= 2).await;
    assert_eq!(stored_text(&server, &document), "xy", "each acked edit is in the store");
    let loaded = server.database.yjs_load(&DocumentId::from(document.as_str())).unwrap();
    assert_eq!(loaded.checkpoint_seq, 2, "the checkpoint never moves back");
}

/// Ruling 45: a room batch of two users is refused for one of them: the store's rule is checked again for each user;
/// the user whose rule fails gets `not_allowed`, the honest user gets `storage`, and its update sent again commits.
#[tokio::test]
async fn an_honest_user_in_a_refused_batch_gets_storage() {
    let (server, clock) = server_with(|_| {}).await;
    insert_pair(&server, "d1", "alice", "bob");
    let document = document_of("d1");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    open(&mut alice, &document).await;
    open(&mut bob, &document).await;
    send(&mut alice, &document, 1, item(A_ID, 0, None, "a")).await;
    send(&mut bob, &document, 1, item(B_ID, 0, None, "b")).await;
    let op = json!({"op": "update", "collection": "notes/pair", "id": test_id("d1"), "set": {"editor": test_id("carol")}});
    write_rechecked(&server, json!([op])).await;
    assert!(role(&mut bob).await, "bob no longer edits d1");
    clock.advance(WINDOW);
    assert_eq!(error_code(&next_yjs(&mut bob).await, 1), "not_allowed", "the user who lost the right");
    refused_for_good(&mut bob).await;
    assert_eq!(error_code(&next_yjs(&mut alice).await, 1), "storage", "the honest user sends again");
    assert_eq!(rows(&server, &document), 0);
    send(&mut alice, &document, 2, item(A_ID, 0, None, "a")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut alice, 2).await, 1);
    assert_eq!(broadcast(&mut bob).await, 1);
    assert_eq!(stored_text(&server, &document), "a");
}

/// Ruling 46: a data step of an operation that writes no audit row (here only the new database id) reaches the reload
/// of the open rooms, and the reload reads the database id again: the room takes the server id of the new id.
#[tokio::test]
async fn a_data_step_reloads_the_rooms_with_the_new_server_id() {
    let (server, _clock, document, _a, _b) = two_clients("docs", |_| {}).await;
    let rooms = server.hub.rooms().clone();
    let old = server_id(&server);
    assert_eq!(rooms.server_id(&DocumentId::from(document.as_str())), Some(old));
    let next = ferrobase_data::NextGeneration { schema: (*server.database.schema()).clone(), access: None };
    let database = server.database.clone();
    let operation = ferrobase_spawn::spawn_blocking(move || {
        database.operation(|conn| ferrobase_data::replace_database_id_in(conn).map(drop).map_err(|error| error.to_string()), next, || {})
    });
    operation.await.unwrap().unwrap();
    let new = server_id(&server);
    assert_ne!(new, old);
    // The writer takes the reloads of the raise before the batch of this append.
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 0, None, "s"), server_options()).await, Ok(1));
    assert_eq!(rooms.server_id(&DocumentId::from(document.as_str())), Some(new), "the reload took the new id");
}

/// I-4: an update that waits for the work lock of its room is pending work of the connection: a ping and an update of
/// another document go on, and the updates of the document keep their order.
#[tokio::test]
async fn an_update_that_waits_for_its_room_does_not_stop_the_connection() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1", "d2"], "alice");
    let (document, other) = (document_of("d1"), document_of("d2"));
    let rooms = server.hub.rooms().clone();
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    open(&mut a, &other).await;
    let gate = rooms.hold_next_apply();
    a.send_yjs(&frame(FrameKind::Update, &document, 1, item(A_ID, 0, None, "a"))).await;
    gate.reached().await;
    a.send_yjs(&frame(FrameKind::Update, &document, 2, item(A_ID, 1, Some((A_ID, 0)), "b"))).await;
    a.send_yjs(&frame(FrameKind::Update, &other, 1, item(A_ID, 0, None, "c"))).await;
    let frames = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, before_pong(&mut a))
        .await
        .expect("the ping waited for the update of the held room");
    assert!(frames.is_empty(), "{frames:?}");
    let held = DocumentId::from(other.as_str());
    rooms.until("the other room takes its update", |rooms| rooms.room(&held).is_some_and(|room| room.uncommitted() == 1)).await;
    assert_eq!(rooms.decodes(), 1, "the update of the other document applied; the held one did not");
    gate.release();
    // The probe of the held document waits behind its two updates.
    assert!(settle(&mut a, &document).await.is_empty());
    assert_eq!(rooms.decodes(), 3, "a decode for each update of the held document");
    clock.advance(WINDOW);
    let mut acks = Vec::new();
    for _ in 0..3 {
        let ack = next_yjs(&mut a).await;
        assert_eq!(ack.kind, FrameKind::Ack, "{ack:?}");
        acks.push((ack.document, ack.seq));
    }
    acks.sort_unstable();
    let mut wanted = vec![(bits(&document), 1), (bits(&document), 2), (bits(&other), 1)];
    wanted.sort_unstable();
    assert_eq!(acks, wanted);
    assert_eq!(stored_text(&server, &document), "ab", "the updates of one document keep their order");
}

/// Ruling 47: no connection gets Yjs content before its commit. A `state_reply` holds the committed state only; a joiner
/// gets the edits in commit, and those of the open batch, with the broadcast of their commit.
#[tokio::test]
async fn a_state_reply_holds_only_the_committed_state() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    send(&mut a, &document, 1, item(A_ID, 0, None, "x")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    let gate = rooms.hold_next_append();
    send(&mut a, &document, 2, item(A_ID, 1, Some((A_ID, 0)), "y")).await;
    clock.advance(WINDOW);
    gate.reached().await;
    send(&mut a, &document, 3, item(A_ID, 2, Some((A_ID, 1)), "z")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    let reply = open(&mut b, &document).await;
    assert_eq!(reply.seq, 1);
    let seen = YDoc::new(99);
    seen.apply(read_state_reply(&reply.payload).unwrap().diff).unwrap();
    assert_eq!(text_of(&seen), "x", "the reply holds no content that is not committed");
    probe(&mut b).await;
    gate.release();
    assert_eq!(ack(&mut a, 2).await, 2);
    let update = next_yjs(&mut b).await;
    assert_eq!((update.kind, update.seq), (FrameKind::Update, 2), "{update:?}");
    seen.apply(&update.payload).unwrap();
    assert_eq!(text_of(&seen), "xy");
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 3).await, 3);
    let update = next_yjs(&mut b).await;
    assert_eq!((update.kind, update.seq), (FrameKind::Update, 3), "{update:?}");
    seen.apply(&update.payload).unwrap();
    assert_eq!(text_of(&seen), "xyz");
    assert_eq!(seen.state_vector().unwrap(), stored(&server, &document));
}

/// W18 (ruling 31): a room with a restore of its id parks and loads again; a server-code `apply` then commits with its
/// own client id, and a second restore commits at the next clocks of the room's id; a client that holds the state before
/// gets both. A restore that deletes a map key does not panic. The pending form, with the check of new blocks off: a
/// client block of the room's id beyond a gap is refused, and the block that fills the gap is `invalid_update` and the
/// room loads again; with the check on, the first block is refused before any decode.
#[tokio::test]
async fn a_room_edit_after_a_reload_continues() {
    let park = Duration::from_secs(60);
    let (server, clock) = server_with(|yjs| yjs.park_after = park).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let room_id = server_id(&server);
    assert_eq!(rooms.server_restore(&target(&server, "d1"), version_of("v"), restore_options()).await, Ok(1));
    let first = stored_clock(&server, &document, room_id);
    assert!(first > 0, "the restore has blocks of the room's id");
    clock.advance(park);
    rooms.until("the park", |rooms| rooms.count() == 0 && rooms.checkpoints() == 1).await;
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let reply = open(&mut a, &document).await;
    assert_eq!(rooms.loads(), 2, "the room loaded again");
    let seen = YDoc::new(99);
    seen.apply(read_state_reply(&reply.payload).unwrap().diff).unwrap();
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(10, 0, None, "s"), server_options()).await, Ok(2));
    assert_eq!(stored_clock(&server, &document, room_id), first, "the apply has the client id of server code");
    assert_eq!(stored_clock(&server, &document, 10), 1);
    assert_eq!(rooms.server_append(&target(&server, "d1"), map_entry("m", "k", 10, 1, "x"), server_options()).await, Ok(3));
    // The version holds no `m`: the restore deletes the key `k`.
    assert_eq!(rooms.server_restore(&target(&server, "d1"), version_of("w"), restore_options()).await, Ok(4));
    assert!(stored_clock(&server, &document, room_id) > first, "the second restore takes the next clocks of the room's id");
    for seq in 2..=4 {
        let update = next_yjs(&mut a).await;
        assert_eq!((update.kind, update.seq), (FrameKind::Update, seq), "{update:?}");
        seen.apply(&update.payload).unwrap();
    }
    assert_eq!(seen.state_vector().unwrap(), stored(&server, &document));
    assert_eq!(rooms.poisons(), 0);
    // The pending form, with the check of new blocks off.
    let next = stored_clock(&server, &document, room_id);
    rooms.skip_blocks_check(true);
    let beyond = item(room_id, next + 3, Some((room_id, next + 2)), "g");
    assert_eq!(refused(&mut a, &document, 1, beyond.clone()).await, "invalid_update");
    let loads = rooms.loads();
    assert_eq!(refused(&mut a, &document, 2, item(room_id, next, None, "fill")).await, "invalid_update");
    assert_eq!((rooms.poisons(), rooms.loads()), (1, loads + 1), "the fill poisons, and the room loads again");
    rooms.skip_blocks_check(false);
    let decodes = rooms.decodes();
    assert_eq!(refused(&mut a, &document, 3, beyond).await, "invalid_update");
    assert_eq!(rooms.decodes(), decodes, "the check of new blocks refuses it before any decode");
    clock.advance(WINDOW);
    probe(&mut a).await;
    assert_eq!(rows(&server, &document), 3, "the rows after the checkpoint of the park; no refused block is in the store");
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// W-noloop, case 1 (ruling 37): B's diff sent again after `storage` is checked as a new update; it carries A's content,
/// and B's rights now refuse it. Since Task 12 the recheck of the rights change made B read-only before the diff came:
/// B gets the lasting `read_only` (it keeps the diff until its role changes), sends 2 update frames in all, and the room
/// has no batch after it.
#[tokio::test]
async fn a_resent_diff_that_the_rights_refuse_is_not_allowed() {
    let (server, clock) = server_with(|_| {}).await;
    insert(&server, "shared", &["d1"], "alice");
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    let gate = rooms.hold_next_append();
    send(&mut a, &document, 1, item(A_ID, 0, None, "a")).await;
    clock.advance(WINDOW);
    gate.reached().await;
    open(&mut b, &document).await;
    send(&mut b, &document, 1, item(B_ID, 0, Some((A_ID, 0)), "b")).await;
    give(&server, "shared", "d1", "bob").await;
    assert!(role(&mut a).await && role(&mut b).await, "alice no longer edits d1");
    gate.release();
    assert_eq!(error_code(&next_yjs(&mut a).await, 1), "not_allowed");
    assert_eq!(error_code(&next_yjs(&mut b).await, 1), "storage");
    let diff = YDoc::new(1);
    diff.apply(&item(A_ID, 0, None, "a")).unwrap();
    diff.apply(&item(B_ID, 0, Some((A_ID, 0)), "b")).unwrap();
    let refusal = refused(&mut b, &document, 2, diff.encode_state().unwrap()).await;
    assert_eq!(refusal, "read_only", "a lasting refusal, so B does not send again");
    clock.advance(WINDOW);
    probe(&mut b).await;
    let room = rooms.room(&DocumentId::from(document.as_str())).unwrap();
    assert_eq!(room.uncommitted(), 0);
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// M-8 (ruling 37): a client update that holds server blocks of a restore in commit, which the room held at its first
/// apply, gets `storage` (not `invalid_update`) when the restore is refused: a sync clears it.
#[tokio::test]
async fn a_client_update_on_a_refused_restore_is_storage() {
    let (server, _clock) = server_with(|_| {}).await;
    insert(&server, "shared", &["d1"], "alice");
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    let gate = rooms.hold_next_append();
    let restore = {
        let (rooms, target) = (rooms.clone(), target(&server, "d1"));
        let options = AppendOptions { source: BatchSource::Users(vec![test_user(test_id("alice"), "user")]), ..restore_options() };
        ferrobase_spawn::spawn(async move { rooms.server_restore(&target, version_of("v"), options).await })
    };
    gate.reached().await;
    // The room's document holds the restore's blocks: a client update of its full state holds them too.
    let state = rooms.room(&DocumentId::from(document.as_str())).unwrap().encode_state().unwrap();
    send(&mut a, &document, 1, state).await;
    give(&server, "shared", "d1", "bob").await;
    assert!(role(&mut a).await, "alice no longer edits d1");
    gate.release();
    assert_eq!(restore.await.unwrap(), Err(ServerAppendError::NotAllowed));
    assert_eq!(error_code(&next_yjs(&mut a).await, 1), "storage", "the server blocks left with the refused restore");
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// M-11: a batch closes at `yjs.batchMaxBytes` with no wait for its window; under the bound it waits for the window.
#[tokio::test]
async fn a_batch_closes_at_batch_max_bytes() {
    let (server, _clock, document, mut a, mut b) = two_clients("docs", |yjs| yjs.batch_max_bytes = 40).await;
    send(&mut a, &document, 1, item(A_ID, 0, None, "short")).await;
    probe(&mut a).await;
    assert_eq!(rows(&server, &document), 0, "under the bound the batch waits for its window");
    // Over the bound: the batch closes now, and the clock does not move.
    a.send_yjs(&frame(FrameKind::Update, &document, 2, item(A_ID, 5, Some((A_ID, 4)), &"y".repeat(40)))).await;
    assert_eq!(ack(&mut a, 1).await, 1);
    assert_eq!(ack(&mut a, 2).await, 1);
    assert_eq!(broadcast(&mut b).await, 1);
    assert_eq!(rows(&server, &document), 1);
}

/// M-11: a log under `yjs.compactLogBytes` does not compact, and one over it compacts with few rows; after a
/// checkpoint, a log over `compactLogBytes` but under `compactRatio` times the checkpoint does not compact, and one over
/// both does.
#[tokio::test]
async fn compaction_by_log_bytes_and_by_ratio() {
    let (server, clock, document, mut a, _b) = two_clients("docs", |yjs| {
        yjs.compact_log_bytes = 50;
        yjs.compact_ratio = 1.0;
        yjs.compact_max_rows = 1_000;
    })
    .await;
    insert(&server, "docs", &["d2"], "alice");
    let rooms = server.hub.rooms().clone();
    // A server append to another document: the writer takes it after the end of the round of each commit before it,
    // with the compaction of that round if one is due.
    let probe_writer = |seq| {
        let (rooms, other) = (rooms.clone(), target(&server, "d2"));
        async move {
            let origin = (seq > 1).then(|| (9, seq - 2));
            assert_eq!(rooms.server_append(&other, item(9, seq - 1, origin, "p"), server_options()).await, Ok(seq));
        }
    };
    // About 20 bytes of log, under `compactLogBytes`.
    send(&mut a, &document, 1, item(A_ID, 0, None, &"a".repeat(10))).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    probe_writer(1).await;
    assert_eq!(rooms.checkpoints(), 0, "a log under compactLogBytes is not compacted");
    send(&mut a, &document, 2, item(A_ID, 10, Some((A_ID, 9)), &"b".repeat(190))).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 2).await, 2);
    rooms.until("a compaction by the log bytes", |rooms| rooms.checkpoints() == 1).await;
    // About 110 bytes of log: over `compactLogBytes`, under the checkpoint of about 210 bytes.
    send(&mut a, &document, 3, item(A_ID, 200, Some((A_ID, 199)), &"c".repeat(100))).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 3).await, 3);
    probe_writer(2).await;
    assert_eq!((rooms.checkpoints(), rows(&server, &document)), (1, 1), "the ratio rule holds the log");
    send(&mut a, &document, 4, item(A_ID, 300, Some((A_ID, 299)), &"d".repeat(150))).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 4).await, 4);
    rooms.until("a compaction over both", |rooms| rooms.checkpoints() == 2).await;
    assert_eq!(rows(&server, &document), 0);
    assert_eq!(stored(&server, &document), in_room(&server, &document));
}

/// M-11: a server append and a restore whose weight takes the applies of the hub over `yjs.applyBudgetBytes` are
/// `ServerBusy` at once; after the held apply, both commit.
#[tokio::test]
async fn a_server_append_and_a_restore_over_the_budget_are_server_busy() {
    let (server, clock) = server_with(|yjs| yjs.apply_budget_bytes = 799).await;
    insert(&server, "docs", &["d1", "d2"], "alice");
    let (document, other) = (document_of("d1"), document_of("d2"));
    let rooms = server.hub.rooms().clone();
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    open(&mut a, &other).await;
    // One struct in the store of d1: the restore's copy of the committed state weighs 400.
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 0, None, "s"), server_options()).await, Ok(1));
    assert_eq!(broadcast(&mut a).await, 1);
    // An apply of d2 holds 400 of the budget.
    let gate = rooms.hold_next_apply();
    a.send_yjs(&frame(FrameKind::Update, &other, 1, item(A_ID, 0, None, "a"))).await;
    gate.reached().await;
    let (guard, d1) = (ferrobase_sync::test_support::HANG_GUARD, target(&server, "d1"));
    let append = rooms.server_append(&d1, item(9, 1, Some((9, 0)), "t"), server_options());
    assert_eq!(tokio::time::timeout(guard, append).await.expect("answered at once"), Err(ServerAppendError::ServerBusy));
    let restore = rooms.server_restore(&d1, version_of("v"), restore_options());
    assert_eq!(tokio::time::timeout(guard, restore).await.expect("answered at once"), Err(ServerAppendError::ServerBusy));
    gate.release();
    assert!(settle(&mut a, &other).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut a, 1).await, 1);
    // The restore first: its copy of one struct (400) and the weight of the restore fit the budget alone.
    assert_eq!(rooms.server_restore(&target(&server, "d1"), version_of("v"), restore_options()).await, Ok(2));
    assert_eq!(rooms.server_append(&target(&server, "d1"), item(9, 1, Some((9, 0)), "t"), server_options()).await, Ok(3));
    assert_eq!(rows(&server, &document), 3);
}
