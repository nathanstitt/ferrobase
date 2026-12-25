//! The Yjs rooms and the binary path of the socket (plan 2d-3 Task 9; spec 2d sections 11.1, 11.4, 12.1-12.4, 12.6):
//! the open with its `state_reply`, its refusals, the binary bucket, the chunked reply with its window, the life of a
//! room (idle, park, broken), the server client id of a room, and the inbound transfers of a connection (ruling 41).
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::yjs::{AppendBatch, BatchSource, DocumentId};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    rooms::{RoomState, Rooms},
    test_support::{
        Client, Frame, TEST_SCHEMA_VERSION, TestClock, TestServer, start, start_with_config, start_with_config_and_clock, test_id,
    },
    yjs_wire::{ChunkHeader, FrameKind, YjsFrame, chunk_ack_payload, read_chunk_ack, read_state_reply, ulid_bytes},
};
use ferrobase_yjs::{PRODUCTION_READ_LIMITS, YDoc, scan_update, server_client_id};
use serde_json::{Value, json};

/// `docs`: a user reads and edits the rows that the user owns. `shared`: every user reads each row, and the owner edits.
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
        }
    }
}"#;

/// The fixed Yjs client id of the content of the tests.
const WRITER: u8 = 7;

/// A clock at a fixed time, for the tests whose times run on the test clock.
fn clock() -> TestClock {
    TestClock::at(1_800_000_000_000)
}

/// The document id of the row `name`: `b` and the name.
fn document_of(name: &str) -> String {
    test_id(&format!("b{name}"))
}

/// The 128 bits of a document id.
fn bits(document: &str) -> [u8; 16] {
    ulid_bytes(&DocumentId::from(document)).expect("a test id is a ULID")
}

/// Inserts the rows `names` of `collection`, each with its own document, owned by `owner`.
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

/// A lib0 string: its length in bytes, then its UTF-8 bytes.
fn varstring(text: &str, out: &mut Vec<u8>) {
    varuint(u64::try_from(text.len()).unwrap(), out);
    out.extend_from_slice(text.as_bytes());
}

/// A Yjs v1 update of the client `WRITER`: the text `text` (ASCII) at the start of the root text `t`, from clock 0.
fn text_update(text: &str) -> Vec<u8> {
    let mut update = Vec::new();
    // One client, one struct: the client and its first clock.
    varuint(1, &mut update);
    varuint(1, &mut update);
    varuint(u64::from(WRITER), &mut update);
    varuint(0, &mut update);
    // An item of string content (kind 4) with no origin, no right origin and no parent key: its parent is a root.
    update.push(4);
    varuint(1, &mut update);
    varstring("t", &mut update);
    varstring(text, &mut update);
    // An empty delete set.
    varuint(0, &mut update);
    update
}

/// Appends `update` to the document of the row `name` as the server, and gives the new document sequence.
fn append(server: &TestServer, name: &str, update: Vec<u8>) -> u64 {
    let batch = AppendBatch {
        document: DocumentId::from(document_of(name)),
        data: update,
        source: BatchSource::Server { notify_from: None },
        expect_seq: None,
        version: None,
        database_id: None,
    };
    let appended = server.database.yjs_append(vec![batch]).unwrap();
    appended[0].outcome.unwrap()
}

/// The state vector of a document that holds `text` of `WRITER` and nothing else.
fn state_vector_of(text: &str) -> Vec<u8> {
    let mut vector = Vec::new();
    varuint(1, &mut vector);
    varuint(u64::from(WRITER), &mut vector);
    varuint(u64::try_from(text.len()).unwrap(), &mut vector);
    vector
}

/// A frame of the client.
fn frame(kind: FrameKind, document: &str, seq: u64, payload: Vec<u8>) -> YjsFrame {
    YjsFrame { kind, document: bits(document), seq, payload: Bytes::from(payload) }
}

/// A `state_request` with the empty state vector.
fn state_request(document: &str) -> YjsFrame {
    frame(FrameKind::StateRequest, document, 0, vec![0])
}

/// The code of a `closed` or an `error` frame of `kind`.
fn code_of(frame: &YjsFrame, kind: FrameKind) -> String {
    assert_eq!(frame.kind, kind, "{frame:?}");
    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
    body["code"].as_str().unwrap().to_string()
}

/// Sends a `state_request` with the empty state vector and reads the answer.
async fn open(client: &mut Client, document: &str) -> YjsFrame {
    client.send_yjs(&state_request(document)).await;
    client.next_binary().await
}

/// Sends a `ping` and asserts that its `pong` is the next frame: the server sent nothing before it.
async fn probe(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next_frame().await, Frame::Json(json!({"t": "pong"})), "a frame came before the pong");
}

/// R1: the reply of a new local document holds the full state, and the reply of a client with the state an empty diff.
#[tokio::test]
async fn open_gets_a_state_reply() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let seq = append(&server, "d1", text_update("hello"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let document = document_of("d1");
    let reply = open(&mut client, &document).await;
    assert_eq!((reply.kind, reply.document, reply.seq), (FrameKind::StateReply, bits(&document), seq), "{reply:?}");
    let parts = read_state_reply(&reply.payload).unwrap();
    assert!(!parts.read_only, "the owner edits");
    assert_eq!(parts.state_vector, state_vector_of("hello").as_slice());
    let mirror = YDoc::new(99);
    mirror.apply(parts.diff).unwrap();
    assert_eq!(mirror.state_vector().unwrap(), state_vector_of("hello"), "the diff of the empty state vector is the full state");
    // The twin: a client that holds the state gets an empty diff.
    client.send_yjs(&frame(FrameKind::StateRequest, &document, seq, parts.state_vector.to_vec())).await;
    let again = client.next_binary().await;
    let parts = read_state_reply(&again.payload).unwrap();
    let scan = scan_update(parts.diff, &PRODUCTION_READ_LIMITS).unwrap();
    assert_eq!((scan.structs, scan.delete_ranges()), (0, 0), "{:?}", parts.diff);
}

/// R2: a document id that no `_yjs_documents` row has.
#[tokio::test]
async fn unknown_document_is_closed() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let answer = open(&mut client, &test_id("nothing")).await;
    assert_eq!(code_of(&answer, FrameKind::Close), "unknown_document");
    // The twin: a document that exists opens.
    assert_eq!(open(&mut client, &document_of("d1")).await.kind, FrameKind::StateReply);
}

/// R3: the read rule of the row refuses bob; alice reads.
#[tokio::test]
async fn a_reader_without_the_read_rule_is_not_allowed() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    append(&server, "d1", text_update("secret"));
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let answer = open(&mut bob, &document_of("d1")).await;
    assert_eq!(code_of(&answer, FrameKind::Close), "not_allowed");
    // The read rule comes before the load: a refused open makes no room and reads no document.
    assert_eq!((server.hub.rooms().count(), server.hub.rooms().state(&DocumentId::from(document_of("d1")))), (0, None));
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut alice, &document_of("d1")).await.kind, FrameKind::StateReply);
    assert_eq!(server.hub.rooms().room(&DocumentId::from(document_of("d1"))).unwrap().connections(), 1, "bob is not in the room");
}

/// The role: a reader whom the update rule refuses gets the read-only flag.
#[tokio::test]
async fn a_reader_without_the_update_rule_is_read_only() {
    let server = start(SCHEMA).await;
    insert(&server, "shared", &["s1"], "alice");
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let reply = open(&mut bob, &document_of("s1")).await;
    assert!(read_state_reply(&reply.payload).unwrap().read_only, "bob reads and does not edit");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let reply = open(&mut alice, &document_of("s1")).await;
    assert!(!read_state_reply(&reply.payload).unwrap().read_only, "the owner edits");
}

/// R4: `yjs.maxDocumentsPerConnection` (32): the 33rd open document is `too_many_documents`.
#[tokio::test]
async fn the_33rd_document_is_too_many() {
    let server = start(SCHEMA).await;
    let names: Vec<String> = (0..33).map(|n| format!("d{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    insert(&server, "docs", &names, "alice");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for name in &names[..32] {
        assert_eq!(open(&mut client, &document_of(name)).await.kind, FrameKind::StateReply, "{name}");
    }
    let answer = open(&mut client, &document_of(names[32])).await;
    assert_eq!(code_of(&answer, FrameKind::Close), "too_many_documents");
    // The count comes before the load: the refused open makes no room.
    assert_eq!(server.hub.rooms().state(&DocumentId::from(document_of(names[32]))), None);
    assert_eq!(server.hub.rooms().count(), 32);
    // The twin: after a close, the 33rd opens.
    client.send_yjs(&frame(FrameKind::Close, &document_of(names[0]), 0, Vec::new())).await;
    assert_eq!(open(&mut client, &document_of(names[32])).await.kind, FrameKind::StateReply);
}

/// R5: binary frames take tokens of their own bucket (`yjs.rateBurst` 400 on the test clock), not of the text bucket.
#[tokio::test]
async fn binary_frames_have_their_own_bucket() {
    let clock = clock();
    let server = start_with_config_and_clock(SCHEMA, HubConfig::default(), clock.clone()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let unopened = test_id("nothing");
    let close = frame(FrameKind::Close, &unopened, 0, Vec::new());
    let refusals = |frame: Frame| match frame {
        Frame::Json(message) => message["code"].as_str().map(str::to_string),
        Frame::Binary(binary) => Some(code_of(&binary, FrameKind::Error)),
    };
    for _ in 0..300 {
        client.send_yjs(&close).await;
    }
    for _ in 0..300 {
        assert_eq!(refusals(client.next_frame().await).as_deref(), Some("invalid_message"));
    }
    // The text bucket is untouched: each text frame is answered, none is `rate_limited`.
    for _ in 0..100 {
        client.send_text("not json".to_string()).await;
    }
    for _ in 0..100 {
        assert_ne!(refusals(client.next_frame().await).as_deref(), Some("rate_limited"));
    }
    for _ in 0..100 {
        client.send_yjs(&close).await;
    }
    for _ in 0..100 {
        assert_eq!(refusals(client.next_frame().await).as_deref(), Some("invalid_message"));
    }
    // Frame 401 in the burst.
    client.send_yjs(&close).await;
    let refused = client.next_binary().await;
    assert_eq!((code_of(&refused, FrameKind::Error), refused.document), ("rate_limited".to_string(), bits(&unopened)));
    // Awareness over the rate is dropped with no error (spec 12.5).
    client.send_yjs(&frame(FrameKind::Awareness, &unopened, 0, vec![0])).await;
    probe(&mut client).await;
    // The twin: 10 ms of the clock give one token (100 a second).
    clock.advance(Duration::from_millis(10));
    client.send_yjs(&close).await;
    assert_eq!(refusals(client.next_frame().await).as_deref(), Some("invalid_message"));
}

/// R6: a `state_reply` over `yjs.chunkBytes` goes as chunks, at most `yjs.chunkWindow` (8) before a `chunk_ack`.
#[tokio::test]
async fn a_large_state_reply_is_chunked_with_the_window() {
    let limits = Limits { yjs: YjsLimits { chunk_bytes: 65_536, ..YjsLimits::default() }, ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    insert(&server, "docs", &["d1"], "alice");
    let text = "q".repeat(1 << 20);
    let seq = append(&server, "d1", text_update(&text));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let document = document_of("d1");
    client.send_yjs(&state_request(&document)).await;
    let mut payload = Vec::new();
    let mut next = 0u32;
    let (transfer, count) = loop {
        let mut header = None;
        for _ in 0..8 {
            let chunk = client.next_binary().await;
            assert_eq!((chunk.kind, chunk.seq), (FrameKind::Chunk, seq), "{chunk:?}");
            let (read, data) = ChunkHeader::read(&chunk.payload).unwrap();
            assert_eq!((read.inner, read.index), (FrameKind::StateReply, next));
            payload.extend_from_slice(data);
            next += 1;
            header = Some(read);
            if next == read.count {
                break;
            }
        }
        let header = header.unwrap();
        if next == header.count {
            break (header.transfer, header.count);
        }
        // No ninth chunk comes before the ack.
        probe(&mut client).await;
        client.send_yjs(&frame(FrameKind::ChunkAck, &document, 0, chunk_ack_payload(header.transfer, next - 1).to_vec())).await;
    };
    assert!(count > 8, "the reply needs more than one window: {count}");
    client.send_yjs(&frame(FrameKind::ChunkAck, &document, 0, chunk_ack_payload(transfer, count - 1).to_vec())).await;
    probe(&mut client).await;
    // The transfer is done: one more ack names no transfer.
    client.send_yjs(&frame(FrameKind::ChunkAck, &document, 0, chunk_ack_payload(transfer, count - 1).to_vec())).await;
    assert_eq!(code_of(&client.next_binary().await, FrameKind::Error), "transfer_order");
    let parts = read_state_reply(&payload).unwrap();
    let mirror = YDoc::new(99);
    mirror.apply(parts.diff).unwrap();
    assert_eq!(mirror.state_vector().unwrap(), state_vector_of(&text));
}

/// R7: at `yjs.maxOpenDocuments` (2 here) an open parks the idle room that was used least recently; with no idle room
/// it is `server_busy`.
#[tokio::test]
async fn the_lru_idle_room_parks_at_the_bound() {
    let limits = Limits { yjs: YjsLimits { max_open_documents: 2, ..YjsLimits::default() }, ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    insert(&server, "docs", &["a", "b", "c", "d"], "alice");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let state = |name: &str| server.hub.rooms().state(&DocumentId::from(document_of(name)));
    let close = |name: &str| frame(FrameKind::Close, &document_of(name), 0, Vec::new());
    for name in ["a", "b"] {
        assert_eq!(open(&mut client, &document_of(name)).await.kind, FrameKind::StateReply);
    }
    for name in ["a", "b"] {
        client.send_yjs(&close(name)).await;
    }
    probe(&mut client).await;
    assert!(matches!((state("a"), state("b")), (Some(RoomState::Idle { .. }), Some(RoomState::Idle { .. }))));
    assert_eq!(open(&mut client, &document_of("c")).await.kind, FrameKind::StateReply);
    assert_eq!(state("a"), None, "a was used least recently");
    assert!(matches!(state("b"), Some(RoomState::Idle { .. })));
    assert_eq!(open(&mut client, &document_of("d")).await.kind, FrameKind::StateReply);
    assert_eq!((state("b"), state("c"), state("d")), (None, Some(RoomState::Open), Some(RoomState::Open)));
    // No room is idle: the open is refused, and nothing parks.
    let answer = open(&mut client, &document_of("a")).await;
    assert_eq!(code_of(&answer, FrameKind::Close), "server_busy");
    assert_eq!((state("a"), server.hub.rooms().count()), (None, 2));
    // The twin: after a close, the open parks that room.
    client.send_yjs(&close("c")).await;
    assert_eq!(open(&mut client, &document_of("a")).await.kind, FrameKind::StateReply);
    assert_eq!((state("a"), state("c")), (Some(RoomState::Open), None));
}

/// R8: a load that fails gives `closed` `storage`; the room does not stay, and the next open loads again.
#[tokio::test]
async fn a_broken_room_loads_again() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    append(&server, "d1", text_update("hello"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    server.hub.rooms().fail_next_loads(1);
    let answer = open(&mut client, &document_of("d1")).await;
    assert_eq!(code_of(&answer, FrameKind::Close), "storage");
    assert_eq!(server.hub.rooms().state(&DocumentId::from(document_of("d1"))), None);
    let reply = open(&mut client, &document_of("d1")).await;
    assert_eq!(read_state_reply(&reply.payload).unwrap().state_vector, state_vector_of("hello").as_slice());
}

/// R9: a frame for a document that the connection has not opened is a JSON `invalid_message` that names the document.
#[tokio::test]
async fn a_frame_for_an_unopened_document_is_invalid_message() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let document = document_of("d1");
    for kind in [FrameKind::Close, FrameKind::Update, FrameKind::Awareness, FrameKind::ChunkAck, FrameKind::Chunk] {
        client.send_yjs(&frame(kind, &document, 1, vec![0, 0])).await;
        let Frame::Json(answer) = client.next_frame().await else { panic!("a JSON error for {kind:?}") };
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{kind:?}: {answer}");
        assert_eq!(answer["id"], json!(format!("y:{document}")), "{answer}");
    }
    // The twin: after the open, a `close` is taken with no error.
    assert_eq!(open(&mut client, &document).await.kind, FrameKind::StateReply);
    // A kind that only the server sends is refused also for an open document.
    for kind in [FrameKind::StateReply, FrameKind::Ack, FrameKind::Error] {
        client.send_yjs(&frame(kind, &document, 1, vec![0, 0])).await;
        let Frame::Json(answer) = client.next_frame().await else { panic!("a JSON error for {kind:?}") };
        assert_eq!(answer["code"], "invalid_message", "{kind:?}: {answer}");
    }
    client.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    probe(&mut client).await;
    assert!(matches!(server.hub.rooms().state(&DocumentId::from(document)), Some(RoomState::Idle { .. })));
}

/// A binary frame before `hello` is a JSON `invalid_message`.
#[tokio::test]
async fn a_binary_frame_before_hello_is_invalid_message() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let mut client = Client::connect_raw(server.port).await;
    client.send_yjs(&state_request(&document_of("d1"))).await;
    let Frame::Json(answer) = client.next_frame().await else { panic!("a JSON error") };
    assert_eq!(answer["code"], "invalid_message", "{answer}");
    assert_eq!(server.hub.rooms().count(), 0, "no room opened");
}

/// R10: the room's server client id is `server_client_id(database_id())` of its load; after an unclean start the
/// database id is new, and so is the id of the next load.
#[tokio::test]
async fn the_room_takes_the_server_id_of_the_database_at_load() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = DocumentId::from(document_of("d1"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, document.as_str()).await.kind, FrameKind::StateReply);
    let old_id = server.database.database_id().unwrap();
    let old_server_id = server.hub.rooms().server_id(&document).unwrap();
    assert_eq!(old_server_id, server_client_id(old_id));
    drop(client);
    let server = server.restart_unclean(TEST_SCHEMA_VERSION).await;
    let new_id = server.database.database_id().unwrap();
    assert_ne!(new_id, old_id, "an unclean start gives the database a new id");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, document.as_str()).await.kind, FrameKind::StateReply);
    let new_server_id = server.hub.rooms().server_id(&document).unwrap();
    assert_eq!(new_server_id, server_client_id(new_id));
    assert_ne!(new_server_id, old_server_id);
}

/// An idle room parks after `yjs.parkAfterMs` on the clock, and not before.
#[tokio::test]
async fn an_idle_room_parks_after_the_park_time() {
    let clock = clock();
    let server = start_with_config_and_clock(SCHEMA, HubConfig::default(), clock.clone()).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = DocumentId::from(document_of("d1"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, document.as_str()).await.kind, FrameKind::StateReply);
    let waits = clock.waits();
    client.send_yjs(&frame(FrameKind::Close, document.as_str(), 0, Vec::new())).await;
    probe(&mut client).await;
    assert!(matches!(server.hub.rooms().state(&document), Some(RoomState::Idle { .. })));
    // The park task waits on the clock.
    clock.sleeping(waits + 1).await;
    clock.advance(YjsLimits::default().park_after - Duration::from_millis(1));
    assert_eq!(clock.waits(), waits + 1, "the park time has not come");
    assert!(matches!(server.hub.rooms().state(&document), Some(RoomState::Idle { .. })));
    clock.advance(Duration::from_millis(1));
    server.hub.rooms().until("the room parks", |rooms| rooms.state(&document).is_none()).await;
    // A new open loads the room again.
    assert_eq!(open(&mut client, document.as_str()).await.kind, FrameKind::StateReply);
}

/// The first chunk of an inbound transfer of `count` chunks of `total` bytes.
fn first_chunk(document: &str, seq: u64, count: u32, total: u64, data: &[u8]) -> YjsFrame {
    let header = ChunkHeader { inner: FrameKind::Update, transfer: 1, index: 0, count, total_bytes: total };
    frame(FrameKind::Chunk, document, seq, header.write(data))
}

/// The limits of the tests of inbound transfers: transfers of at most 1,000 bytes, chunks of at most 100.
fn transfer_limits() -> HubConfig {
    let yjs = YjsLimits { max_transfer_bytes: 1_000, chunk_bytes: 100, ..YjsLimits::default() };
    HubConfig { limits: Limits { yjs, ..Limits::default() }, ..HubConfig::default() }
}

/// Reads the `chunk_ack` of chunk `index` of transfer 1 of `document`.
async fn expect_chunk_ack(client: &mut Client, document: &str, index: u32) {
    let ack = client.next_binary().await;
    assert_eq!((ack.kind, ack.document), (FrameKind::ChunkAck, bits(document)), "{ack:?}");
    assert_eq!(read_chunk_ack(&ack.payload).unwrap(), (1, index));
}

/// Ruling 41: the transfers of one connection hold at most `yjs.maxTransferBytes` of the hub's budget at a time; over it
/// is `server_busy` for that connection only.
#[tokio::test]
async fn one_connection_holds_at_most_the_largest_transfer() {
    let server = start_with_config(SCHEMA, transfer_limits()).await;
    insert(&server, "docs", &["a", "b"], "alice");
    let (a, b) = (document_of("a"), document_of("b"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for document in [&a, &b] {
        assert_eq!(open(&mut client, document).await.kind, FrameKind::StateReply);
    }
    client.send_yjs(&first_chunk(&a, 1, 6, 600, &[1; 100])).await;
    expect_chunk_ack(&mut client, &a, 0).await;
    client.send_yjs(&first_chunk(&b, 1, 5, 500, &[1; 100])).await;
    let refused = client.next_binary().await;
    assert_eq!((code_of(&refused, FrameKind::Error), refused.document, refused.seq), ("server_busy".to_string(), bits(&b), 1));
    assert_eq!(server.hub.rooms().reassembly_used(), 600);
    // The twin: a transfer that fits in the cap of the connection starts.
    client.send_yjs(&first_chunk(&b, 1, 4, 400, &[1; 100])).await;
    expect_chunk_ack(&mut client, &b, 0).await;
    assert_eq!(server.hub.rooms().reassembly_used(), 1_000);
    // Another connection has a cap of its own.
    let mut other = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut other, &a).await.kind, FrameKind::StateReply);
    other.send_yjs(&first_chunk(&a, 1, 6, 600, &[1; 100])).await;
    expect_chunk_ack(&mut other, &a, 0).await;
    assert_eq!(server.hub.rooms().reassembly_used(), 1_600);
}

/// A second transfer of the same document is `transfer_order`: both go, and the budget is back at its start value; the
/// socket stays open, and a new transfer then starts.
#[tokio::test]
async fn a_second_transfer_of_a_document_is_transfer_order() {
    let server = start_with_config(SCHEMA, transfer_limits()).await;
    insert(&server, "docs", &["a"], "alice");
    let a = document_of("a");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, &a).await.kind, FrameKind::StateReply);
    client.send_yjs(&first_chunk(&a, 1, 3, 300, &[1; 100])).await;
    expect_chunk_ack(&mut client, &a, 0).await;
    assert_eq!(server.hub.rooms().reassembly_used(), 300);
    client.send_yjs(&first_chunk(&a, 2, 3, 300, &[1; 100])).await;
    let refused = client.next_binary().await;
    assert_eq!(code_of(&refused, FrameKind::Error), "transfer_order");
    assert_eq!(server.hub.rooms().reassembly_used(), 0, "the buffer is freed");
    // The twin: a new transfer starts after it.
    client.send_yjs(&first_chunk(&a, 3, 3, 300, &[1; 100])).await;
    expect_chunk_ack(&mut client, &a, 0).await;
    assert_eq!(server.hub.rooms().reassembly_used(), 300);
    // A chunk with another `seq` than its transfer: the transfer goes.
    let second = ChunkHeader { inner: FrameKind::Update, transfer: 1, index: 1, count: 3, total_bytes: 300 };
    client.send_yjs(&frame(FrameKind::Chunk, &a, 4, second.write(&[1; 100]))).await;
    let refused = client.next_binary().await;
    assert_eq!((code_of(&refused, FrameKind::Error), refused.seq), ("transfer_order".to_string(), 4));
    assert_eq!(server.hub.rooms().reassembly_used(), 0);
    // A chunk after 0 with no transfer.
    client.send_yjs(&frame(FrameKind::Chunk, &a, 3, second.write(&[1; 100]))).await;
    assert_eq!(code_of(&client.next_binary().await, FrameKind::Error), "transfer_order");
    assert_eq!(server.hub.rooms().reassembly_used(), 0);
}

/// The scopes of an API token: with no `read` it opens no document; with no `write` it reads with the read-only flag.
#[tokio::test]
async fn the_scopes_of_an_api_token_bound_the_open() {
    use ferrobase_sync::test_support::TestAuthenticator;
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let (mut writer, _) = Client::connect_with_token(server.port, &TestAuthenticator::write_only_api_token(&test_id("alice"), "t1")).await;
    assert_eq!(code_of(&open(&mut writer, &document_of("d1")).await, FrameKind::Close), "not_allowed");
    let (mut reader, _) = Client::connect_with_token(server.port, &TestAuthenticator::read_only_api_token(&test_id("alice"), "t2")).await;
    let reply = open(&mut reader, &document_of("d1")).await;
    assert!(read_state_reply(&reply.payload).unwrap().read_only, "a token with no write scope reads only");
}

/// A state vector that does not decode closes the open with `invalid_message`; the connection does not join the room.
#[tokio::test]
async fn a_state_vector_that_does_not_decode_is_invalid_message() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let document = document_of("d1");
    client.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0xff])).await;
    assert_eq!(code_of(&client.next_binary().await, FrameKind::Close), "invalid_message");
    assert_eq!(server.hub.rooms().room(&DocumentId::from(document.as_str())).unwrap().connections(), 0);
    // The twin: the empty state vector opens.
    assert_eq!(open(&mut client, &document).await.kind, FrameKind::StateReply);
}

/// A client does not send a `state_reply`, also not as chunks.
#[tokio::test]
async fn a_chunked_state_reply_from_a_client_is_refused() {
    let server = start_with_config(SCHEMA, transfer_limits()).await;
    insert(&server, "docs", &["a"], "alice");
    let a = document_of("a");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, &a).await.kind, FrameKind::StateReply);
    let header = ChunkHeader { inner: FrameKind::StateReply, transfer: 1, index: 0, count: 3, total_bytes: 300 };
    client.send_yjs(&frame(FrameKind::Chunk, &a, 1, header.write(&[1; 100]))).await;
    let Frame::Json(answer) = client.next_frame().await else { panic!("a JSON error") };
    assert_eq!(answer["code"], "invalid_message", "{answer}");
    assert_eq!(server.hub.rooms().reassembly_used(), 0);
    // The twin: a chunk of an update starts a transfer.
    client.send_yjs(&first_chunk(&a, 1, 3, 300, &[1; 100])).await;
    expect_chunk_ack(&mut client, &a, 0).await;
}

/// A transfer with no chunk for `yjs.transferIdleMs` on the clock is `transfer_order`, and its bytes go back.
#[tokio::test]
async fn a_stalled_transfer_is_transfer_order() {
    let clock = clock();
    let server = start_with_config_and_clock(SCHEMA, transfer_limits(), clock.clone()).await;
    insert(&server, "docs", &["a"], "alice");
    let a = document_of("a");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, &a).await.kind, FrameKind::StateReply);
    client.send_yjs(&first_chunk(&a, 4, 3, 300, &[1; 100])).await;
    expect_chunk_ack(&mut client, &a, 0).await;
    clock.advance(YjsLimits::default().transfer_idle - Duration::from_millis(1));
    probe(&mut client).await;
    assert_eq!(server.hub.rooms().reassembly_used(), 300, "the transfer still runs");
    clock.advance(Duration::from_millis(1));
    let refused = client.next_binary().await;
    assert_eq!((code_of(&refused, FrameKind::Error), refused.seq), ("transfer_order".to_string(), 4));
    assert_eq!(server.hub.rooms().reassembly_used(), 0);
}

/// A connection that sends no `chunk_ack` for `yjs.transferIdleMs` leaves the room with `closed` `slow_client`; the
/// socket stays open.
#[tokio::test]
async fn a_connection_with_no_chunk_ack_is_a_slow_client() {
    let clock = clock();
    let yjs = YjsLimits { chunk_bytes: 1_024, ..YjsLimits::default() };
    let config = HubConfig { limits: Limits { yjs, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config_and_clock(SCHEMA, config, clock.clone()).await;
    insert(&server, "docs", &["a"], "alice");
    append(&server, "a", text_update(&"q".repeat(20_000)));
    let a = document_of("a");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send_yjs(&state_request(&a)).await;
    for _ in 0..8 {
        assert_eq!(client.next_binary().await.kind, FrameKind::Chunk);
    }
    clock.advance(YjsLimits::default().transfer_idle - Duration::from_millis(1));
    probe(&mut client).await;
    let document = DocumentId::from(a.as_str());
    assert_eq!(server.hub.rooms().room(&document).unwrap().connections(), 1, "the connection is in the room");
    clock.advance(Duration::from_millis(1));
    let closed = client.next_binary().await;
    assert_eq!(code_of(&closed, FrameKind::Close), "slow_client");
    assert_eq!(server.hub.rooms().room(&document).unwrap().connections(), 0);
    probe(&mut client).await;
}

/// Reads the frames of a commit of a subscription up to its `commit` frame; a binary frame among them fails the test.
async fn commit_frames(client: &mut Client) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let Frame::Json(frame) = client.next_frame().await else { panic!("a binary frame came before the commit: {frames:?}") };
        let done = frame["t"] == "commit";
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

/// I2 (spec 12.3): an open is pending work of the connection. While its load waits at a gate, `ping` is answered and a
/// commit of a subscription arrives; after the release the `state_reply` comes.
#[tokio::test]
async fn a_load_does_not_hold_the_connection() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = DocumentId::from(document_of("d1"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/shared", "where": null})).await;
    assert!(matches!(client.next_frame().await, Frame::Json(_)), "the answer of the sub");
    let gate = server.hub.rooms().hold_next_load();
    client.send_yjs(&state_request(document.as_str())).await;
    server.hub.rooms().until("the load waits at the gate", |rooms| rooms.state(&document) == Some(RoomState::Loading)).await;
    probe(&mut client).await;
    insert(&server, "shared", &["s1"], "alice");
    let frames = commit_frames(&mut client).await;
    assert!(frames.len() >= 2, "a change and its commit: {frames:?}");
    assert_eq!(server.hub.rooms().state(&document), Some(RoomState::Loading), "the load still waits");
    gate.release();
    assert_eq!(client.next_binary().await.kind, FrameKind::StateReply);
}

/// I2: the frames of a document whose open runs wait, at most `RATE_BURST` (4 here); one more is `rate_limited`. The
/// frames that waited run after the `state_reply`, in order.
#[tokio::test]
async fn the_frames_that_wait_for_an_open_are_bounded() {
    let limits = Limits { rate_burst: 4, ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = DocumentId::from(document_of("d1"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let gate = server.hub.rooms().hold_next_load();
    client.send_yjs(&state_request(document.as_str())).await;
    server.hub.rooms().until("the load waits at the gate", |rooms| rooms.state(&document) == Some(RoomState::Loading)).await;
    // Three awareness frames (with no entry) and a `close`: four frames wait, none is refused.
    for _ in 0..3 {
        client.send_yjs(&frame(FrameKind::Awareness, document.as_str(), 0, vec![0])).await;
    }
    client.send_yjs(&frame(FrameKind::Close, document.as_str(), 0, Vec::new())).await;
    probe(&mut client).await;
    // One more frame is refused. An awareness frame over the bound is dropped with no error (Task 11).
    client.send_yjs(&frame(FrameKind::Update, document.as_str(), 9, vec![0])).await;
    let refused = client.next_binary().await;
    assert_eq!((code_of(&refused, FrameKind::Error), refused.seq), ("rate_limited".to_string(), 9));
    gate.release();
    assert_eq!(client.next_binary().await.kind, FrameKind::StateReply);
    // The `close` that waited ran after the reply: the room is idle.
    server.hub.rooms().until("the room is idle", |rooms| matches!(rooms.state(&document), Some(RoomState::Idle { .. }))).await;
    probe(&mut client).await;
}

/// A connection that ends while its open waits for the load: the load goes on, and the loaded room, which no open holds
/// any more, is idle (it parks in time and does not hold a place of `yjs.maxOpenDocuments` for ever).
#[tokio::test]
async fn a_room_whose_opens_went_away_during_the_load_is_idle() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = DocumentId::from(document_of("d1"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let gate = server.hub.rooms().hold_next_load();
    client.send_yjs(&state_request(document.as_str())).await;
    server.hub.rooms().until("the load waits at the gate", |rooms| rooms.state(&document) == Some(RoomState::Loading)).await;
    drop(client);
    let gone = |rooms: &Rooms| rooms.room(&document).is_some_and(|room| room.openers() == 0);
    server.hub.rooms().until("the open went away with its connection", gone).await;
    gate.release();
    server.hub.rooms().until("the loaded room is idle", |rooms| matches!(rooms.state(&document), Some(RoomState::Idle { .. }))).await;
}

/// I3 (ruling 42): a binary `state_request` of an impersonation connection runs the actor check first. An actor that may
/// no longer act gets the refusal with the id `y:<ULID>` and the close 4003, and no room is made; the twin's actor
/// opens.
#[tokio::test]
async fn an_impersonation_open_whose_actor_ended_is_refused() {
    use ferrobase_sync::{auth::SessionKind, test_support::TestAuthenticator};
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let alice = test_id("alice");
    let good = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "good");
    let gone = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "gone");
    server.authenticator.mark_session(&good);
    server.authenticator.mark_session(&gone);
    let (mut twin, _) = Client::connect_with_token(server.port, &good).await;
    let (mut client, _) = Client::connect_with_token(server.port, &gone).await;
    server.authenticator.end_actor(&gone);
    let document = document_of("d1");
    client.send_yjs(&state_request(&document)).await;
    let Frame::Json(answer) = client.next_frame().await else { panic!("a JSON refusal") };
    assert_eq!((answer["code"].as_str(), answer["id"].clone()), (Some("session_ended"), json!(format!("y:{document}"))), "{answer}");
    assert_eq!(client.next_or_close().await.err(), Some(Some(4003)), "the connection closes");
    assert_eq!(server.hub.rooms().count(), 0, "no room is made");
    assert_eq!(open(&mut twin, &document).await.kind, FrameKind::StateReply);
}

/// M3 (spec 11.1): a document that is poisoned at an encode breaks its room: each connection in it gets `closed`
/// `storage` and no longer has the document open; the next open loads again.
#[tokio::test]
async fn a_poisoned_room_closes_its_connections() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut first = Client::connect(server.port, &test_id("alice")).await;
    let mut second = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut first, &document).await.kind, FrameKind::StateReply);
    server.hub.rooms().poison_next_encode();
    assert_eq!(code_of(&open(&mut second, &document).await, FrameKind::Close), "storage");
    assert_eq!(code_of(&first.next_binary().await, FrameKind::Close), "storage");
    assert_eq!(server.hub.rooms().state(&DocumentId::from(document.as_str())), None);
    // The first connection forgot the document: its `close` is for a document that it has not opened.
    first.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    let Frame::Json(answer) = first.next_frame().await else { panic!("a JSON error") };
    assert_eq!(answer["code"], "invalid_message", "{answer}");
    // The twin: the next open loads again.
    assert_eq!(open(&mut first, &document).await.kind, FrameKind::StateReply);
}

/// M5 (rulings 9 and 46): a room takes the database id of its last load. A new id while the hub runs (the data-step
/// path) is a raise: the sync connection closes with 1012, the room that was loaded before loads again and takes the new
/// server id, and a room that loads now has the new id too.
#[tokio::test]
async fn a_room_keeps_the_server_id_of_its_load() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["a", "b"], "alice");
    let (a, b) = (DocumentId::from(document_of("a")), DocumentId::from(document_of("b")));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, a.as_str()).await.kind, FrameKind::StateReply);
    let old_id = server.database.database_id().unwrap();
    assert_eq!(server.hub.rooms().server_id(&a), Some(server_client_id(old_id)));
    server.database.with_writer(|conn| ferrobase_data::replace_database_id(conn).map(|_| ())).unwrap().unwrap();
    let new_id = server.database.database_id().unwrap();
    assert_ne!(new_id, old_id);
    let (_, code) = client.frames_until_close().await;
    assert_eq!(code, Some(1012), "the new id is a raise");
    let new_server_id = Some(server_client_id(new_id));
    server.hub.rooms().until("the reload of a", |rooms| rooms.server_id(&a) == new_server_id).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(open(&mut client, b.as_str()).await.kind, FrameKind::StateReply);
    assert_eq!(server.hub.rooms().server_id(&b), new_server_id, "b loaded after the change");
}
