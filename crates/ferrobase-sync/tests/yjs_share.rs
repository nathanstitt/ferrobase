//! Share connections (plan 2d-3 Task 13; spec 2d section 14.5; rulings 16, 17 and 52): a `hello` with `share` makes a
//! connection with no user. It opens only the document of its credential, with the role of its credential, and no JSON
//! frame other than `ping` and `token` does anything. The credential holds while its share row exists and until its
//! expiry; share connections count against the connection limit under `share:<share row id>`.
//!
//! The tokens are fixed texts of a test verifier. The batch window and the expiry run on a `TestClock`; the Yjs client
//! ids are fixed. A test that proves that a frame did not come reads a later frame that must come first.
use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use ferrobase_data::{
    CollectionName, RowId,
    yjs::{DocTarget, DocumentId},
};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    rooms::{AppendOptions, share::ShareClaims},
    test_support::{Client, Frame, TestClock, TestServer, TestShareVerifier, start_with_config_and_clock, test_id},
    yjs_wire::{FrameKind, YjsFrame, chunk_ack_payload, read_ack, read_state_reply, ulid_bytes},
};
use serde_json::{Value, json};

/// `docs`: each user reads and edits each row; the root `meta` is protected. `shares`: the share rows.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "shares": {
            "fields": { "doc": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "links": {
            "fields": { "doc": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "docs": {
            "fields": { "body": { "type": "yjs", "required": true, "protectedKeys": ["meta"] } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The batch window of the tests.
const WINDOW: Duration = Duration::from_millis(20);

/// The time of the test clock at the start.
const START: i64 = 1_800_000_000_000;

/// The fixed Yjs client ids of the tests.
const S_ID: u64 = 7;
const W_ID: u64 = 98;

/// A server on a test clock with the rows `d1` and `d2` of `docs`, the share rows `s1` and `s2` of `shares` and the share
/// row `s1` of `links` (the same id in another share collection), and its share verifier.
async fn server_with(tune: impl FnOnce(&mut Limits)) -> (TestServer, TestClock, Arc<TestShareVerifier>) {
    let clock = TestClock::at(START);
    let verifier = TestShareVerifier::new(Arc::new(clock.clone()));
    let server = server_of(tune, clock.clone(), verifier.clone()).await;
    (server, clock, verifier)
}

/// The server of `server_with` with the share verifier `verifier`.
async fn server_of(tune: impl FnOnce(&mut Limits), clock: TestClock, verifier: Arc<TestShareVerifier>) -> TestServer {
    let mut limits = Limits { yjs: YjsLimits { batch_window: WINDOW, ..YjsLimits::default() }, ..Limits::default() };
    tune(&mut limits);
    let config = HubConfig { limits, ..HubConfig::default() };
    let server = start_with_config_and_clock(SCHEMA, config, clock).await;
    server.hub.attach_share_verifier(verifier);
    let mut ops = Vec::new();
    for name in ["d1", "d2"] {
        ops.push(json!({"op": "insert", "collection": "notes/docs", "row": {"id": test_id(name), "body": document_of(name)}}));
    }
    for (share, doc) in [("s1", "d1"), ("s2", "d1")] {
        ops.push(json!({"op": "insert", "collection": "notes/shares", "row": {"id": test_id(share), "doc": test_id(doc)}}));
    }
    ops.push(json!({"op": "insert", "collection": "notes/links", "row": {"id": test_id("s1"), "doc": test_id("d1")}}));
    write(&server, Value::Array(ops)).await;
    server
}

/// `server_with` the default limits.
async fn server() -> (TestServer, TestClock, Arc<TestShareVerifier>) {
    server_with(|_| {}).await
}

/// Writes `ops` with full authority and waits until the rooms have checked the access of their connections after it.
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

/// The target of the document of the row `name`.
fn target(name: &str) -> DocTarget {
    DocTarget { collection: CollectionName::parse("notes/docs").unwrap(), record: RowId::from(test_id(name)), field: "body".into() }
}

/// The claims of a credential for the document of the row `doc`, with the share row `share`, that ends at `expires_at`.
fn claims(doc: &str, edit: bool, share: &str, expires_at: i64) -> ShareClaims {
    ShareClaims {
        document: target(doc),
        edit,
        share: (CollectionName::parse("notes/shares").unwrap(), RowId::from(test_id(share))),
        package: "notes".into(),
        expires_at,
    }
}

/// A token of `verifier` for the document `d1` and the share row `s1`, of the edit role when `edit`, valid for an hour.
fn token(verifier: &TestShareVerifier, edit: bool) -> String {
    let token = if edit { "share-edit" } else { "share-read" };
    verifier.issue(token, claims("d1", edit, "s1", START + 3_600_000));
    token.to_string()
}

/// A share client with the token `token`, after its `ready`.
async fn share_client(server: &TestServer, token: &str) -> Client {
    let (client, ready) = Client::hello_with_share(server.port, token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client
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

/// A Yjs v1 update of one string item (ASCII `text`) of `client` at `clock`, at the start of the root `root` (one ASCII
/// letter).
fn item_in(root: u8, client: u64, clock: u64, text: &str) -> Vec<u8> {
    let mut update = Vec::new();
    varuint(1, &mut update);
    varuint(1, &mut update);
    varuint(client, &mut update);
    varuint(clock, &mut update);
    update.push(4);
    varuint(1, &mut update);
    varuint(1, &mut update);
    update.push(root);
    varuint(u64::try_from(text.len()).unwrap(), &mut update);
    update.extend_from_slice(text.as_bytes());
    varuint(0, &mut update);
    update
}

/// `item_in` the root `t`.
fn item(client: u64, clock: u64, text: &str) -> Vec<u8> {
    item_in(b't', client, clock, text)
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

/// The client ids of the entries of an awareness update.
fn awareness_ids(update: &[u8]) -> Vec<u64> {
    fn read(bytes: &[u8], at: &mut usize) -> u64 {
        let (mut value, mut shift) = (0u64, 0);
        loop {
            let byte = bytes[*at];
            *at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }
    let mut at = 0;
    let count = read(update, &mut at);
    let mut ids = Vec::new();
    for _ in 0..count {
        ids.push(read(update, &mut at));
        let _clock = read(update, &mut at);
        let length = usize::try_from(read(update, &mut at)).unwrap();
        at += length;
    }
    ids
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

/// Sends a `state_request` of `document` with the empty state vector, and gives the next binary frame.
async fn request(client: &mut Client, document: &str) -> YjsFrame {
    client.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    next_yjs(client).await
}

/// Opens `document` and gives the read-only flag of its `state_reply`.
async fn open(client: &mut Client, document: &str) -> bool {
    let reply = request(client, document).await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    read_state_reply(&reply.payload).unwrap().read_only
}

/// The code of a frame with a JSON `{code, message}` payload of `kind` for `document`, with the seq `seq`.
fn code_of(frame: &YjsFrame, kind: FrameKind, document: &str, seq: u64) -> String {
    assert_eq!((frame.kind, frame.document, frame.seq), (kind, bits(document), seq), "{frame:?}");
    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
    body["code"].as_str().unwrap().to_string()
}

/// A probe of `document`: a `chunk_ack` that names no transfer. Gives the binary frames that came before its `error`
/// `transfer_order`. The frames of a document wait behind an update of it that runs.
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

/// Sends `update` with the counter `counter` to `document`, and gives the frames that came for it before the probe.
async fn send(client: &mut Client, document: &str, counter: u64, update: Vec<u8>) -> Vec<YjsFrame> {
    client.send_yjs(&frame(FrameKind::Update, document, counter, update)).await;
    settle(client, document).await
}

/// Reads the `ack` of the counter `counter`, and gives its document sequence.
async fn ack(client: &mut Client, counter: u64) -> u64 {
    let ack = next_yjs(client).await;
    assert_eq!((ack.kind, ack.seq), (FrameKind::Ack, counter), "{ack:?}");
    read_ack(&ack.payload).unwrap()
}

/// Server code with the Yjs client id `W_ID` writes the document of `d1`: each connection with it open gets one
/// `update`, after each frame that the room sent to it before.
async fn mark(server: &TestServer, clock: u64) {
    let options = AppendOptions {
        expect_seq: None,
        version_label: None,
        notify_from: None,
        check_server_id: true,
        source: ferrobase_data::yjs::BatchSource::Server { notify_from: None },
    };
    server.hub.rooms().server_append(&target("d1"), item(W_ID, clock, "w"), options).await.unwrap();
}

/// The binary frames that came to `client` before the next update of `d1` from server code.
async fn before_mark(client: &mut Client) -> Vec<YjsFrame> {
    let mut frames = Vec::new();
    loop {
        let next = next_yjs(client).await;
        let from_mark = ferrobase_yjs::scan_update(&next.payload, &ferrobase_yjs::PRODUCTION_READ_LIMITS)
            .is_ok_and(|scan| scan.groups.iter().any(|(client, _, _)| *client == W_ID));
        if next.kind == FrameKind::Update && from_mark {
            return frames;
        }
        frames.push(next);
    }
}

/// H1: a `share` hello gets `ready` with `user` null and `auth.kind` `share`. The twin: a user's `ready` names its user.
#[tokio::test]
async fn a_share_hello_gets_ready_with_no_user() {
    let (server, _clock, verifier) = server().await;
    let token = token(&verifier, false);
    let (_share, ready) = Client::hello_with_share(server.port, &token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(ready["user"], Value::Null, "{ready}");
    assert_eq!(ready["auth"], json!({"kind": "share", "mfa": false, "scopes": null}), "{ready}");
    assert_eq!(ready["resumed"], false, "{ready}");
    assert!(ready["limits"]["maxDocuments"].is_u64(), "{ready}");
    let (_alice, ready) = Client::connect_with_token(server.port, &format!("test:{}", test_id("alice"))).await;
    assert_eq!(ready["user"]["id"], test_id("alice").as_str(), "{ready}");
    assert_eq!(ready["auth"]["kind"], "user", "{ready}");
}

/// A share token that does not verify is `invalid_token`, and one past its end `token_expired`; each closes with 4002.
/// The twin is H1.
#[tokio::test]
async fn a_refused_share_token_closes_4002() {
    let (server, _clock, verifier) = server().await;
    verifier.issue("old", claims("d1", true, "s1", START));
    for (token, code) in [("nothing", "invalid_token"), ("old", "token_expired")] {
        let (mut client, answer) = Client::hello_with_share(server.port, token).await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some(code)), "{token}: {answer}");
        assert_eq!(client.read_close().await.map(|(code, _)| code), Some(4002), "{token}");
    }
}

/// H2 (ruling 16; Review Focus 5): each JSON frame of a share connection other than `ping` and `token` is refused with
/// `not_allowed` before its own handling, with its id (a `write` gets a `writeResult`, a `call` a `callResult`). `ping`
/// gets `pong`; `token` is refused by its own handling, which only a signed-in session passes. The socket stays open.
#[tokio::test]
async fn each_json_frame_of_a_share_connection_is_not_allowed() {
    let (server, _clock, verifier) = server().await;
    let mut share = share_client(&server, &token(&verifier, true)).await;
    let frames = [
        ("sub", json!({"t": "sub", "id": "q1", "collection": "notes/docs", "where": null})),
        ("agg", json!({"t": "agg", "id": "q2", "collection": "notes/docs", "where": null, "measures": [{"fn": "count", "as": "n"}]})),
        ("keys", json!({"t": "keys", "sub": "q1", "n": 1, "add": [test_id("d1")]})),
        ("unsub", json!({"t": "unsub", "id": "q1"})),
        ("write", json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": []})),
        ("call", json!({"t": "call", "id": "c1", "name": "notes.f", "args": {}})),
        ("chsub", json!({"t": "chsub", "id": "h1", "channel": "notes.room"})),
        ("chunsub", json!({"t": "chunsub", "id": "h1"})),
        ("chpub", json!({"t": "chpub", "id": "h1", "data": 1})),
        ("hello", json!({"t": "hello", "protocol": 8, "token": "test:x"})),
    ];
    for (kind, message) in frames {
        share.send(message.clone()).await;
        let answer = share.next().await;
        let code = match answer["t"].as_str() {
            Some("writeResult" | "callResult") => answer["error"]["code"].as_str(),
            _ => answer["code"].as_str(),
        };
        assert_eq!(code, Some("not_allowed"), "{kind}: {answer}");
        let id = message.get("id").or_else(|| message.get("sub"));
        assert_eq!(answer.get("id"), id, "{kind}: the answer carries the id: {answer}");
    }
    share.send(json!({"t": "token", "id": "t1"})).await;
    let answer = share.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("not_allowed"), Some("t1")), "{answer}");
    share.send(json!({"t": "ping"})).await;
    assert_eq!(share.next().await["t"], "pong", "ping passes, and the socket stays open");
}

/// H3 (Review Focus 5): a share connection opens only the document of its credential. A `state_request` of another
/// document, or of an id that no document has, is `closed` `not_allowed`; the twin: its own document opens.
#[tokio::test]
async fn a_share_opens_only_its_document() {
    let (server, _clock, verifier) = server().await;
    let mut share = share_client(&server, &token(&verifier, true)).await;
    let other = request(&mut share, &document_of("d2")).await;
    assert_eq!(code_of(&other, FrameKind::Close, &document_of("d2"), 0), "not_allowed");
    let none = request(&mut share, &document_of("d9")).await;
    assert_eq!(code_of(&none, FrameKind::Close, &document_of("d9"), 0), "not_allowed", "no hint that the id has no document");
    assert!(!open(&mut share, &document_of("d1")).await, "its own document opens, with the edit role");
}

/// H4: a share of the read role opens its document read-only, and its update is dropped with `read_only`. The edit twin
/// opens it to edit, and its update commits and goes to the other connections.
#[tokio::test]
async fn a_read_share_cannot_edit() {
    let (server, clock, verifier) = server().await;
    let document = document_of("d1");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert!(!open(&mut alice, &document).await);
    let mut reader = share_client(&server, &token(&verifier, false)).await;
    assert!(open(&mut reader, &document).await, "the read role is read-only");
    let frames = send(&mut reader, &document, 1, item(S_ID, 0, "r")).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Error, &document, 1), "read_only");
    let mut editor = share_client(&server, &token(&verifier, true)).await;
    assert!(!open(&mut editor, &document).await, "the edit role edits");
    assert!(send(&mut editor, &document, 1, item(S_ID, 0, "e")).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut editor, 1).await, 1);
    let update = next_yjs(&mut alice).await;
    assert_eq!((update.kind, update.seq), (FrameKind::Update, 1), "{update:?}");
    assert_eq!(server.database.yjs_seq(&DocumentId::from(document.as_str())).unwrap(), 1);
}

/// Spec 14.5 (each append batch of a share connection is `BatchSource::Share`): a user's update and a share's update in
/// one batch window go to the store as two batches, each of one source, and both commit. The user's update comes first
/// and the share's joins its window, so a mixed batch would have no source that lets both write.
#[tokio::test]
async fn a_share_update_and_a_user_update_in_one_window_both_commit() {
    let (server, clock, verifier) = server().await;
    let document = document_of("d1");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert!(!open(&mut alice, &document).await);
    let mut editor = share_client(&server, &token(&verifier, true)).await;
    assert!(!open(&mut editor, &document).await);
    assert!(send(&mut alice, &document, 1, item(11, 0, "u")).await.is_empty());
    assert!(send(&mut editor, &document, 1, item(S_ID, 0, "s")).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut alice, 1).await, 1, "the user's batch commits");
    clock.advance(WINDOW);
    let share_ack = next_yjs(&mut editor).await;
    let share_ack = if share_ack.kind == FrameKind::Update { next_yjs(&mut editor).await } else { share_ack };
    assert_eq!((share_ack.kind, share_ack.seq), (FrameKind::Ack, 1), "the share's batch commits: {share_ack:?}");
    assert_eq!(read_ack(&share_ack.payload).ok(), Some(2));
    assert_eq!(server.database.yjs_seq(&DocumentId::from(document.as_str())).unwrap(), 2);
}

/// Spec 14.5: an edit share still obeys the protected keys (`protected_key`). The twin: an edit of another root passes.
#[tokio::test]
async fn an_edit_share_obeys_protected_keys() {
    let (server, _clock, verifier) = server().await;
    let document = document_of("d1");
    let mut editor = share_client(&server, &token(&verifier, true)).await;
    assert!(!open(&mut editor, &document).await);
    let frames = send(&mut editor, &document, 1, item_in(b'm', S_ID, 0, "x")).await;
    assert!(frames.is_empty(), "the root `m` is not protected: {frames:?}");
    let mut meta = Vec::new();
    varuint(1, &mut meta);
    varuint(1, &mut meta);
    varuint(S_ID, &mut meta);
    varuint(1, &mut meta);
    meta.push(4);
    varuint(1, &mut meta);
    varuint(4, &mut meta);
    meta.extend_from_slice(b"meta");
    varuint(1, &mut meta);
    meta.push(b'x');
    varuint(0, &mut meta);
    let frames = send(&mut editor, &document, 2, meta).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(code_of(&frames[0], FrameKind::Error, &document, 2), "protected_key");
}

/// H5 (Review Focus 5): the delete of the share row refuses the next append of the share in the store, and closes the
/// document for the share with `closed` `not_allowed`. The recheck of the delete is held at a gate while the update
/// goes to the store, so the store's own check of the share row refuses it: no row is written. (Under ruling 50 the
/// room holds the `not_allowed` of the refused update for the recheck, which closes the share first: the client gets the
/// `closed`.) The twin: before the delete, an update of the share commits.
#[tokio::test]
async fn deleting_the_share_row_refuses_the_next_append() {
    let (server, clock, verifier) = server().await;
    let document = document_of("d1");
    let id = DocumentId::from(document.as_str());
    let mut editor = share_client(&server, &token(&verifier, true)).await;
    assert!(!open(&mut editor, &document).await);
    assert!(send(&mut editor, &document, 1, item(S_ID, 0, "a")).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut editor, 1).await, 1, "the twin: the share row exists");
    let rooms = server.hub.rooms().clone();
    let gate = rooms.hold_next_recheck();
    let seq = server.write_full(json!([{"op": "delete", "collection": "notes/shares", "id": test_id("s1")}])).unwrap();
    gate.reached().await;
    assert!(send(&mut editor, &document, 2, item(S_ID, 1, "b")).await.is_empty(), "the member still edits until its recheck");
    clock.advance(WINDOW);
    rooms.until("the batch ends", |rooms| rooms.room(&id).is_some_and(|room| room.uncommitted() == 0)).await;
    assert_eq!(server.database.yjs_seq(&id).unwrap(), 1, "the store refused the append of the deleted share");
    gate.release();
    rooms.until("the recheck of the delete", |rooms| rooms.rechecked_through() >= seq).await;
    let closed = next_yjs(&mut editor).await;
    assert_eq!(code_of(&closed, FrameKind::Close, &document, 0), "not_allowed");
}

/// Review Focus 5 (a read share never appends): the delete of the share row closes the document for a share at the
/// recheck of the commit, with `closed` `not_allowed`. The twin: the delete of another share row of the same collection
/// leaves it open, and it gets the next update.
#[tokio::test]
async fn deleting_the_share_row_closes_a_read_share() {
    let (server, _clock, verifier) = server().await;
    let document = document_of("d1");
    let mut reader = share_client(&server, &token(&verifier, false)).await;
    assert!(open(&mut reader, &document).await);
    write(&server, json!([{"op": "delete", "collection": "notes/shares", "id": test_id("s2")}])).await;
    mark(&server, 0).await;
    assert!(before_mark(&mut reader).await.is_empty(), "another share row: the share stays");
    write(&server, json!([{"op": "delete", "collection": "notes/shares", "id": test_id("s1")}])).await;
    let closed = next_yjs(&mut reader).await;
    assert_eq!(code_of(&closed, FrameKind::Close, &document, 0), "not_allowed");
    let room = server.hub.rooms().room(&DocumentId::from(document.as_str())).unwrap();
    assert_eq!(room.connections(), 0, "the share left the room");
}

/// H6: a share connection closes with 4002 at the expiry of its credential, on the clock of the rooms. The twin: a
/// millisecond before, it is open.
#[tokio::test]
async fn an_expired_share_closes_4002() {
    let (server, clock, verifier) = server().await;
    verifier.issue("short", claims("d1", true, "s1", START + 1_000));
    let waits = clock.waits();
    let mut share = share_client(&server, "short").await;
    clock.sleeping(waits + 1).await;
    clock.advance(Duration::from_millis(999));
    share.send(json!({"t": "ping"})).await;
    assert_eq!(share.next().await["t"], "pong", "open before the expiry");
    clock.advance(Duration::from_millis(1));
    assert_eq!(share.read_close().await, Some((4002, "token_expired".to_string())));
}

/// H7: share connections count against the limit of connections of a user under `share:<share row id>`. The third
/// connection of one share row is `too_many_connections`; another share row, and a user, are counted apart; after a close
/// the share row has a place again.
#[tokio::test]
async fn share_connections_count_under_their_share_key() {
    let (server, _clock, verifier) = server_with(|limits| limits.max_connections_per_user = 2).await;
    let token = token(&verifier, false);
    verifier.issue("other", claims("d1", false, "s2", START + 3_600_000));
    let first = share_client(&server, &token).await;
    let _second = share_client(&server, &token).await;
    let (mut third, answer) = Client::hello_with_share(server.port, &token).await;
    assert_eq!(answer["code"], "too_many_connections", "{answer}");
    assert!(third.read_close().await.is_some());
    let _other = share_client(&server, "other").await;
    // Review M2: the row `s1` of another share collection has its own count (the key names the collection too).
    let mut link = claims("d1", false, "s1", START + 3_600_000);
    link.share.0 = CollectionName::parse("notes/links").unwrap();
    verifier.issue("link", link);
    let _link = share_client(&server, "link").await;
    let _alice = Client::connect(server.port, &test_id("alice")).await;
    let open = server.hub.open_sockets();
    drop(first);
    server.hub.until("the first share connection ends", |hub| hub.open_sockets() < open).await;
    let _again = share_client(&server, &token).await;
}

/// H8: a `hello` with both `token` and `share` is `invalid_message`. The twin is H1.
#[tokio::test]
async fn hello_with_token_and_share_is_invalid_message() {
    let (server, _clock, verifier) = server().await;
    let token = token(&verifier, true);
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 8, "token": format!("test:{}", test_id("alice")), "share": token})).await;
    let answer = client.next().await;
    assert_eq!(answer["code"], "invalid_message", "{answer}");
}

/// Ruling 52: an awareness client id is bound to the first principal that uses it in a room. After the user who used it
/// left, a share connection cannot set its state (or null it): the frame is dropped with no error, and the server logs
/// one warning for each (room, client id, principal), with the kinds of the two principals only. The pass twin: the
/// user connects again and uses its id.
#[tokio::test]
async fn a_share_cannot_take_the_awareness_id_of_a_user_who_left() {
    let (logs, ()) = ferrobase_testlog::capture_async(async {
        let (server, _clock, verifier) = server().await;
        let document = document_of("d1");
        let mut watcher = Client::connect(server.port, &test_id("bob")).await;
        assert!(!open(&mut watcher, &document).await);
        let mut alice = Client::connect(server.port, &test_id("alice")).await;
        assert!(!open(&mut alice, &document).await);
        alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 1, "{\"a\":1}"))).await;
        let joined = next_yjs(&mut watcher).await;
        assert_eq!(awareness_ids(&joined.payload), [11], "{joined:?}");
        alice.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
        let left = next_yjs(&mut watcher).await;
        assert_eq!(awareness_ids(&left.payload), [11], "the leave of alice: {left:?}");
        let mut share = share_client(&server, &token(&verifier, false)).await;
        assert!(open(&mut share, &document).await);
        for (clock, state) in [(5, "{\"evil\":1}"), (6, "null"), (7, "{\"evil\":2}")] {
            share.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, clock, state))).await;
        }
        // Another user (the watcher) cannot take the id either; the snapshot of alice below shows that it is dropped.
        watcher.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 8, "{\"b\":1}"))).await;
        // The probe: the share's own id goes to the room after the dropped frames.
        share.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(30, 1, "{\"s\":1}"))).await;
        let next = next_yjs(&mut watcher).await;
        assert_eq!(awareness_ids(&next.payload), [30], "the frames for id 11 were dropped: {next:?}");
        assert!(settle(&mut share, &document).await.is_empty(), "the drop sends no error");
        let mut again = Client::connect(server.port, &test_id("alice")).await;
        assert!(!open(&mut again, &document).await);
        let snapshot = next_yjs(&mut again).await;
        assert_eq!(awareness_ids(&snapshot.payload), [30], "the snapshot has no state of id 11: {snapshot:?}");
        again.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(11, 3, "{\"a\":2}"))).await;
        let back = next_yjs(&mut watcher).await;
        assert_eq!(awareness_ids(&back.payload), [11], "the twin: the same user uses its id again: {back:?}");
    })
    .await;
    let warnings = logs.events_named("an awareness client id of another principal");
    let kinds: Vec<(Option<&str>, Option<&str>)> = warnings.iter().map(|event| (event.field("bound"), event.field("sender"))).collect();
    assert_eq!(kinds, [(Some("user"), Some("share")), (Some("user"), Some("user"))], "{warnings:?}");
    for event in warnings {
        assert_eq!(event.level, tracing::Level::WARN);
        // Review M7: no part of the event names a principal or the credential, also not a span of the connection.
        let text = format!("{event:?}");
        for secret in [test_id("alice"), test_id("bob"), test_id("s1"), "share-read".to_string()] {
            assert!(!text.contains(&secret), "the log line names no principal: {text}");
        }
        assert!(event.field("room").is_some(), "{event:?}");
    }
}

/// Ruling 54 (Review Focus 5): a binary frame of a share connection for a document that it has not opened gets a binary
/// `error` `not_allowed` with its seq, and does nothing: `yjs_seq(d2)` stays 0, and a connection with `d2` open gets no
/// frame. The probe is a frame of its own document `d1`, which must come after the errors.
#[tokio::test]
async fn a_frame_of_a_share_for_an_unopened_document_is_not_allowed() {
    let (server, _clock, verifier) = server().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert!(!open(&mut alice, &document_of("d2")).await);
    let mut editor = share_client(&server, &token(&verifier, true)).await;
    assert!(!open(&mut editor, &document_of("d1")).await);
    let other = document_of("d2");
    editor.send_yjs(&frame(FrameKind::Update, &other, 3, item(S_ID, 0, "x"))).await;
    editor.send_yjs(&frame(FrameKind::Awareness, &other, 0, awareness(S_ID, 1, "{\"s\":1}"))).await;
    editor.send_yjs(&frame(FrameKind::Chunk, &other, 4, vec![0; 16])).await;
    editor.send_yjs(&frame(FrameKind::ChunkAck, &other, 0, chunk_ack_payload(0, 0).to_vec())).await;
    editor.send_yjs(&frame(FrameKind::Close, &other, 0, Vec::new())).await;
    let frames = settle(&mut editor, &document_of("d1")).await;
    let codes: Vec<(u64, String)> = frames.iter().map(|frame| (frame.seq, code_of(frame, FrameKind::Error, &other, frame.seq))).collect();
    let expected: Vec<(u64, String)> = [3, 0, 4, 0, 0].into_iter().map(|seq| (seq, "not_allowed".to_string())).collect();
    assert_eq!(codes, expected, "{frames:?}");
    assert_eq!(server.database.yjs_seq(&DocumentId::from(other.as_str())).unwrap(), 0);
    assert!(settle(&mut alice, &other).await.is_empty(), "the connection with d2 open gets nothing");
}

/// Ruling 54 (the Task 9 rule): the twin for a user connection: its binary frame for a document that it has not opened
/// is a JSON `error` `invalid_message` that names the document, and does nothing.
#[tokio::test]
async fn a_frame_of_a_user_for_an_unopened_document_is_invalid_message() {
    let (server, _clock, _verifier) = server().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let other = document_of("d2");
    alice.send_yjs(&frame(FrameKind::Update, &other, 3, item(11, 0, "x"))).await;
    let answer = alice.next().await;
    assert_eq!(
        (answer["code"].as_str(), answer["id"].as_str()),
        (Some("invalid_message"), Some(format!("y:{other}").as_str())),
        "{answer}"
    );
    assert_eq!(server.database.yjs_seq(&DocumentId::from(other.as_str())).unwrap(), 0);
    alice.send(json!({"t": "ping"})).await;
    assert_eq!(alice.next().await["t"], "pong", "the probe: nothing else came");
}

/// An awareness update of the entries `(id, clock, state)`.
fn awareness_of(entries: &[(u64, u64, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    varuint(u64::try_from(entries.len()).unwrap(), &mut out);
    for (id, clock, state) in entries {
        varuint(*id, &mut out);
        varuint(*clock, &mut out);
        varuint(u64::try_from(state.len()).unwrap(), &mut out);
        out.extend_from_slice(state.as_bytes());
    }
    out
}

/// The limits of the awareness tests of rulings 55 to 57: no rate limit stops their frames.
fn many_frames(limits: &mut Limits) {
    limits.yjs.awareness_per_second = 100_000;
    limits.yjs.rate_per_second = 100_000;
    limits.yjs.rate_burst = 100_000;
    limits.max_connections_per_user = 64;
}

/// The awareness ids that `watcher` gets, until a frame that holds `until`.
async fn ids_until(watcher: &mut Client, until: u64) -> std::collections::BTreeSet<u64> {
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let next = next_yjs(watcher).await;
        if next.kind != FrameKind::Awareness {
            continue;
        }
        let ids = awareness_ids(&next.payload);
        seen.extend(ids.iter().copied());
        if ids.contains(&until) {
            return seen;
        }
    }
}

/// Opens `document` on `client`, sends the entries of `ids` (state `{}`, clock `clock`), and, with `close`, closes it.
/// The awareness frames of the others that came before the `state_reply` are skipped.
async fn present(client: &mut Client, document: &str, ids: &[u64], clock: u64, close: bool) {
    client.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    loop {
        let next = next_yjs(client).await;
        if next.kind == FrameKind::StateReply {
            break;
        }
        assert_eq!(next.kind, FrameKind::Awareness, "{next:?}");
    }
    let entries: Vec<(u64, u64, &str)> = ids.iter().map(|id| (*id, clock, "{}")).collect();
    client.send_yjs(&frame(FrameKind::Awareness, document, 0, awareness_of(&entries))).await;
    if close {
        client.send_yjs(&frame(FrameKind::Close, document, 0, Vec::new())).await;
    }
}

/// Ruling 55 (Review I5), the refusal: a principal whose 32 bound ids are all held by live connections binds no new id.
/// Five live connections of alice send 8 new ids each: the fifth's are dropped, and a sixth's too, with one warn line.
/// The twin: another principal (a share) still binds a new id.
#[tokio::test]
async fn a_principal_with_32_live_ids_binds_no_more() {
    let (logs, ()) = ferrobase_testlog::capture_async(async {
        let (server, _clock, verifier) = server_with(many_frames).await;
        let document = document_of("d1");
        let mut watcher = Client::connect(server.port, &test_id("bob")).await;
        open(&mut watcher, &document).await;
        let mut live = Vec::new();
        for round in 0..6u64 {
            let mut alice = Client::connect(server.port, &test_id("alice")).await;
            let ids: Vec<u64> = (0..8).map(|n| 100 + round * 8 + n).collect();
            present(&mut alice, &document, &ids, 1, false).await;
            // The probe of the connection: its awareness frame has run.
            settle(&mut alice, &document).await;
            live.push(alice);
        }
        let mut share = share_client(&server, &token(&verifier, false)).await;
        present(&mut share, &document, &[300], 1, false).await;
        let seen = ids_until(&mut watcher, 300).await;
        let alice_ids: Vec<u64> = seen.iter().copied().filter(|id| *id < 300).collect();
        assert_eq!(alice_ids, (100..132).collect::<Vec<u64>>(), "alice bound the ids of its first 4 connections only");
    })
    .await;
    let over = logs.events_named("an awareness client id over the cap of its principal");
    assert_eq!(over.len(), 1, "one line for the principal: {over:?}");
    assert_eq!((over[0].field("sender"), over[0].level), (Some("user"), tracing::Level::WARN), "{over:?}");
}

/// Ruling 56: Yjs makes a new client id for each new `Y.Doc`, so a user who reloads gets a new id each time. A principal
/// at its cap frees its own oldest bound id that no live member holds, and binds the new one: alice opens and closes
/// the document 40 times with a new id each time, and each id gets to the room.
#[tokio::test]
async fn a_principal_at_its_cap_frees_its_own_idle_ids() {
    let (server, _clock, _verifier) = server_with(many_frames).await;
    let document = document_of("d1");
    let mut watcher = Client::connect(server.port, &test_id("bob")).await;
    open(&mut watcher, &document).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    for round in 0..40u64 {
        present(&mut alice, &document, &[1_000 + round], 1, true).await;
        assert!(ids_until(&mut watcher, 1_000 + round).await.contains(&(1_000 + round)), "the id of open {round}");
    }
}

/// Ruling 56, the other principal: a principal at its cap frees only its own ids. A share leaves 32 idle ids (100 to
/// 131); alice, at its cap with 32 idle ids (200 to 231), binds 240 (it frees 200), and its frame for the share's id
/// 100 is dropped. The twin: the share still uses its id 100.
#[tokio::test]
async fn a_principal_never_frees_the_ids_of_another() {
    let (server, _clock, verifier) = server_with(many_frames).await;
    let document = document_of("d1");
    let mut watcher = Client::connect(server.port, &test_id("bob")).await;
    open(&mut watcher, &document).await;
    let mut share = share_client(&server, &token(&verifier, false)).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    for round in 0..4u64 {
        let ids: Vec<u64> = (0..8).map(|n| 100 + round * 8 + n).collect();
        present(&mut share, &document, &ids, 1, true).await;
        let ids: Vec<u64> = (0..8).map(|n| 200 + round * 8 + n).collect();
        present(&mut alice, &document, &ids, 1, true).await;
    }
    present(&mut alice, &document, &[240], 1, false).await;
    ids_until(&mut watcher, 240).await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(100, 9, "{\"a\":1}"))).await;
    alice.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(241, 1, "{}"))).await;
    let seen = ids_until(&mut watcher, 241).await;
    assert!(!seen.contains(&100), "alice cannot take the share's id 100: {seen:?}");
    present(&mut share, &document, &[100], 9, false).await;
    assert!(ids_until(&mut watcher, 100).await.contains(&100), "the twin: the share still holds its id 100");
}

/// Ruling 57: the cap of a share counts for each connection of the share, so 40 anonymous viewers of one link each get
/// presence.
#[tokio::test]
async fn forty_viewers_of_one_link_each_get_presence() {
    let (server, _clock, verifier) = server_with(many_frames).await;
    let document = document_of("d1");
    let mut watcher = Client::connect(server.port, &test_id("bob")).await;
    open(&mut watcher, &document).await;
    let token = token(&verifier, false);
    let mut viewers = Vec::new();
    for viewer in 0..40u64 {
        let mut client = share_client(&server, &token).await;
        present(&mut client, &document, &[500 + viewer], 1, false).await;
        assert!(ids_until(&mut watcher, 500 + viewer).await.contains(&(500 + viewer)), "viewer {viewer}");
        viewers.push(client);
    }
}

/// Ruling 57: one share connection that opens the document 5,000 times with a new id each time stays at its cap and
/// keeps presence; the 5,000 ids are more than the room cap of 4,096, so the freed ids leave the room. The twin of the
/// room cap: another principal still binds an id after them.
#[tokio::test]
async fn a_viewer_that_reopens_5000_times_keeps_presence() {
    let (server, _clock, verifier) = server_with(many_frames).await;
    let document = document_of("d1");
    let mut watcher = Client::connect(server.port, &test_id("bob")).await;
    open(&mut watcher, &document).await;
    let mut viewer = share_client(&server, &token(&verifier, false)).await;
    for round in 0..5_000u64 {
        present(&mut viewer, &document, &[10_000 + round], 1, true).await;
        ids_until(&mut watcher, 10_000 + round).await;
    }
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    present(&mut alice, &document, &[300], 1, false).await;
    ids_until(&mut watcher, 300).await;
}

/// Ruling 57 (coordinator change): an id of a share is held by its connection. Another viewer of the same link cannot
/// set or clear it while the holder is a live member: the frame is dropped, with one warn line. The twin: after the
/// holder leaves, a new connection of the link with the same id (a reconnect) uses it.
#[tokio::test]
async fn a_viewer_cannot_change_the_live_id_of_another_viewer() {
    let (logs, ()) = ferrobase_testlog::capture_async(async {
        let (server, _clock, verifier) = server_with(many_frames).await;
        let document = document_of("d1");
        let mut watcher = Client::connect(server.port, &test_id("bob")).await;
        open(&mut watcher, &document).await;
        let token = token(&verifier, false);
        let mut first = share_client(&server, &token).await;
        present(&mut first, &document, &[700], 1, false).await;
        ids_until(&mut watcher, 700).await;
        let mut second = share_client(&server, &token).await;
        present(&mut second, &document, &[701], 1, false).await;
        ids_until(&mut watcher, 701).await;
        for (clock, state) in [(5, "{\"evil\":1}"), (6, "null"), (7, "{\"evil\":2}")] {
            second.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(700, clock, state))).await;
        }
        // The probe: a frame of the second viewer for its own id comes next.
        second.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(701, 2, "{}"))).await;
        let next = next_yjs(&mut watcher).await;
        assert_eq!(awareness_ids(&next.payload), [701], "the frames for the live id 700 were dropped: {next:?}");
        first.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
        let left = next_yjs(&mut watcher).await;
        assert_eq!(awareness_ids(&left.payload), [700], "the leave of the first viewer: {left:?}");
        let mut again = share_client(&server, &token).await;
        present(&mut again, &document, &[700], 9, false).await;
        let back = next_yjs(&mut watcher).await;
        assert_eq!(awareness_ids(&back.payload), [700], "the twin: a reconnect uses the id: {back:?}");
    })
    .await;
    let held = logs.events_named("an awareness client id of another live connection");
    assert_eq!(held.len(), 1, "one line: {held:?}");
    assert_eq!((held[0].field("sender"), held[0].level), (Some("share"), tracing::Level::WARN), "{held:?}");
}

/// The principal of the share row `s1` of the tests, as the room names it.
fn share_principal() -> String {
    format!("share:notes/shares/{}", test_id("s1"))
}

/// The limits of `many_frames`, with `connections` places for each user and each share link.
fn many_frames_with(connections: usize) -> impl FnOnce(&mut Limits) {
    move |limits| {
        many_frames(limits);
        limits.max_connections_per_user = connections;
    }
}

/// One socket of the link: `rounds` opens, each with 8 new ids from `first` (8 is the cap of one member), and a close.
/// It waits until the watcher has the last id of each open, so the watcher's queue stays short.
async fn cycle_socket(server: &TestServer, watcher: &mut Client, token: &str, first: u64, rounds: u64) {
    let document = document_of("d1");
    let mut socket = share_client(server, token).await;
    for round in 0..rounds {
        let ids: Vec<u64> = (0..8).map(|n| first + round * 8 + n).collect();
        present(&mut socket, &document, &ids, 1, true).await;
        ids_until(watcher, ids[7]).await;
    }
}

/// Ruling 59: one link binds at most 32 x its connection limit ids in all (1,024 at the defaults), clamped to a quarter
/// of the room cap (ruling 60). A link that cycles
/// through 200 sockets, each with 32 new ids, frees its own oldest idle ids at that cap, so it never fills the room.
/// The twin: after that, a user still binds a new id.
#[tokio::test]
async fn a_link_that_cycles_many_sockets_stays_under_its_total_cap() {
    let (server, _clock, verifier) = server_with(many_frames_with(32)).await;
    let document = document_of("d1");
    let room = DocumentId::from(document.as_str());
    let mut watcher = Client::connect(server.port, &test_id("bob")).await;
    open(&mut watcher, &document).await;
    let token = token(&verifier, false);
    for socket in 0..200u64 {
        cycle_socket(&server, &mut watcher, &token, 100_000 + socket * 32, 4).await;
        let bound = server.hub.rooms().room(&room).unwrap().awareness_bound_of(&share_principal());
        assert!(bound <= 32 * 32, "socket {socket}: the link holds {bound} ids");
    }
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    present(&mut alice, &document, &[300], 1, false).await;
    assert!(ids_until(&mut watcher, 300).await.contains(&300), "a user still binds");
}

/// Ruling 60: at a connection limit of 200, 32 x the limit is more than the room cap, so the total of a link is clamped
/// to a quarter of the room cap. A link that opens sockets one after another, each with 32 new ids, stays at or under
/// that quarter. The twin: after that, a user still binds a new id.
#[tokio::test]
async fn a_link_of_a_high_connection_limit_stays_under_a_quarter_of_the_room_cap() {
    let (server, _clock, verifier) = server_with(many_frames_with(200)).await;
    let document = document_of("d1");
    let room = DocumentId::from(document.as_str());
    let mut watcher = Client::connect(server.port, &test_id("bob")).await;
    open(&mut watcher, &document).await;
    let token = token(&verifier, false);
    // 100 sockets try 3,200 ids, about three times the clamp.
    for socket in 0..100u64 {
        cycle_socket(&server, &mut watcher, &token, 100_000 + socket * 32, 4).await;
        let bound = server.hub.rooms().room(&room).unwrap().awareness_bound_of(&share_principal());
        assert!(bound <= ferrobase_yjs::MAX_BOUND_IDS / 4, "socket {socket}: the link holds {bound} ids");
    }
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    present(&mut alice, &document, &[300], 1, false).await;
    assert!(ids_until(&mut watcher, 300).await.contains(&300), "a user still binds");
}

/// Ruling 56 at the room cap (Re-review 2, item 2): a room of 4,096 bound ids, of alice and four links (one link holds
/// at most a quarter of the cap, ruling 60). A new socket of the last link, which is under its total, frees an idle id
/// of its own link, not the idle ids of alice: its frame for alice's id 50 is dropped. A user with no idle id of its own
/// (bob) gets no new id, with one warn line. The twin: alice uses its id 50 again.
#[tokio::test]
async fn at_the_room_cap_a_principal_frees_only_its_own_idle_ids() {
    let (logs, ()) = ferrobase_testlog::capture_async(async {
        let (server, _clock, verifier) = server_with(many_frames_with(200)).await;
        let document = document_of("d1");
        let room = DocumentId::from(document.as_str());
        let mut watcher = Client::connect(server.port, &test_id("bob")).await;
        open(&mut watcher, &document).await;
        let mut alice = Client::connect(server.port, &test_id("alice")).await;
        present(&mut alice, &document, &(50..58).collect::<Vec<u64>>(), 1, true).await;
        ids_until(&mut watcher, 57).await;
        let rows = ["s3", "s4"]
            .map(|share| json!({"op": "insert", "collection": "notes/shares", "row": {"id": test_id(share), "doc": test_id("d1")}}));
        write(&server, Value::Array(rows.to_vec())).await;
        // 4,088 ids of the links, all idle after their close: three links of 32 sockets of 32 ids (1,024, the total of a
        // link), and the last link with 31 sockets of 32 and one of 24 (1,016).
        let mut token = String::new();
        for (link, share) in (1..).zip(["s1", "s2", "s3", "s4"]) {
            token = format!("share-read-{share}");
            verifier.issue(&token, claims("d1", false, share, START + 3_600_000));
            for socket in 0..32u64 {
                let rounds = if share == "s4" && socket == 31 { 3 } else { 4 };
                cycle_socket(&server, &mut watcher, &token, link * 100_000 + socket * 32, rounds).await;
            }
        }
        let last = format!("share:notes/shares/{}", test_id("s4"));
        assert_eq!(server.hub.rooms().room(&room).unwrap().awareness_bound_of(&last), 1_016);
        let mut sender = share_client(&server, &token).await;
        present(&mut sender, &document, &[9_000], 1, false).await;
        ids_until(&mut watcher, 9_000).await;
        sender.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(50, 9, "{\"s\":1}"))).await;
        sender.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(9_001, 1, "{}"))).await;
        let seen = ids_until(&mut watcher, 9_001).await;
        assert!(!seen.contains(&50), "the link cannot take alice's idle id 50: {seen:?}");
        watcher.send_yjs(&frame(FrameKind::Awareness, &document, 0, awareness(400, 1, "{}"))).await;
        settle(&mut watcher, &document).await;
        let mut again = Client::connect(server.port, &test_id("alice")).await;
        present(&mut again, &document, &[50], 9, false).await;
        assert!(ids_until(&mut sender, 50).await.contains(&50), "the twin: alice uses its id 50 again");
        let held = server.hub.rooms().room(&room).unwrap().awareness_bound_of(&format!("user:{}", test_id("bob")));
        assert_eq!(held, 0, "bob got no id past the room cap");
    })
    .await;
    let full = logs.events_named("an awareness client id over the cap of the room");
    assert_eq!(full.len(), 1, "one line: {full:?}");
    assert_eq!((full[0].field("sender"), full[0].level), (Some("user"), tracing::Level::WARN), "{full:?}");
    let text = format!("{:?}", full[0]);
    assert!(!text.contains(&test_id("bob")) && !text.contains("share-read"), "no user and no credential: {text}");
}

/// Re-review 2, item 3: an id that a new connection of the link takes again counts under the cap key of the new
/// connection. Socket A binds 32 ids and closes; socket B takes those 32 again, then sends a new id: B is at its cap
/// of 32, so it frees one of them, and the link holds 32 ids, not 33.
#[tokio::test]
async fn a_reclaimed_id_counts_for_the_new_connection() {
    let (server, _clock, verifier) = server_with(many_frames).await;
    let document = document_of("d1");
    let room = DocumentId::from(document.as_str());
    let mut watcher = Client::connect(server.port, &test_id("bob")).await;
    open(&mut watcher, &document).await;
    let token = token(&verifier, false);
    cycle_socket(&server, &mut watcher, &token, 100, 4).await;
    let mut second = share_client(&server, &token).await;
    for round in 0..4u64 {
        let ids: Vec<u64> = (0..8).map(|n| 100 + round * 8 + n).collect();
        present(&mut second, &document, &ids, 5, true).await;
        ids_until(&mut watcher, ids[7]).await;
    }
    present(&mut second, &document, &[999], 1, false).await;
    ids_until(&mut watcher, 999).await;
    assert_eq!(server.hub.rooms().room(&room).unwrap().awareness_bound_of(&share_principal()), 32);
}

/// A share connection said its `hello`: the time to send `hello` does not bind it, the idle time does (found in fix
/// round 3: the full suite closed the 5,000-reopen viewer with `no_hello` after the pre-hello time). The idle time is
/// far shorter than the pre-hello time, so the close of a share connection that sends nothing is `idle`. The twin: a
/// user connection closes the same way.
#[tokio::test]
async fn a_share_connection_is_bound_by_the_idle_time_not_the_pre_hello_time() {
    let (server, _clock, verifier) = server_with(|limits| {
        limits.idle_timeout = Duration::from_millis(200);
        limits.pre_hello_timeout = Duration::from_secs(30);
    })
    .await;
    let mut share = share_client(&server, &token(&verifier, false)).await;
    assert_eq!(share.read_close().await, Some((4000, "idle".to_string())));
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(alice.read_close().await, Some((4000, "idle".to_string())), "the twin: a user");
}

/// The hub checks the end of a share credential on its own clock too (a layer under the verifier's check): with a
/// verifier that does not check the expiry, a claim past its end is `token_expired`, 4002. The twin: a claim 1 ms before
/// its end is `ready`.
#[tokio::test]
async fn the_hub_refuses_an_expired_share_claim_itself() {
    let clock = TestClock::at(START);
    let verifier = TestShareVerifier::ignoring_expiry();
    let server = server_of(|_| {}, clock, verifier.clone()).await;
    verifier.issue("ended", claims("d1", false, "s1", START));
    verifier.issue("open", claims("d1", false, "s1", START + 1));
    let (mut ended, answer) = Client::hello_with_share(server.port, "ended").await;
    assert_eq!(answer["code"], "token_expired", "{answer}");
    assert_eq!(ended.read_close().await, Some((4002, "token_expired".to_string())));
    let _open = share_client(&server, "open").await;
}

/// A share row removed by another tool (no commit, so no recheck of the commit path): the store refuses the next append
/// of the share, and the writer then rechecks the room, which closes the document for the share with `closed`
/// `not_allowed`. This is the only layer that closes it here. The twin: before the removal an update commits.
#[tokio::test]
async fn a_share_row_removed_behind_the_server_closes_the_share_at_its_next_append() {
    let (server, clock, verifier) = server().await;
    let document = document_of("d1");
    let id = DocumentId::from(document.as_str());
    let mut editor = share_client(&server, &token(&verifier, true)).await;
    assert!(!open(&mut editor, &document).await);
    assert!(send(&mut editor, &document, 1, item(S_ID, 0, "a")).await.is_empty());
    clock.advance(WINDOW);
    assert_eq!(ack(&mut editor, 1).await, 1, "the twin: the share row exists");
    let removed = server.database.behind_the_writer(|conn| conn.execute("DELETE FROM notes_shares WHERE id = ?1", [test_id("s1")]));
    assert_eq!(removed.unwrap(), 1);
    // The update joins its batch before the window moves (the probe of `send`).
    assert!(send(&mut editor, &document, 2, item(S_ID, 1, "b")).await.is_empty());
    clock.advance(WINDOW);
    let closed = loop {
        let next = next_yjs(&mut editor).await;
        if next.kind == FrameKind::Close {
            break next;
        }
        assert_eq!(code_of(&next, FrameKind::Error, &document, 2), "not_allowed");
    };
    assert_eq!(code_of(&closed, FrameKind::Close, &document, 0), "not_allowed");
    assert_eq!(server.database.yjs_seq(&id).unwrap(), 1, "the store refused the append");
}
