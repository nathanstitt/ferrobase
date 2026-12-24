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
use ferrobase_data::yjs::{BatchSource, DocTarget, DocumentId};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    rooms::AppendOptions,
    test_support::{Client, Frame, TestClock, TestServer, start_with_config_and_clock, test_id},
    yjs_wire::{FrameKind, YjsFrame, chunk_ack_payload, read_ack, read_state_reply, ulid_bytes},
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

/// A server with the default Yjs limits and the window `WINDOW`, on a test clock, with the pad row.
async fn server() -> (TestServer, TestClock) {
    let clock = TestClock::at(1_800_000_000_000);
    let limits = Limits { yjs: YjsLimits { batch_window: WINDOW, ..YjsLimits::default() }, ..Limits::default() };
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
    let op = json!({"op": "delete", "collection": format!("notes/{collection}"), "id": link_id(collection, name, user)});
    write(server, json!([op])).await
}

/// Gives the row `name` of `docs` to `owner`: the update rule of the row changes.
async fn give(server: &TestServer, name: &str, owner: &str) -> u64 {
    let op = json!({"op": "update", "collection": "notes/docs", "id": test_id(name), "set": {"owner": test_id(owner)}});
    write(server, json!([op])).await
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

/// The pad: server code writes it after a recheck, and each client reads up to its update.
struct Pad {
    target: DocTarget,
    clock: u64,
}

impl Pad {
    /// The pad of `server`.
    fn of(server: &TestServer) -> Pad {
        Pad { target: server.database.yjs_target(&DocumentId::from(document_of("pad"))).unwrap(), clock: 0 }
    }

    /// Server code writes the pad: each client with the pad open gets one `update` of it, after each frame that a room
    /// sent to it before.
    async fn mark(&mut self, server: &TestServer) {
        let options = AppendOptions {
            expect_seq: None,
            version_label: None,
            notify_from: None,
            check_server_id: true,
            source: BatchSource::Server { notify_from: None },
        };
        server.hub.rooms().server_append(&self.target, item(PAD_ID, self.clock, "p"), options).await.unwrap();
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
