//! Yjs awareness (plan 2d-3 Task 11; spec 2d section 12.5): the relay to the other connections of the room, the
//! synthetic leave, the ids of another connection, the rate, the snapshot of a new connection, a read-only sender, the
//! bound of the entries, the wait bound of an open (Task 9 N2), the actor check (ruling 42) and `yjs.awarenessBytes`.
//!
//! A frame of a room goes through the room's queue of the connection, which the connection reads after its socket: a
//! `ping` does not prove that no relay came. A test proves that a relay did not come with a later relay that must come:
//! the queue keeps the order, so the later relay is the next frame. The awareness rate runs on a `TestClock`.
use std::{collections::BTreeMap, time::Duration};

use bytes::Bytes;
use ferrobase_data::yjs::{AppendBatch, BatchSource, DocumentId};
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    test_support::{Client, Frame, TestClock, TestServer, start, start_with_config, start_with_config_and_clock, test_id},
    yjs_wire::{ChunkHeader, FrameKind, YjsFrame, chunk_ack_payload, read_ack, read_state_reply, ulid_bytes},
};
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

/// A y-protocols awareness update: each entry (client id, clock, state JSON).
fn awareness(entries: &[(u64, u64, &str)]) -> Vec<u8> {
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

/// Reads a lib0 unsigned varint at `at`.
fn read_varuint(bytes: &[u8], at: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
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

/// The entries of an awareness update: client id to (clock, state).
fn entries_of(update: &[u8]) -> BTreeMap<u64, (u64, String)> {
    let mut at = 0;
    let count = read_varuint(update, &mut at);
    let mut entries = BTreeMap::new();
    for _ in 0..count {
        let id = read_varuint(update, &mut at);
        let clock = read_varuint(update, &mut at);
        let length = usize::try_from(read_varuint(update, &mut at)).unwrap();
        let state = String::from_utf8(update[at..at + length].to_vec()).unwrap();
        at += length;
        entries.insert(id, (clock, state));
    }
    assert_eq!(at, update.len(), "the update has bytes after its entries");
    entries
}

/// The entries `(id, clock, state)` as `entries_of` gives them.
fn expected(entries: &[(u64, u64, &str)]) -> BTreeMap<u64, (u64, String)> {
    entries.iter().map(|(id, clock, state)| (*id, (*clock, (*state).to_string()))).collect()
}

/// A frame of the client.
fn frame(kind: FrameKind, document: &str, seq: u64, payload: Vec<u8>) -> YjsFrame {
    YjsFrame { kind, document: bits(document), seq, payload: Bytes::from(payload) }
}

/// Sends an `awareness` frame with the entries.
async fn send(client: &mut Client, document: &str, entries: &[(u64, u64, &str)]) {
    client.send_yjs(&frame(FrameKind::Awareness, document, 0, awareness(entries))).await;
}

/// Reads the next frame, which must be an `awareness` frame of `document`, and gives its entries.
async fn relayed(client: &mut Client, document: &str) -> BTreeMap<u64, (u64, String)> {
    let next = client.next_binary().await;
    assert_eq!((next.kind, next.document, next.seq), (FrameKind::Awareness, bits(document), 0), "{next:?}");
    entries_of(&next.payload)
}

/// The code of a `closed` or an `error` frame of `kind`.
fn code_of(frame: &YjsFrame, kind: FrameKind) -> String {
    assert_eq!(frame.kind, kind, "{frame:?}");
    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
    body["code"].as_str().unwrap().to_string()
}

/// Sends a `state_request` with the empty state vector and asserts that the answer is a `state_reply`.
async fn open(client: &mut Client, document: &str) -> YjsFrame {
    client.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    let reply = client.next_binary().await;
    assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
    reply
}

/// Sends a `ping` and asserts that its `pong` is the next frame: the server sent no answer of its own before it (an
/// error, or a frame of the same turn as a `state_reply`).
async fn probe(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next_frame().await, Frame::Json(json!({"t": "pong"})), "a frame came before the pong");
}

/// Opens `document` for a new connection of `user`.
async fn joined(server: &TestServer, user: &str, document: &str) -> Client {
    let mut client = Client::connect(server.port, &test_id(user)).await;
    open(&mut client, document).await;
    client
}

/// A1: an awareness update goes to the other connections of the room, not back to its sender, and not to a connection
/// that has not opened the document (M5): one that opened another document only, and one whose open was refused.
#[tokio::test]
async fn awareness_goes_to_the_others() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1", "d2"], "alice");
    insert(&server, "shared", &["s1"], "alice");
    let document = document_of("d1");
    let mut a = joined(&server, "alice", &document).await;
    let mut b = joined(&server, "alice", &document).await;
    let mut c = joined(&server, "alice", &document).await;
    let mut elsewhere = joined(&server, "alice", &document_of("d2")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    bob.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    assert_eq!(code_of(&bob.next_binary().await, FrameKind::Close), "not_allowed");
    send(&mut a, &document, &[(11, 1, r#"{"cursor":1}"#)]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 1, r#"{"cursor":1}"#)]));
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 1, r#"{"cursor":1}"#)]));
    // The relay went out: the next frame of each connection without the document is the answer of its own open.
    open(&mut elsewhere, &document_of("d2")).await;
    open(&mut bob, &document_of("s1")).await;
    // The sender gets no echo: the next frame of a is the update of b.
    send(&mut b, &document, &[(12, 1, r#"{"cursor":2}"#)]).await;
    assert_eq!(relayed(&mut a, &document).await, expected(&[(12, 1, r#"{"cursor":2}"#)]));
    assert_eq!(relayed(&mut c, &document).await, expected(&[(12, 1, r#"{"cursor":2}"#)]));
}

/// A2 (Review Focus 4): the TCP stream of a client ends with no close frame. The other connection gets one awareness
/// update that sets each of its ids to null with the clock + 1, and a later connection of the same user sees no ghost.
/// A `close` sends the leave too.
#[tokio::test]
async fn a_socket_cut_sends_a_synthetic_leave() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let room = DocumentId::from(document.as_str());
    let mut a = joined(&server, "alice", &document).await;
    let mut b = joined(&server, "alice", &document).await;
    let mut c = joined(&server, "alice", &document).await;
    send(&mut a, &document, &[(11, 1, "{}"), (12, 3, "{}")]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 1, "{}"), (12, 3, "{}")]));
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 1, "{}"), (12, 3, "{}")]));
    send(&mut b, &document, &[(20, 1, r#"{"b":1}"#)]).await;
    assert_eq!(relayed(&mut a, &document).await, expected(&[(20, 1, r#"{"b":1}"#)]));
    assert_eq!(relayed(&mut c, &document).await, expected(&[(20, 1, r#"{"b":1}"#)]));
    drop(a);
    // The socket place goes back after the connection left its rooms (`Connection::release`).
    server.hub.until("the cut connection is released", |hub| hub.open_sockets() == 2).await;
    send(&mut c, &document, &[(30, 1, r#"{"c":1}"#)]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 2, "null"), (12, 4, "null")]), "one leave with both ids, first");
    assert_eq!(relayed(&mut b, &document).await, expected(&[(30, 1, r#"{"c":1}"#)]));
    assert_eq!(server.hub.rooms().room(&room).unwrap().awareness_entries(), 2);
    // A later connection of the same user: its snapshot holds the states of b and c only.
    let mut d = Client::connect(server.port, &test_id("alice")).await;
    open(&mut d, &document).await;
    assert_eq!(relayed(&mut d, &document).await, expected(&[(20, 1, r#"{"b":1}"#), (30, 1, r#"{"c":1}"#)]));
    probe(&mut d).await;
    // A `close` is a leave too: after b's `close` ran (its `pong`), the leave is in the queue of d before c's relay.
    b.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    probe(&mut b).await;
    send(&mut c, &document, &[(30, 2, r#"{"c":2}"#)]).await;
    assert_eq!(relayed(&mut d, &document).await, expected(&[(20, 2, "null")]), "the leave of b, first");
    assert_eq!(relayed(&mut d, &document).await, expected(&[(30, 2, r#"{"c":2}"#)]));
    assert_eq!(server.hub.rooms().room(&room).unwrap().awareness_entries(), 1);
}

/// A3: a connection may change only the ids that it introduced. The entry for the id of another connection is dropped;
/// the twin: its own id in the same update goes on.
#[tokio::test]
async fn another_connections_id_is_not_changed() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut a = joined(&server, "alice", &document).await;
    let mut b = joined(&server, "alice", &document).await;
    let mut c = joined(&server, "alice", &document).await;
    send(&mut a, &document, &[(11, 1, r#"{"a":1}"#)]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 1, r#"{"a":1}"#)]));
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 1, r#"{"a":1}"#)]));
    send(&mut b, &document, &[(11, 9, r#"{"evil":1}"#), (12, 1, r#"{"b":1}"#)]).await;
    assert_eq!(relayed(&mut c, &document).await, expected(&[(12, 1, r#"{"b":1}"#)]), "the entry of a's id is dropped");
    assert_eq!(relayed(&mut a, &document).await, expected(&[(12, 1, r#"{"b":1}"#)]));
    // An update with only another connection's id sends nothing: the next frame of c is a's own change.
    send(&mut b, &document, &[(11, 10, "null")]).await;
    send(&mut a, &document, &[(11, 2, r#"{"a":2}"#)]).await;
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 2, r#"{"a":2}"#)]));
    // The room kept a's state: a new connection sees it.
    let mut d = joined(&server, "alice", &document).await;
    assert_eq!(relayed(&mut d, &document).await, expected(&[(11, 2, r#"{"a":2}"#), (12, 1, r#"{"b":1}"#)]));
}

/// A4: over `yjs.awarenessPerSecond` (20) frames of one connection for one document in one second, the server keeps
/// the newest and sends it at the end of the second on the clock; the others are dropped with no error. The twin: the
/// first 20 go at once.
#[tokio::test]
async fn over_the_rate_only_the_newest_is_kept() {
    let clock = TestClock::at(1_800_000_000_000);
    let server = start_with_config_and_clock(SCHEMA, HubConfig::default(), clock.clone()).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut a = joined(&server, "alice", &document).await;
    let mut b = joined(&server, "alice", &document).await;
    let states: Vec<String> = (1..=25).map(|n| format!(r#"{{"n":{n}}}"#)).collect();
    for (clock, state) in (1..=25u64).zip(&states) {
        send(&mut a, &document, &[(11, clock, state)]).await;
    }
    // No error comes for the frames over the rate.
    probe(&mut a).await;
    for (clock, state) in (1..=20u64).zip(&states) {
        assert_eq!(relayed(&mut b, &document).await, expected(&[(11, clock, state)]), "frame {clock}");
    }
    clock.advance(Duration::from_secs(1));
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 25, &states[24])]), "the newest at the end of the second");
    // Each later second has its own 20.
    send(&mut a, &document, &[(11, 26, "{}")]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 26, "{}")]));
}

/// A5: a new connection gets the snapshot after its `state_reply`; a connection that opens before any state gets none.
#[tokio::test]
async fn a_new_connection_gets_the_snapshot() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    open(&mut a, &document).await;
    probe(&mut a).await;
    send(&mut a, &document, &[(11, 4, r#"{"a":1}"#), (12, 2, r#"{"a":2}"#)]).await;
    probe(&mut a).await;
    let mut c = Client::connect(server.port, &test_id("alice")).await;
    c.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    assert_eq!(c.next_binary().await.kind, FrameKind::StateReply, "the reply comes first");
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 4, r#"{"a":1}"#), (12, 2, r#"{"a":2}"#)]));
    probe(&mut c).await;
}

/// A6: a read-only connection sends awareness (its cursor shows).
#[tokio::test]
async fn a_read_only_connection_sends_awareness() {
    let server = start(SCHEMA).await;
    insert(&server, "shared", &["s1"], "alice");
    let document = document_of("s1");
    let mut alice = joined(&server, "alice", &document).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let reply = open(&mut bob, &document).await;
    assert!(read_state_reply(&reply.payload).unwrap().read_only, "bob reads and does not edit");
    send(&mut bob, &document, &[(30, 1, r#"{"user":"bob"}"#)]).await;
    assert_eq!(relayed(&mut alice, &document).await, expected(&[(30, 1, r#"{"user":"bob"}"#)]));
    probe(&mut bob).await;
}

/// A7 (Task 4i, K10): 1,000 connections join, set a state and leave, one at a time, beside one live connection. After
/// each leave the room holds 1 entry, and the snapshot of each new connection holds the live state only. Each of the
/// 1,000 is another user (a document that each user reads): one principal binds at most `MAX_IDS_PER_PRINCIPAL` ids in
/// a room (plan 2d-3 ruling 55), and the 1,000 ids stay under the room's `MAX_BOUND_IDS`.
#[tokio::test]
async fn left_entries_do_not_accumulate() {
    let server = start(SCHEMA).await;
    insert(&server, "shared", &["d1"], "alice");
    server.add_users(&(0..1_000u64).map(|n| test_id(&format!("u{n}"))).collect::<Vec<_>>());
    let document = document_of("d1");
    let room = DocumentId::from(document.as_str());
    let mut live = joined(&server, "alice", &document).await;
    send(&mut live, &document, &[(1, 1, r#"{"live":1}"#)]).await;
    probe(&mut live).await;
    for n in 0..1_000u64 {
        let mut client = joined(&server, &format!("u{n}"), &document).await;
        assert_eq!(relayed(&mut client, &document).await, expected(&[(1, 1, r#"{"live":1}"#)]), "the snapshot of {n}");
        let id = 1_000 + n;
        send(&mut client, &document, &[(id, 1, "{}")]).await;
        assert_eq!(relayed(&mut live, &document).await, expected(&[(id, 1, "{}")]));
        // Half leave with a socket end, half with a `close`.
        if n % 2 == 0 {
            drop(client);
        } else {
            client.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
        }
        assert_eq!(relayed(&mut live, &document).await, expected(&[(id, 2, "null")]), "the leave of {n}");
        assert_eq!(server.hub.rooms().room(&room).unwrap().awareness_entries(), 1, "after the leave of {n}");
    }
}

/// Task 9 N2: an awareness frame over the bound of the frames that wait for an open (`RATE_BURST`, 4 here) is dropped
/// with no error, as an awareness frame over the rate is. The twin: the frames under the bound go after the
/// `state_reply`, in order.
#[tokio::test]
async fn an_awareness_frame_over_the_wait_bound_is_dropped() {
    let limits = Limits { rate_burst: 4, ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut b = joined(&server, "alice", &document).await;
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let gate = server.hub.rooms().hold_next_join();
    a.send_yjs(&frame(FrameKind::StateRequest, &document, 0, vec![0])).await;
    gate.reached().await;
    for clock in 1..=5u64 {
        send(&mut a, &document, &[(11, clock, "{}")]).await;
    }
    // The fifth waits over the bound: no error comes.
    probe(&mut a).await;
    gate.release();
    assert_eq!(a.next_binary().await.kind, FrameKind::StateReply);
    for clock in 1..=4u64 {
        assert_eq!(relayed(&mut b, &document).await, expected(&[(11, clock, "{}")]), "frame {clock}");
    }
    // The fifth was dropped: the next frame of b is the sixth.
    send(&mut a, &document, &[(11, 6, "{}")]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 6, "{}")]));
}

/// Ruling 42: an awareness frame of an impersonation connection whose actor ended is refused with the close of spec
/// 9.3 before the room takes it; the twin of a live actor is relayed.
#[tokio::test]
async fn an_impersonation_awareness_whose_actor_ended_is_refused() {
    use ferrobase_sync::{auth::SessionKind, test_support::TestAuthenticator};
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let alice = test_id("alice");
    let good = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "good");
    let gone = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "gone");
    server.authenticator.mark_session(&good);
    server.authenticator.mark_session(&gone);
    let mut observer = joined(&server, "alice", &document).await;
    let (mut twin, _) = Client::connect_with_token(server.port, &good).await;
    let (mut client, _) = Client::connect_with_token(server.port, &gone).await;
    open(&mut twin, &document).await;
    open(&mut client, &document).await;
    server.authenticator.end_actor(&gone);
    send(&mut client, &document, &[(40, 1, r#"{"gone":1}"#)]).await;
    // The refusal is the answer of the same turn: it comes before the `pong` of a later `ping`.
    client.send(json!({"t": "ping"})).await;
    let Frame::Json(answer) = client.next_frame().await else { panic!("a JSON refusal") };
    assert_eq!((answer["code"].as_str(), answer["id"].clone()), (Some("session_ended"), json!(format!("y:{document}"))), "{answer}");
    assert_eq!(client.next_or_close().await.err(), Some(Some(4003)), "the connection closes");
    send(&mut twin, &document, &[(41, 1, r#"{"good":1}"#)]).await;
    assert_eq!(relayed(&mut observer, &document).await, expected(&[(41, 1, r#"{"good":1}"#)]), "the refused state never came");
}

/// `yjs.awarenessBytes` (64 here): a larger awareness frame is `error` `invalid_message` and is not relayed. The twin:
/// a frame of 64 bytes is relayed. A frame that does not decode is `invalid_message` too.
#[tokio::test]
async fn an_awareness_frame_over_awareness_bytes_is_refused() {
    let limits = Limits { yjs: YjsLimits { awareness_bytes: 64, ..YjsLimits::default() }, ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut a = joined(&server, "alice", &document).await;
    let mut b = joined(&server, "alice", &document).await;
    let over = "o".repeat(61);
    assert_eq!(awareness(&[(11, 1, &over)]).len(), 65);
    // Each refusal is the answer of the same turn: it comes before the `pong` of a later `ping`.
    send(&mut a, &document, &[(11, 1, &over)]).await;
    a.send(json!({"t": "ping"})).await;
    let Frame::Binary(refused) = a.next_frame().await else { panic!("the refusal comes before the pong") };
    assert_eq!((code_of(&refused, FrameKind::Error), refused.document), ("invalid_message".to_string(), bits(&document)));
    assert_eq!(a.next_frame().await, Frame::Json(json!({"t": "pong"})));
    a.send_yjs(&frame(FrameKind::Awareness, &document, 0, vec![0xff, 0xff, 0xff])).await;
    a.send(json!({"t": "ping"})).await;
    let Frame::Binary(refused) = a.next_frame().await else { panic!("the refusal comes before the pong") };
    assert_eq!(code_of(&refused, FrameKind::Error), "invalid_message");
    assert_eq!(a.next_frame().await, Frame::Json(json!({"t": "pong"})));
    let fits = "f".repeat(60);
    assert_eq!(awareness(&[(11, 2, &fits)]).len(), 64);
    send(&mut a, &document, &[(11, 2, &fits)]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 2, &fits)]), "the frame over the limit never came");
    probe(&mut a).await;
}

/// The chunk size of the tests with a chunked `state_reply`: the document of `big_document` needs more than one window
/// (8 chunks).
const SMALL_CHUNKS: usize = 1_024;

/// The batch window of the tests that commit updates.
const WINDOW: Duration = Duration::from_millis(20);

/// Puts 20,000 characters into the document of the row `name` as the server (Yjs client 7, from clock 0).
fn big_document(server: &TestServer, name: &str) {
    let batch = AppendBatch {
        document: DocumentId::from(document_of(name)),
        data: item(7, 0, &"q".repeat(20_000)),
        source: BatchSource::Server { notify_from: None },
        expect_seq: None,
        version: None,
        database_id: None,
    };
    server.database.yjs_append(vec![batch]).unwrap()[0].outcome.as_ref().unwrap();
}

/// A Yjs v1 update of `client`: `text` (ASCII) at the start of the root text `t`, at `clock`, with no origin.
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

/// A chunked `state_reply` that a client reads: its transfer, its count and the chunks read so far.
struct Reply {
    transfer: u32,
    count: u32,
    read: u32,
}

/// Sends a `state_request` and reads the first window of its chunked `state_reply` (no `chunk_ack` yet).
async fn first_window(client: &mut Client, document: &str) -> Reply {
    client.send_yjs(&frame(FrameKind::StateRequest, document, 0, vec![0])).await;
    let mut reply = Reply { transfer: 0, count: u32::MAX, read: 0 };
    while reply.read < 8 && reply.read < reply.count {
        let chunk = client.next_binary().await;
        assert_eq!(chunk.kind, FrameKind::Chunk, "{chunk:?}");
        let (header, _) = ChunkHeader::read(&chunk.payload).unwrap();
        assert_eq!((header.inner, header.index), (FrameKind::StateReply, reply.read));
        (reply.transfer, reply.count) = (header.transfer, header.count);
        reply.read += 1;
    }
    assert!(reply.count > 8, "the reply needs more than one window: {}", reply.count);
    reply
}

/// Acknowledges the chunks of `reply` and reads the rest of them, up to the last `chunk_ack`.
async fn rest_of_reply(client: &mut Client, document: &str, mut reply: Reply) {
    loop {
        let ack = chunk_ack_payload(reply.transfer, reply.read - 1).to_vec();
        client.send_yjs(&frame(FrameKind::ChunkAck, document, 0, ack)).await;
        if reply.read == reply.count {
            return;
        }
        for _ in 0..8 {
            if reply.read == reply.count {
                break;
            }
            let chunk = client.next_binary().await;
            assert_eq!(chunk.kind, FrameKind::Chunk, "{chunk:?}");
            reply.read += 1;
        }
    }
}

/// Opens `document` for a new connection of alice and reads its whole chunked `state_reply`.
async fn joined_chunked(server: &TestServer, document: &str) -> Client {
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let reply = first_window(&mut client, document).await;
    rest_of_reply(&mut client, document, reply).await;
    probe(&mut client).await;
    client
}

/// Ruling 49: the awareness frames that come while the `state_reply` of a connection goes as chunks merge into the
/// newest entry of each client id, and go after the reply as one update. The twin: after the reply, each relay goes on
/// its own.
#[tokio::test]
async fn held_awareness_merges_to_the_newest_entry() {
    let limits = Limits { yjs: YjsLimits { chunk_bytes: SMALL_CHUNKS, ..YjsLimits::default() }, ..Limits::default() };
    let server = start_with_config(SCHEMA, HubConfig { limits, ..HubConfig::default() }).await;
    insert(&server, "docs", &["d1"], "alice");
    big_document(&server, "d1");
    let document = document_of("d1");
    let mut a = joined_chunked(&server, &document).await;
    let mut c = Client::connect(server.port, &test_id("alice")).await;
    let reply = first_window(&mut c, &document).await;
    for clock in 1..=10u64 {
        send(&mut a, &document, &[(11, clock, &format!(r#"{{"n":{clock}}}"#))]).await;
    }
    send(&mut a, &document, &[(12, 1, "{}")]).await;
    server.hub.rooms().until("c holds the 11 relays", |rooms| rooms.held_frames() >= 11).await;
    rest_of_reply(&mut c, &document, reply).await;
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 10, r#"{"n":10}"#), (12, 1, "{}")]), "one merged update");
    send(&mut a, &document, &[(11, 11, "{}")]).await;
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 11, "{}")]));
}

/// Ruling 49 with ruling 44: the `update` frames that come while the `state_reply` of a connection goes as chunks count
/// against its queue bound (`commit_buffer`, 3 here). Over it the connection closes with `fell_behind` (1013). The
/// twin: a connection that holds 3 gets its reply and then the 3 updates in order.
#[tokio::test]
async fn held_updates_over_the_queue_bound_close_with_fell_behind() {
    let clock = TestClock::at(1_800_000_000_000);
    let yjs = YjsLimits { chunk_bytes: SMALL_CHUNKS, batch_window: WINDOW, ..YjsLimits::default() };
    let limits = Limits { commit_buffer: 3, yjs, ..Limits::default() };
    let server = start_with_config_and_clock(SCHEMA, HubConfig { limits, ..HubConfig::default() }, clock.clone()).await;
    insert(&server, "docs", &["d1"], "alice");
    big_document(&server, "d1");
    let document = document_of("d1");
    let mut a = joined_chunked(&server, &document).await;
    let mut c = Client::connect(server.port, &test_id("alice")).await;
    let _c_reply = first_window(&mut c, &document).await;
    let mut d = Client::connect(server.port, &test_id("alice")).await;
    let mut d_reply = Some(first_window(&mut d, &document).await);
    let mut seqs = Vec::new();
    for counter in 1..=4u64 {
        a.send_yjs(&frame(FrameKind::Update, &document, counter, item(50, counter - 1, "x"))).await;
        // A `chunk_ack` of the same document waits for the end of the apply; with no transfer it is `transfer_order`.
        a.send_yjs(&frame(FrameKind::ChunkAck, &document, 0, chunk_ack_payload(0, 0).to_vec())).await;
        assert_eq!(code_of(&a.next_binary().await, FrameKind::Error), "transfer_order");
        clock.advance(WINDOW);
        let ack = a.next_binary().await;
        assert_eq!((ack.kind, ack.seq), (FrameKind::Ack, counter), "{ack:?}");
        seqs.push(read_ack(&ack.payload).unwrap());
        if counter == 3 {
            server.hub.rooms().until("c and d hold 3 updates each", |rooms| rooms.held_frames() >= 6).await;
            // At the bound c stays open.
            probe(&mut c).await;
            rest_of_reply(&mut d, &document, d_reply.take().unwrap()).await;
            for seq in &seqs {
                let update = d.next_binary().await;
                assert_eq!((update.kind, update.seq), (FrameKind::Update, *seq), "{update:?}");
            }
            probe(&mut d).await;
        }
    }
    server.hub.rooms().until("c holds a fourth update", |rooms| rooms.held_frames() >= 7).await;
    assert_eq!(c.close_before_pong().await, Some(1013), "c fell behind");
    let update = d.next_binary().await;
    assert_eq!((update.kind, update.seq), (FrameKind::Update, seqs[3]), "d gets the fourth at once");
}
