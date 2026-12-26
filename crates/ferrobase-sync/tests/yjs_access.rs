//! The access recompute of the Yjs rooms (plan 2d-3 Task 12; spec 2d section 14.1; ruling 48): after a commit that
//! changes the row collection of a room, or a collection that its read rule or its update rule reads with `exists`, the
//! room checks the read rule and the update rule of each connection again. A lost read right closes the document for
//! the connection with `closed` `not_allowed`; a change between read-only and edit sends a new `state_reply` with an
//! empty diff; a deleted row closes the document with `closed` `unknown_document`, and the room parks. After a lasting
//! `not_allowed` on an update, the connection is read-only for the document until it opens it again
//! (`refused_read_only`).
//!
//! A frame of a room goes through the room's queue of the connection, which the connection reads after its socket: a
//! `ping` does not prove that no frame came. A test proves which frames came with a later frame that must come: an
//! update of the pad, a document that each client of a test has open, written by server code after the recheck. The
//! queue keeps the order, so the frames before the pad's update are those that the recheck sent. The batch window runs
//! on a `TestClock`; the Yjs client ids are fixed.
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::yjs::{AppendBatch, BatchSource, DocTarget, DocumentId};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    rooms::{AppendOptions, RecheckFault, Room, Rooms},
    test_support::{Client, Frame, TestClock, TestServer, start_with_config_and_clock, test_id},
    yjs_wire::{ChunkHeader, FrameKind, YjsFrame, chunk_ack_payload, read_ack, read_state_reply, ulid_bytes},
};
use serde_json::{Value, json};

/// `docs`: a member of a row (`members`) reads it; its owner and its editors (`editors`) edit it. `pads`: each user
/// reads and edits each row. `other` is read by no rule of a document.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "members": {
            "fields": { "doc": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "editors": {
            "fields": { "doc": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "other": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "pads": {
            "fields": { "body": { "type": "yjs", "required": true, "protectedKeys": [] } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "docs": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "body": { "type": "yjs", "required": true, "protectedKeys": [] }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "doc": { "_field": "id" }, "user": { "_user": "id" } } } },
                "create": {},
                "update": { "_or": [
                    { "owner": { "_eq": { "_user": "id" } } },
                    { "_exists": { "_collection": "editors", "_on": { "doc": { "_field": "id" }, "user": { "_user": "id" } } } }
                ] },
                "delete": {}
            }
        }
    }
}"#;

/// The batch window of the tests.
const WINDOW: Duration = Duration::from_millis(20);

/// The fixed Yjs client ids of the clients of the tests, and of the server code that writes the pad.
const A_ID: u64 = 7;
const B_ID: u64 = 8;
const PAD_ID: u64 = 99;
/// The Yjs client id of the server code that writes a document of a test, and of the large document.
const W_ID: u64 = 98;
const BIG_ID: u64 = 97;

/// The chunk size of the tests with a chunked `state_reply`: the document of `big_document` needs more than one window
/// (8 chunks).
const SMALL_CHUNKS: usize = 1_024;

/// A server with the default Yjs limits and the window `WINDOW`, on a test clock, with the pad row.
async fn server() -> (TestServer, TestClock) {
    server_with(|_| {}).await
}

/// `server` with the limits that `tune` changes.
async fn server_with(tune: impl FnOnce(&mut Limits)) -> (TestServer, TestClock) {
    let clock = TestClock::at(1_800_000_000_000);
    let mut limits = Limits { yjs: YjsLimits { batch_window: WINDOW, ..YjsLimits::default() }, ..Limits::default() };
    tune(&mut limits);
    let config = HubConfig { limits, ..HubConfig::default() };
    let server = start_with_config_and_clock(SCHEMA, config, clock.clone()).await;
    let row = json!({"id": test_id("pad"), "body": document_of("pad")});
    write(&server, json!([{"op": "insert", "collection": "notes/pads", "row": row}])).await;
    (server, clock)
}

/// Writes `ops` with full authority, waits until the rooms have checked the access of their connections after the
/// commit, and gives its sequence.
async fn write(server: &TestServer, ops: Value) -> u64 {
    let seq = server.write_full(ops).unwrap();
    server.hub.rooms().until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
    seq
}

/// The document id of the row `name`.
fn document_of(name: &str) -> String {
    test_id(&format!("b{name}"))
}

/// The 128 bits of a document id.
fn bits(document: &str) -> [u8; 16] {
    ulid_bytes(&DocumentId::from(document)).expect("a test id is a ULID")
}

/// Inserts the row `name` of `docs`, owned by `owner`, with the members `members`.
async fn insert_doc(server: &TestServer, name: &str, owner: &str, members: &[&str]) {
    let row = json!({"id": test_id(name), "owner": test_id(owner), "body": document_of(name)});
    let mut ops = vec![json!({"op": "insert", "collection": "notes/docs", "row": row})];
    ops.extend(members.iter().map(|user| link_op("members", name, user)));
    write(server, Value::Array(ops)).await;
}

/// The insert of the row of `collection` (`members` or `editors`) that links `user` to the row `name` of `docs`.
fn link_op(collection: &str, name: &str, user: &str) -> Value {
    let row = json!({"id": link_id(collection, name, user), "doc": test_id(name), "user": test_id(user)});
    json!({"op": "insert", "collection": format!("notes/{collection}"), "row": row})
}

/// The id of the row of `collection` that links `user` to the row `name`.
fn link_id(collection: &str, name: &str, user: &str) -> String {
    test_id(&format!("{}{user}{name}", &collection[..1]))
}

/// Links `user` to the row `name` with a row of `collection`, and gives the sequence of the commit.
async fn link(server: &TestServer, collection: &str, name: &str, user: &str) -> u64 {
    write(server, json!([link_op(collection, name, user)])).await
}

/// Deletes the row of `collection` that links `user` to the row `name`, and gives the sequence of the commit.
async fn unlink(server: &TestServer, collection: &str, name: &str, user: &str) -> u64 {
    write(server, json!([unlink_op(collection, name, user)])).await
}

/// The delete of the row of `collection` that links `user` to the row `name`.
fn unlink_op(collection: &str, name: &str, user: &str) -> Value {
    json!({"op": "delete", "collection": format!("notes/{collection}"), "id": link_id(collection, name, user)})
}

/// Gives the row `name` of `docs` to `owner`: the update rule of the row changes.
async fn give(server: &TestServer, name: &str, owner: &str) -> u64 {
    write(server, json!([give_op(name, owner)])).await
}

/// The update that gives the row `name` of `docs` to `owner`.
fn give_op(name: &str, owner: &str) -> Value {
    json!({"op": "update", "collection": "notes/docs", "id": test_id(name), "set": {"owner": test_id(owner)}})
}

/// The room of the row `name`.
fn room(server: &TestServer, name: &str) -> std::sync::Arc<Room> {
    server.hub.rooms().room(&DocumentId::from(document_of(name))).expect("the room is loaded")
}

/// Waits until the end of the last batch of the room of the row `name` has started (its count drops under the work lock,
/// before it sends its frames).
async fn committed(rooms: &Rooms, name: &str) {
    let document = DocumentId::from(document_of(name));
    rooms.until("the batch ends", |rooms| rooms.room(&document).is_some_and(|room| room.uncommitted() == 0)).await;
}

/// Waits until the room of `document` has sent (or held) the frames of each batch whose end started before: a new
/// connection joins the room under its work lock, which the end of a batch holds while it sends. The connection leaves
/// the room before this returns, so that a count of the room's connections does not have it.
async fn sent(server: &TestServer, document: &str) {
    let mut probe = Client::connect(server.port, &test_id("alice")).await;
    probe.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    // The reply, or its first chunk: the join ran.
    next_yjs(&mut probe).await;
    probe.send_yjs(&frame(FrameKind::Close, document, 0, Vec::new())).await;
    probe.send(json!({"t": "ping"})).await;
    while !matches!(probe.next_frame().await, Frame::Json(message) if message == json!({"t": "pong"})) {}
}

/// Puts 20,000 characters into the document of the row `name` as the server: its `state_reply` needs more than one
/// window of chunks of `SMALL_CHUNKS`.
fn big_document(server: &TestServer, name: &str) {
    let batch = AppendBatch {
        document: DocumentId::from(document_of(name)),
        data: item(BIG_ID, 0, &"q".repeat(20_000)),
        source: BatchSource::Server,
        expect_seq: None,
        version: None,
        database_id: None,
    };
    server.database.yjs_append(vec![batch]).unwrap()[0].outcome.as_ref().unwrap();
}

/// A y-protocols awareness update of one entry (client id, clock, state JSON).
fn awareness(id: u64, clock: u64, state: &str) -> Vec<u8> {
    let mut out = Vec::new();
    varuint(1, &mut out);
    varuint(id, &mut out);
    varuint(clock, &mut out);
    varuint(u64::try_from(state.len()).unwrap(), &mut out);
    out.extend_from_slice(state.as_bytes());
    out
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

/// A Yjs v1 update of one string item (ASCII `text`) of `client` at `clock`, at the start of the root `t`.
fn item(client: u64, clock: u64, text: &str) -> Vec<u8> {
    let mut update = Vec::new();
    varuint(1, &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(clock, &mut update);
    update.push(4);
    varuint(1, &mut update);
    varuint(1, &mut update);
    update.push(b't');
    varuint(u64::try_from(text.len()).unwrap(), &mut update);
    update.extend_from_slice(text.as_bytes());
    varuint(0, &mut update);
    update
}

/// A frame of the client.
fn frame(kind: FrameKind, document: &str, seq: u64, payload: Vec<u8>) -> YjsFrame {
    YjsFrame { kind, document: bits(document), seq, payload: Bytes::from(payload) }
}

/// The next binary frame; the `commit` frames of the row writes come between and are skipped.
async fn next_yjs(client: &mut Client) -> YjsFrame {
    loop {
        match client.next_frame().await {
            Frame::Binary(frame) => return frame,
            Frame::Json(message) if message["t"] == "commit" => {}
            Frame::Json(message) => panic!("expected a binary frame, got {message}"),
        }
    }
}

/// The next JSON message other than a `commit`; a binary frame fails the test.
async fn next_json(client: &mut Client) -> Value {
    loop {
        match client.next_frame().await {
            Frame::Json(message) if message["t"] == "commit" => {}
            Frame::Json(message) => return message,
            Frame::Binary(frame) => panic!("expected a JSON message, got {frame:?}"),
        }
    }
}

/// A chunked `state_reply` that a client reads: its transfer, its count and the chunks read so far.
struct Reply {
    transfer: u32,
    count: u32,
    read: u32,
}

/// Reads one chunk of the `state_reply` of `reply`.
async fn chunk(client: &mut Client, reply: &mut Reply) {
    let chunk = next_yjs(client).await;
    assert_eq!(chunk.kind, FrameKind::Chunk, "{chunk:?}");
    let (header, _) = ChunkHeader::read(&chunk.payload).unwrap();
    assert_eq!((header.inner, header.index), (FrameKind::StateReply, reply.read));
    (reply.transfer, reply.count) = (header.transfer, header.count);
    reply.read += 1;
}

/// Sends a `state_request` and reads the first window of its chunked `state_reply` (no `chunk_ack` yet).
async fn first_window(client: &mut Client, document: &str) -> Reply {
    client.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    let mut reply = Reply { transfer: 0, count: u32::MAX, read: 0 };
    while reply.read < 8 && reply.read < reply.count {
        chunk(client, &mut reply).await;
    }
    assert!(reply.count > 8, "the reply needs more than one window: {}", reply.count);
    reply
}

/// The `chunk_ack` of the chunks of `reply` read so far.
fn chunk_ack(document: &str, reply: &Reply) -> YjsFrame {
    frame(FrameKind::ChunkAck, document, 0, chunk_ack_payload(reply.transfer, reply.read - 1).to_vec())
}

/// Acknowledges the chunks of `reply` and reads the rest of them, up to the last `chunk_ack`.
async fn rest_of_reply(client: &mut Client, document: &str, mut reply: Reply) {
    loop {
        client.send_yjs(&chunk_ack(document, &reply)).await;
        if reply.read == reply.count {
            return;
        }
        for _ in 0..8 {
            if reply.read == reply.count {
                break;
            }
            chunk(client, &mut reply).await;
        }
    }
}

/// Opens `document` with the empty state vector and gives the read-only flag of its `state_reply`.
async fn open(client: &mut Client, document: &str) -> bool {
    client.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    let reply = next_yjs(client).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    read_state_reply(&reply.payload).unwrap().read_only
}

/// A client of `user` with the pad open.
async fn client(server: &TestServer, user: &str) -> Client {
    let mut client = Client::connect(server.port, &test_id(user)).await;
    assert!(!open(&mut client, &document_of("pad")).await, "each user edits the pad");
    client
}

/// The pad: server code writes it after a recheck, and each client reads up to its update. A `Pad` of another row is
/// server code that writes that document.
struct Pad {
    target: DocTarget,
    client: u64,
    clock: u64,
}

impl Pad {
    /// The pad of `server`.
    fn of(server: &TestServer) -> Pad {
        Pad::on(server, "pad", PAD_ID)
    }

    /// Server code with the Yjs client id `client` that writes the document of the row `name`.
    fn on(server: &TestServer, name: &str, client: u64) -> Pad {
        Pad { target: server.database.yjs_target(&DocumentId::from(document_of(name))).unwrap(), client, clock: 0 }
    }

    /// Server code writes the pad: each client with the pad open gets one `update` of it, after each frame that a room
    /// sent to it before.
    async fn mark(&mut self, server: &TestServer) {
        let options = AppendOptions { expect_seq: None, version_label: None, check_server_id: true, source: BatchSource::Server };
        server.hub.rooms().server_append(&self.target, item(self.client, self.clock, "p"), options).await.unwrap();
        self.clock += 1;
    }
}

/// The binary frames that came to `client` before the next update of the pad.
async fn before_mark(client: &mut Client) -> Vec<YjsFrame> {
    let pad = bits(&document_of("pad"));
    let mut frames = Vec::new();
    loop {
        let next = next_yjs(client).await;
        if next.kind == FrameKind::Update && next.document == pad {
            return frames;
        }
        frames.push(next);
    }
}

/// The code of a frame with a JSON `{code, message}` payload of `kind` for `document`, with the seq `seq`.
fn code_of(frame: &YjsFrame, kind: FrameKind, document: &str, seq: u64) -> String {
    assert_eq!((frame.kind, frame.document, frame.seq), (kind, bits(document), seq), "{frame:?}");
    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
    body["code"].as_str().unwrap().to_string()
}

/// Asserts that `frames` is one `state_reply` of `document` with the read-only flag `read_only` and an empty diff.
fn assert_role(frames: &[YjsFrame], document: &str, read_only: bool) {
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!((frames[0].kind, frames[0].document), (FrameKind::StateReply, bits(document)), "{frames:?}");
    let reply = read_state_reply(&frames[0].payload).unwrap();
    assert_eq!(reply.read_only, read_only, "{frames:?}");
    assert_eq!(reply.diff, [0, 0], "the diff of a role change is empty");
}

/// A probe of `document`: sends a `chunk_ack` that names no transfer, and gives the binary frames that came before its
/// `error` `transfer_order` (seq 0). The frames of a document wait behind an update of it that runs, so the answer comes
/// after the end of each update of the document sent before it.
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

/// Sends the update `update` with the counter `counter` to `document`, and asserts that the room took it (no frame came
/// before the end of its apply).
async fn send(client: &mut Client, document: &str, counter: u64, update: Vec<u8>) {
    client.send_yjs(&frame(FrameKind::Update, document, counter, update)).await;
    let frames = settle(client, document).await;
    assert!(frames.is_empty(), "a frame came for the update: {frames:?}");
}

/// Sends the update `update` with the counter `counter` to `document`, and gives the code of its `error`.
async fn refused(client: &mut Client, document: &str, counter: u64, update: Vec<u8>) -> String {
    client.send_yjs(&frame(FrameKind::Update, document, counter, update)).await;
    let frames = settle(client, document).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    code_of(&frames[0], FrameKind::Error, document, counter)
}

/// Reads the `ack` of the counter `counter`, and gives its document sequence.
async fn ack(client: &mut Client, counter: u64) -> u64 {
    let ack = next_yjs(client).await;
    assert_eq!((ack.kind, ack.seq), (FrameKind::Ack, counter), "{ack:?}");
    read_ack(&ack.payload).unwrap()
}

/// P1: a connection whose user loses the read right gets `closed` `not_allowed` and leaves the room; a connection whose
/// user keeps it gets nothing and stays (the pass twin).
#[tokio::test]
async fn losing_read_closes_the_room_for_the_connection() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    assert!(!open(&mut alice, &document).await);
    assert!(open(&mut bob, &document).await);
    unlink(&server, "members", "d1", "bob").await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "not_allowed");
    assert!(before_mark(&mut alice).await.is_empty(), "the user who keeps the read right gets nothing");
    let room = server.hub.rooms().room(&DocumentId::from(document.as_str())).unwrap();
    assert_eq!(room.connections(), 1, "only alice is in the room");
}

/// P2: a read-only connection whose user gains the edit right gets a `state_reply` without the flag and with an empty
/// diff; the update that it kept is then accepted.
#[tokio::test]
async fn gaining_edit_sends_a_state_reply_without_the_flag() {
    let (server, clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut bob = client(&server, "bob").await;
    assert!(open(&mut bob, &document).await, "bob reads and does not edit");
    give(&server, "d1", "bob").await;
    pad.mark(&server).await;
    assert_role(&before_mark(&mut bob).await, &document, false);
    send(&mut bob, &document, 1, item(B_ID, 0, "b")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut bob, 1).await, 1);
}

/// P3: a connection whose user loses the edit right gets a `state_reply` with the flag, and its next update is dropped
/// with `read_only`; a connection whose user keeps the edit right gets nothing (the pass twin).
#[tokio::test]
async fn losing_edit_makes_the_connection_read_only() {
    let (server, clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    link(&server, "editors", "d1", "bob").await;
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    assert!(!open(&mut alice, &document).await);
    assert!(!open(&mut bob, &document).await);
    // carol has no connection: only the owner field of the row changes.
    give(&server, "d1", "carol").await;
    pad.mark(&server).await;
    assert_role(&before_mark(&mut alice).await, &document, true);
    assert!(before_mark(&mut bob).await.is_empty(), "an editor keeps the edit right");
    assert_eq!(refused(&mut alice, &document, 1, item(A_ID, 0, "a")).await, "read_only");
    send(&mut bob, &document, 1, item(B_ID, 0, "b")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut bob, 1).await, 1);
}

/// P4: a change of a collection that only the update rule reads (`editors`) makes the room check again: the user who
/// becomes an editor gets a `state_reply` without the flag; the owner, whose role does not change, gets nothing.
#[tokio::test]
async fn a_change_of_a_table_that_the_update_rule_reads_rechecks() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    assert!(!open(&mut alice, &document).await);
    assert!(open(&mut bob, &document).await);
    link(&server, "editors", "d1", "bob").await;
    pad.mark(&server).await;
    assert_role(&before_mark(&mut bob).await, &document, false);
    assert!(before_mark(&mut alice).await.is_empty(), "the owner's role does not change");
}

/// P5: the delete of the row closes the document for each connection with `closed` `unknown_document`, and the room
/// parks; the room of another document stays (the pad's update comes).
#[tokio::test]
async fn a_deleted_row_closes_with_unknown_document() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut bob, &document).await;
    write(&server, json!([{"op": "delete", "collection": "notes/docs", "id": test_id("d1")}])).await;
    pad.mark(&server).await;
    for client in [&mut alice, &mut bob] {
        let frames = before_mark(client).await;
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "unknown_document");
    }
    assert_eq!(server.hub.rooms().state(&DocumentId::from(document.as_str())), None, "the room parked");
}

/// P6: a commit of a collection that no rule of the room reads checks nothing; a commit of the row collection after it
/// checks each connection once (the read rule, then the update rule).
#[tokio::test]
async fn a_commit_of_an_unrelated_collection_rechecks_nothing() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut alice = client(&server, "alice").await;
    open(&mut alice, &document).await;
    let start = rooms.rechecks();
    write(&server, json!([{"op": "insert", "collection": "notes/other", "row": {"id": test_id("o1"), "name": "x"}}])).await;
    assert_eq!(rooms.rechecks(), start, "a commit of `other` checks nothing");
    insert_doc(&server, "d2", "alice", &[]).await;
    assert_eq!(rooms.rechecks() - start, 2, "a commit of `docs` checks the read rule and the update rule of the one connection");
}

/// The setup of the tests of ruling 48: the row `d1` of alice, with bob as a member and an editor; alice and bob have it
/// open and each sent an update in one batch; then bob is no longer an editor, and his connection became read-only.
async fn refused_batch() -> (TestServer, TestClock, Pad, Client, Client) {
    let (server, clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    link(&server, "editors", "d1", "bob").await;
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    assert!(!open(&mut alice, &document).await);
    assert!(!open(&mut bob, &document).await);
    send(&mut alice, &document, 1, item(A_ID, 0, "a")).await;
    send(&mut bob, &document, 1, item(B_ID, 0, "b")).await;
    unlink(&server, "editors", "d1", "bob").await;
    pad.mark(&server).await;
    assert_role(&before_mark(&mut bob).await, &document, true);
    assert!(before_mark(&mut alice).await.is_empty(), "the owner's role does not change");
    (server, clock, pad, alice, bob)
}

/// Ruling 48: the store refuses bob's update with the lasting `not_allowed`, and his connection becomes read-only for
/// the document with `refused_read_only` after the read-only `state_reply`. Alice, the honest user of the same batch,
/// gets `storage`, stays able to edit, and her update sent again commits (the pass twin).
#[tokio::test]
async fn a_refused_update_makes_the_connection_read_only_with_a_code() {
    let (server, clock, mut pad, mut alice, mut bob) = refused_batch().await;
    let document = document_of("d1");
    clock.advance(WINDOW);
    // The pad's batch is written after the refused batch: the writer has the refused batch in hand when alice gets her
    // answer.
    assert_eq!(code_of(&next_yjs(&mut alice).await, FrameKind::Error, &document, 1), "storage", "the honest user");
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Error, &document, 1), "not_allowed");
    assert_role(&frames[1..2], &document, true);
    assert_eq!(code_of(&frames[2], FrameKind::Error, &document, 0), "refused_read_only");
    assert!(before_mark(&mut alice).await.is_empty(), "the honest user stays able to edit");
    send(&mut alice, &document, 2, item(A_ID, 0, "a")).await;
    clock.advance(WINDOW);
    assert_eq!(ack(&mut alice, 2).await, 1);
}

/// Ruling 48: after `refused_read_only`, a recheck that finds the edit right again does not make the connection able to
/// edit; an open of the document again does.
#[tokio::test]
async fn a_refused_connection_stays_read_only_until_it_opens_again() {
    let (server, clock, mut pad, mut alice, mut bob) = refused_batch().await;
    let document = document_of("d1");
    clock.advance(WINDOW);
    assert_eq!(code_of(&next_yjs(&mut alice).await, FrameKind::Error, &document, 1), "storage");
    pad.mark(&server).await;
    assert_eq!(before_mark(&mut bob).await.len(), 3);
    link(&server, "editors", "d1", "bob").await;
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty(), "the connection stays read-only");
    bob.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    assert!(!open(&mut bob, &document).await, "an open again gets the edit right");
}

/// A change of the access during an open, after the open read the rules and before the connection joined the room, is
/// checked again at the join: a lost read right refuses the open with `not_allowed`.
#[tokio::test]
async fn an_access_change_during_an_open_is_checked_at_the_join() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    let gate = rooms.hold_next_join();
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    gate.reached().await;
    unlink(&server, "members", "d1", "bob").await;
    gate.release();
    let answer = next_yjs(&mut bob).await;
    assert_eq!(code_of(&answer, FrameKind::Close, &document, 0), "not_allowed");
}

/// The pass twin of the join check: a gained edit right during an open gives a `state_reply` without the flag.
#[tokio::test]
async fn an_edit_right_gained_during_an_open_is_in_the_state_reply() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    let gate = rooms.hold_next_join();
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    gate.reached().await;
    link(&server, "editors", "d1", "bob").await;
    gate.release();
    let reply = next_yjs(&mut bob).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    assert!(!read_state_reply(&reply.payload).unwrap().read_only, "the join read the rules again");
}

/// M7: a row deleted during an open, after the open read the rules and before the connection joined the room, refuses
/// the open with `unknown_document` at the join.
#[tokio::test]
async fn a_row_deleted_during_an_open_is_unknown_document() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    let gate = rooms.hold_next_join();
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    gate.reached().await;
    write(&server, json!([{"op": "delete", "collection": "notes/docs", "id": test_id("d1")}])).await;
    gate.release();
    let answer = next_yjs(&mut bob).await;
    assert_eq!(code_of(&answer, FrameKind::Close, &document, 0), "unknown_document");
}

/// Ruling 50 (C1): after the commit that removes a read right, the room holds its frames until its recheck ends. The
/// connection that lost the right gets `closed` and no update or awareness of a change after that commit; a connection
/// that keeps the right gets them after the recheck, and the sender its `ack` (the pass twin).
#[tokio::test]
async fn a_lost_read_right_gets_nothing_of_a_later_change() {
    let (server, clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut keeper = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    for client in [&mut alice, &mut keeper, &mut bob] {
        open(client, &document).await;
    }
    let gate = rooms.hold_next_recheck();
    let seq = server.write_full(json!([unlink_op("members", "d1", "bob")])).unwrap();
    gate.reached().await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 1, "{}"))).await;
    send(&mut alice, &document, 1, item(A_ID, 0, "a")).await;
    clock.advance(WINDOW);
    committed(&rooms, "d1").await;
    sent(&server, &document).await;
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty(), "the connection gets nothing of d1 while its recheck waits");
    assert!(before_mark(&mut keeper).await.is_empty(), "the room holds its frames until the recheck ends");
    assert!(before_mark(&mut alice).await.is_empty(), "the ack waits for the recheck too");
    gate.release();
    rooms.until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert_eq!(frames.len(), 1, "only the closed: {frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "not_allowed");
    let frames = before_mark(&mut keeper).await;
    let kinds: Vec<_> = frames.iter().map(|frame| (frame.kind, frame.document)).collect();
    assert_eq!(kinds, [(FrameKind::Awareness, bits(&document)), (FrameKind::Update, bits(&document))], "{frames:?}");
    assert_eq!(ack(&mut alice, 1).await, 1);
    assert!(before_mark(&mut alice).await.is_empty());
}

/// Ruling 50 with ruling 44: the frames that a room holds for a connection count against its queue bound
/// (`commit_buffer`, 3 here). Over it the connection closes with `fell_behind` (1013). The twin: a connection that joined
/// after the second update holds 2, and gets them in order after the recheck.
#[tokio::test]
async fn held_frames_over_the_queue_bound_close_with_fell_behind() {
    let (server, _clock) = server_with(|limits| limits.commit_buffer = 3).await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let (mut pad, mut writer) = (Pad::of(&server), Pad::on(&server, "d1", W_ID));
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut bob, &document).await;
    let gate = rooms.hold_next_recheck();
    let seq = server.write_full(json!([link_op("editors", "d1", "carol")])).unwrap();
    gate.reached().await;
    writer.mark(&server).await;
    writer.mark(&server).await;
    committed(&rooms, "d1").await;
    open(&mut alice, &document).await;
    writer.mark(&server).await;
    writer.mark(&server).await;
    sent(&server, &document).await;
    assert_eq!(bob.close_before_pong().await, Some(1013), "bob holds 4 frames and fell behind");
    gate.release();
    rooms.until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
    pad.mark(&server).await;
    let frames = before_mark(&mut alice).await;
    let seqs: Vec<_> = frames.iter().map(|frame| (frame.kind, frame.seq)).collect();
    assert_eq!(seqs, [(FrameKind::Update, 3), (FrameKind::Update, 4)], "alice holds 2 and gets them: {frames:?}");
}

/// Ruling 83: the frames that a room holds for a connection count against its frame budget (2 x
/// `yjs.maxTransferBytes` and a margin of 1 MiB, a little over 1 MiB here). Over it the connection closes with
/// `fell_behind`. The twin: under the budget it gets all of them after the recheck.
#[tokio::test]
async fn held_frames_over_the_byte_bound_close_with_fell_behind() {
    for (updates, kept) in [(3_u64, true), (5, false)] {
        let (server, _clock) = server_with(|limits| {
            limits.yjs.max_transfer_bytes = 2_000;
            limits.yjs.chunk_bytes = 1_000_000;
        })
        .await;
        insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
        let document = document_of("d1");
        let rooms = server.hub.rooms().clone();
        let mut pad = Pad::of(&server);
        let mut bob = client(&server, "bob").await;
        open(&mut bob, &document).await;
        let gate = rooms.hold_next_recheck();
        let seq = server.write_full(json!([link_op("editors", "d1", "carol")])).unwrap();
        gate.reached().await;
        let target = server.database.yjs_target(&DocumentId::from(document.as_str())).unwrap();
        for index in 0..updates {
            let options = AppendOptions { expect_seq: None, version_label: None, check_server_id: true, source: BatchSource::Server };
            let update = item(W_ID, index * 300_000, &"f".repeat(300_000));
            assert_eq!(rooms.server_append(&target, update, options).await, Ok(index + 1));
        }
        sent(&server, &document).await;
        if kept {
            gate.release();
            rooms.until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
            pad.mark(&server).await;
            let seqs: Vec<_> = before_mark(&mut bob).await.iter().map(|frame| (frame.kind, frame.seq)).collect();
            assert_eq!(seqs, (1..=updates).map(|seq| (FrameKind::Update, seq)).collect::<Vec<_>>());
        } else {
            assert_eq!(bob.close_before_pong().await, Some(1013), "bob holds over the frame budget and fell behind");
            gate.release();
        }
    }
}

/// Ruling 50: the frames that a room holds for a join go only to that join. A connection that opens the document again
/// during the hold gets none of the frames of its old join: its new reply holds their content.
#[tokio::test]
async fn held_frames_of_an_old_join_are_dropped() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let (mut pad, mut writer) = (Pad::of(&server), Pad::on(&server, "d1", W_ID));
    let mut bob = client(&server, "bob").await;
    open(&mut bob, &document).await;
    let gate = rooms.hold_next_recheck();
    let seq = server.write_full(json!([link_op("editors", "d1", "carol")])).unwrap();
    gate.reached().await;
    writer.mark(&server).await;
    committed(&rooms, "d1").await;
    bob.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    assert!(open(&mut bob, &document).await, "bob opens the document again during the hold");
    gate.release();
    rooms.until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty(), "the update held for the old join is not sent");
}

/// I1: a recheck that fails closes each connection of the room with `closed` `storage` (fail closed). The pass twin: the
/// same commit with no failure sends nothing. The commits link a user with no connection as an editor: no role changes.
async fn a_failed_recheck_closes_each_connection(fault: RecheckFault) {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut bob, &document).await;
    link(&server, "editors", "d1", "carol").await;
    pad.mark(&server).await;
    for client in [&mut alice, &mut bob] {
        assert!(before_mark(client).await.is_empty(), "a recheck that does not fail and finds the same rights sends nothing");
    }
    server.hub.rooms().fail_next_recheck(fault);
    link(&server, "editors", "d1", "dave").await;
    pad.mark(&server).await;
    for client in [&mut alice, &mut bob] {
        let frames = before_mark(client).await;
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "storage");
    }
    assert_eq!(room(&server, "d1").connections(), 0, "each connection left the room");
}

/// I1: the read of the row fails.
#[tokio::test]
async fn a_recheck_whose_row_read_fails_closes_each_connection() {
    a_failed_recheck_closes_each_connection(RecheckFault::Target).await;
}

/// I1: the rule check fails.
#[tokio::test]
async fn a_recheck_whose_rule_check_fails_closes_each_connection() {
    a_failed_recheck_closes_each_connection(RecheckFault::Rights).await;
}

/// I1: the recheck panics.
#[tokio::test]
async fn a_recheck_that_panics_closes_each_connection() {
    a_failed_recheck_closes_each_connection(RecheckFault::Panic).await;
}

/// I2: a `closed` of a recheck that comes while the `state_reply` goes as chunks ends the transfer: the client gets the
/// `closed`, no more chunks after its `chunk_ack`, and not the update that the room sent during the reply.
#[tokio::test]
async fn a_closed_during_a_chunked_reply_ends_the_transfer() {
    let (server, _clock) = server_with(|limits| limits.yjs.chunk_bytes = SMALL_CHUNKS).await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    big_document(&server, "d1");
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let (mut pad, mut writer) = (Pad::of(&server), Pad::on(&server, "d1", W_ID));
    let mut bob = client(&server, "bob").await;
    let reply = first_window(&mut bob, &document).await;
    let held = rooms.held_frames();
    writer.mark(&server).await;
    rooms.until("bob holds the update", |rooms| rooms.held_frames() > held).await;
    unlink(&server, "members", "d1", "bob").await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "not_allowed");
    bob.send_yjs(&chunk_ack(&document, &reply)).await;
    assert_eq!(next_json(&mut bob).await["code"], "invalid_message", "the document is not open: no more chunks");
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty(), "no chunk and no update after the closed");
}

/// I2: a role change that comes while the `state_reply` goes as chunks comes after the last chunk.
#[tokio::test]
async fn a_role_change_during_a_chunked_reply_comes_after_the_last_chunk() {
    let (server, _clock) = server_with(|limits| limits.yjs.chunk_bytes = SMALL_CHUNKS).await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    big_document(&server, "d1");
    let document = document_of("d1");
    let mut pad = Pad::of(&server);
    let mut bob = client(&server, "bob").await;
    let reply = first_window(&mut bob, &document).await;
    give(&server, "d1", "bob").await;
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty(), "the role waits for the end of the reply");
    rest_of_reply(&mut bob, &document, reply).await;
    // The pad's update can pass the last `chunk_ack` on its way: the probe proves that the server has handled it.
    let mut frames = settle(&mut bob, &document).await;
    pad.mark(&server).await;
    frames.extend(before_mark(&mut bob).await);
    assert_role(&frames, &document, false);
}

/// I2: an update that the room sent before a `close` of the client, and that the connection reads after it, is dropped.
#[tokio::test]
async fn an_update_in_flight_at_a_close_is_dropped() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let (mut pad, mut writer) = (Pad::of(&server), Pad::on(&server, "d1", W_ID));
    let mut bob = client(&server, "bob").await;
    open(&mut bob, &document).await;
    let held = server.hub.hold_frame_handles().await;
    bob.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    server.hub.until("the close waits", |hub| hub.frames_at_handle() == 1).await;
    // The second write applies under the work lock after the first commit's broadcast: the first update is in bob's
    // queue before the close is handled.
    writer.mark(&server).await;
    writer.mark(&server).await;
    drop(held);
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty(), "the updates that came after the close are dropped");
}

/// I3: a `closed` of the old entry that the connection reads while it opens the document again is stale: the room has
/// the connection, so the reply goes out and the `closed` is dropped.
#[tokio::test]
async fn a_stale_closed_does_not_replace_the_reply_of_an_open_again() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut bob = client(&server, "bob").await;
    open(&mut bob, &document).await;
    let held = server.hub.hold_frame_handles().await;
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    server.hub.until("the open again waits", |hub| hub.frames_at_handle() == 1).await;
    // The recheck fails: its `closed` `storage` of the old entry waits in bob's queue.
    rooms.fail_next_recheck(RecheckFault::Target);
    link(&server, "editors", "d1", "carol").await;
    drop(held);
    let reply = next_yjs(&mut bob).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "the closed of the old entry is stale: {reply:?}");
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert!(frames.is_empty(), "the stale closed is dropped: {frames:?}");
    assert_eq!(room(&server, "d1").connections(), 1, "bob is in the room");
}

/// I3, the stale `closed` read after the answer: the connection reads the `closed` of its old entry only after the
/// answer of its open again (the order of the arms of its select is not a guarantee). The room has it, so the `closed`
/// is stale and is dropped, and the document stays open: a later update of the room comes to it.
#[tokio::test]
async fn a_stale_closed_read_after_the_reply_of_an_open_again_is_dropped() {
    let (server, clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    // Before the first connection, as a connection task that waits for a room frame holds a read guard of the gate. The
    // opens below send no room frame: their answers go out from the connection.
    let room_frames = server.hub.hold_room_frames().await;
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut bob, &document).await;
    // The recheck fails: bob leaves the room, and its `closed` waits in the queue of bob.
    rooms.fail_next_recheck(RecheckFault::Target);
    link(&server, "editors", "d1", "carol").await;
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    let reply = next_yjs(&mut bob).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "the closed waits in the queue of bob: {reply:?}");
    drop(room_frames);
    // alice opens again too, as the failed recheck closed her: her update then reaches bob.
    assert_eq!(code_of(&next_yjs(&mut alice).await, FrameKind::Close, &document, 0), "storage");
    open(&mut alice, &document).await;
    send(&mut alice, &document, 1, item(A_ID, 0, "a")).await;
    clock.advance(WINDOW);
    committed(&rooms, "d1").await;
    sent(&server, &document).await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    let kinds: Vec<FrameKind> = frames.iter().map(|frame| frame.kind).collect();
    assert_eq!(kinds, [FrameKind::Update], "the stale closed is dropped and the document stays open: {frames:?}");
    assert_eq!(room(&server, "d1").connections(), 2, "bob is in the room");
}

/// I3: a `closed` of a recheck that comes after the join and before the answer of the open replaces the reply, and the
/// connection is not in the room.
#[tokio::test]
async fn a_closed_during_an_open_ends_the_open() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    let gate = rooms.hold_next_open_answer();
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    gate.reached().await;
    let held = rooms.held_frames();
    unlink(&server, "members", "d1", "bob").await;
    rooms.until("bob holds the closed", |rooms| rooms.held_frames() > held).await;
    gate.release();
    let answer = next_yjs(&mut bob).await;
    assert_eq!(code_of(&answer, FrameKind::Close, &document, 0), "not_allowed");
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty());
    assert_eq!(room(&server, "d1").connections(), 1, "only alice is in the room");
}

/// I4, the twin of W-noloop (ruling 37) with the recheck held: alice got `storage` for her update in a refused batch and
/// sends it again; her edit right goes before the recheck of that commit runs, so the room takes the update and the
/// store refuses it with the lasting `not_allowed`. She gets the read-only `state_reply` and `refused_read_only` after
/// it (ruling 48), and no batch is left.
#[tokio::test]
async fn a_resent_update_that_the_store_refuses_before_the_recheck_is_not_allowed() {
    let (server, clock, mut pad, mut alice, mut bob) = refused_batch().await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    clock.advance(WINDOW);
    assert_eq!(code_of(&next_yjs(&mut alice).await, FrameKind::Error, &document, 1), "storage");
    pad.mark(&server).await;
    assert_eq!(before_mark(&mut bob).await.len(), 3);
    assert!(before_mark(&mut alice).await.is_empty());
    let gate = rooms.hold_next_recheck();
    let seq = server.write_full(json!([give_op("d1", "bob")])).unwrap();
    gate.reached().await;
    send(&mut alice, &document, 2, item(A_ID, 0, "a")).await;
    clock.advance(WINDOW);
    committed(&rooms, "d1").await;
    sent(&server, &document).await;
    pad.mark(&server).await;
    assert!(before_mark(&mut alice).await.is_empty(), "the frames of the room wait for the recheck");
    gate.release();
    rooms.until("the recheck of the commit", |rooms| rooms.rechecked_through() >= seq).await;
    pad.mark(&server).await;
    let frames = before_mark(&mut alice).await;
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Error, &document, 2), "not_allowed");
    assert_role(&frames[1..2], &document, true);
    assert_eq!(code_of(&frames[2], FrameKind::Error, &document, 0), "refused_read_only");
    assert!(before_mark(&mut bob).await.is_empty(), "bob stays read-only until he opens the document again");
    assert_eq!(room(&server, "d1").uncommitted(), 0);
}

/// Ruling 50 on the join path (re-review N1): a joiner whose rights were read before the commit that removed its read
/// right enters the room after the recheck of that commit ended. The recheck of its join holds the frames of the room:
/// it gets no awareness and no update of a later change, then `closed` `not_allowed`. The pass twin: a connection that
/// keeps the right gets them after that recheck.
#[tokio::test]
async fn a_joiner_that_lost_the_read_right_gets_nothing_before_its_recheck() {
    let (server, clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut keeper = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut keeper, &document).await;
    let insert = rooms.hold_next_join_insert();
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    insert.reached().await;
    // The recheck of this commit ends before bob is in the room.
    unlink(&server, "members", "d1", "bob").await;
    let gate = rooms.hold_next_recheck();
    insert.release();
    let reply = next_yjs(&mut bob).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    gate.reached().await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 1, "{}"))).await;
    send(&mut alice, &document, 1, item(A_ID, 0, "a")).await;
    clock.advance(WINDOW);
    committed(&rooms, "d1").await;
    sent(&server, &document).await;
    pad.mark(&server).await;
    assert!(before_mark(&mut bob).await.is_empty(), "the joiner gets nothing of d1 while the recheck of its join waits");
    assert!(before_mark(&mut keeper).await.is_empty(), "the room holds its frames until that recheck ends");
    gate.release();
    // The recheck task takes its entries in order: once a later commit is checked, the recheck of the join has ended.
    // The commit links a user with no connection as an editor: no role changes.
    link(&server, "editors", "d1", "carol").await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert_eq!(frames.len(), 1, "only the closed: {frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "not_allowed");
    let frames = before_mark(&mut keeper).await;
    let kinds: Vec<_> = frames.iter().map(|frame| (frame.kind, frame.document)).collect();
    assert_eq!(kinds, [(FrameKind::Awareness, bits(&document)), (FrameKind::Update, bits(&document))], "{frames:?}");
}

/// Ruling 50 on the join path (re-review M-B): the room is marked for the recheck of a join before the awareness lock
/// of the join goes. An awareness relay just after the member entered the room does not reach a joiner that lost the
/// read right: it gets only `closed` `not_allowed`. The pass twin: a connection that keeps the right gets the relay.
#[tokio::test]
async fn a_relay_just_after_a_join_waits_for_the_recheck_of_the_join() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut keeper = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut keeper, &document).await;
    let insert = rooms.hold_next_join_insert();
    let end = rooms.hold_next_join_end();
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    insert.reached().await;
    // The recheck of this commit ends before bob is in the room.
    unlink(&server, "members", "d1", "bob").await;
    // The recheck of the join waits, so that its `closed` comes after the reply (else it would replace the reply).
    let gate = rooms.hold_next_recheck();
    insert.release();
    end.reached().await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 1, "{}"))).await;
    // alice's task handles her frames in order: the answer of this frame comes after the relay of the awareness.
    alice.send_yjs(&frame(FrameKind::Update, &document_of("none"), 1, vec![0])).await;
    assert_eq!(next_json(&mut alice).await["code"], "invalid_message", "the relay ran");
    end.release();
    let reply = next_yjs(&mut bob).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    gate.reached().await;
    gate.release();
    // The recheck task takes its entries in order: once a later commit is checked, the recheck of the join has ended.
    link(&server, "editors", "d1", "carol").await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert_eq!(frames.len(), 1, "only the closed: {frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "not_allowed");
    let frames = before_mark(&mut keeper).await;
    let kinds: Vec<_> = frames.iter().map(|frame| (frame.kind, frame.document)).collect();
    assert_eq!(kinds, [(FrameKind::Awareness, bits(&document))], "{frames:?}");
}

/// Re-review M-A: the recheck of a join holds only its own room. A join in room A whose rules a commit changed does not
/// make a join in room B, which read the rules after that commit, queue a recheck of room B.
#[tokio::test]
async fn a_join_recheck_in_one_room_does_not_recheck_another_room() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    insert_doc(&server, "d2", "alice", &["alice"]).await;
    let (first, second) = (document_of("d1"), document_of("d2"));
    let rooms = server.hub.rooms().clone();
    let mut alice = client(&server, "alice").await;
    let mut keeper = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &second).await;
    let in_first = rooms.hold_next_join_insert();
    bob.send_yjs(&frame(FrameKind::StateRequest, &first, 0, vec![0])).await;
    in_first.reached().await;
    // A commit that no rule of a document reads: the join in room A reads the rules again, and queues a recheck of A.
    other(&server, "o1").await;
    let in_second = rooms.hold_next_join_insert();
    keeper.send_yjs(&frame(FrameKind::StateRequest, &second, 0, vec![0])).await;
    in_second.reached().await;
    let before = rooms.rechecks();
    in_first.release();
    assert_eq!(next_yjs(&mut bob).await.kind, FrameKind::StateReply);
    // No commit here: it would move the epoch that the join in room B read. The recheck of A checks bob's two rules.
    rooms.until("the recheck of room A", |rooms| rooms.rechecks() >= before + 2).await;
    let checks = rooms.rechecks();
    assert_eq!(checks, before + 2, "the recheck of A");
    in_second.release();
    assert_eq!(next_yjs(&mut keeper).await.kind, FrameKind::StateReply);
    // A commit that the room of the pad checks: its entry comes after a recheck of B that the join may have queued, so
    // once it is checked, that recheck has ended. The pad has three connections with two rules each.
    pad_row(&server, "pad2").await;
    assert_eq!(rooms.rechecks(), checks + 6, "the join in room B queued no recheck of room B");
}

/// Inserts the row `name` of `pads`, and waits for its recheck: the room of the pad is checked.
async fn pad_row(server: &TestServer, name: &str) -> u64 {
    write(server, json!([{"op": "insert", "collection": "notes/pads", "row": {"id": test_id(name), "body": document_of(name)}}])).await
}

/// Ruling 50 on the join path (coordinator ruling, round 4): the awareness snapshot of a join whose recheck is due
/// waits for that recheck. A joiner whose read right went before the recheck gets `closed` `not_allowed` and no
/// snapshot.
#[tokio::test]
async fn a_joiner_that_lost_the_read_right_gets_no_awareness_snapshot() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut keeper = client(&server, "alice").await;
    let mut bob = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut keeper, &document).await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 1, "{}"))).await;
    assert_eq!(next_yjs(&mut keeper).await.kind, FrameKind::Awareness, "the room has an awareness state");
    let insert = rooms.hold_next_join_insert();
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    insert.reached().await;
    unlink(&server, "members", "d1", "bob").await;
    let gate = rooms.hold_next_recheck();
    insert.release();
    let reply = next_yjs(&mut bob).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    gate.reached().await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert!(frames.is_empty(), "the snapshot waits for the recheck of the join: {frames:?}");
    gate.release();
    // The recheck task takes its entries in order: once a later commit is checked, the recheck of the join has ended.
    link(&server, "editors", "d1", "carol").await;
    pad.mark(&server).await;
    let frames = before_mark(&mut bob).await;
    assert_eq!(frames.len(), 1, "only the closed: {frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Close, &document, 0), "not_allowed");
}

/// The pass twin of the test above: a joiner that keeps the read right gets the awareness snapshot after the recheck
/// of its join.
#[tokio::test]
async fn a_joiner_that_keeps_the_read_right_gets_the_snapshot_after_its_recheck() {
    let (server, _clock) = server().await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut keeper = client(&server, "alice").await;
    let mut joiner = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut keeper, &document).await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 1, "{}"))).await;
    assert_eq!(next_yjs(&mut keeper).await.kind, FrameKind::Awareness, "the room has an awareness state");
    let insert = rooms.hold_next_join_insert();
    joiner.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    insert.reached().await;
    other(&server, "o1").await;
    let gate = rooms.hold_next_recheck();
    insert.release();
    let reply = next_yjs(&mut joiner).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    gate.reached().await;
    pad.mark(&server).await;
    let frames = before_mark(&mut joiner).await;
    assert!(frames.is_empty(), "the snapshot waits for the recheck of the join: {frames:?}");
    gate.release();
    // A commit that affects no room is not queued behind the recheck that runs; this one affects d1, so once it is
    // checked, the recheck of the join has ended. It links a user with no connection: no role changes.
    link(&server, "editors", "d1", "carol").await;
    pad.mark(&server).await;
    let frames = before_mark(&mut joiner).await;
    let kinds: Vec<_> = frames.iter().map(|frame| (frame.kind, frame.document)).collect();
    assert_eq!(kinds, [(FrameKind::Awareness, bits(&document))], "{frames:?}");
}

/// Round 5: the room holds only a mark for the snapshot of a join whose recheck is due, not its frames. The snapshot
/// is built when the recheck ends, so it is current and does not count against the queue bound (`commit_buffer`, 1
/// here): a joiner that keeps the read right is not closed with `fell_behind` by its snapshot and a relay during the
/// hold, and gets one snapshot with the newest state (the held relay is in it).
#[tokio::test]
async fn the_snapshot_of_a_join_is_built_after_its_recheck() {
    let (server, clock) = server_with(|limits| limits.commit_buffer = 1).await;
    insert_doc(&server, "d1", "alice", &["alice", "bob"]).await;
    let document = document_of("d1");
    let rooms = server.hub.rooms().clone();
    let mut pad = Pad::of(&server);
    let mut alice = client(&server, "alice").await;
    let mut keeper = client(&server, "alice").await;
    let mut joiner = client(&server, "bob").await;
    open(&mut alice, &document).await;
    open(&mut keeper, &document).await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 1, "{}"))).await;
    assert_eq!(next_yjs(&mut keeper).await.kind, FrameKind::Awareness, "the room has an awareness state");
    let insert = rooms.hold_next_join_insert();
    joiner.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    insert.reached().await;
    other(&server, "o1").await;
    let gate = rooms.hold_next_recheck();
    insert.release();
    let reply = next_yjs(&mut joiner).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    gate.reached().await;
    // A new second of alice's awareness, so that the room relays her next frame at once.
    clock.advance(Duration::from_secs(1));
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 2, r#"{"a":1}"#))).await;
    // alice's task handles her frames in order: the answer of this frame comes after the relay of the awareness.
    alice.send_yjs(&frame(FrameKind::Update, &document_of("none"), 1, vec![0])).await;
    assert_eq!(next_json(&mut alice).await["code"], "invalid_message", "the relay ran");
    gate.release();
    // This commit affects d1, so once it is checked, the recheck of the join has ended. No role changes.
    link(&server, "editors", "d1", "carol").await;
    pad.mark(&server).await;
    let frames = before_mark(&mut joiner).await;
    let kinds: Vec<_> = frames.iter().map(|frame| frame.kind).collect();
    assert_eq!(kinds, [FrameKind::Awareness], "one snapshot and no fell_behind: {frames:?}");
    assert_eq!(frames[0].payload.to_vec(), awareness(11, 2, r#"{"a":1}"#), "the snapshot is current");
}

/// Inserts the row `name` of `other`, which no rule of a document reads, and waits for its recheck.
async fn other(server: &TestServer, name: &str) -> u64 {
    write(server, json!([{"op": "insert", "collection": "notes/other", "row": {"id": test_id(name), "name": name}}])).await
}
