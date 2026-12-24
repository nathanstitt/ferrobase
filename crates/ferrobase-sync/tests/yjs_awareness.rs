//! Yjs awareness (plan 2d-3 Task 11; spec 2d section 12.5): the relay to the other connections of the room, the
//! synthetic leave, the ids of another connection, the rate, the snapshot of a new connection, a read-only sender, the
//! bound of the entries, the wait bound of an open (Task 9 N2), the actor check (ruling 42) and `yjs.awarenessBytes`.
//!
//! A frame of a room goes through the room's queue of the connection, which the connection reads after its socket: a
//! `ping` does not prove that no relay came. A test proves that a relay did not come with a later relay that must come:
//! the queue keeps the order, so the later relay is the next frame. The awareness rate runs on a `TestClock`.
use std::{collections::BTreeMap, time::Duration};

use bytes::Bytes;
use ferrobase_data::yjs::DocumentId;
use ferrobase_sync::{
    limits::{HubConfig, Limits, YjsLimits},
    test_support::{Client, Frame, TestClock, TestServer, start, start_with_config, start_with_config_and_clock, test_id},
    yjs_wire::{FrameKind, YjsFrame, read_state_reply, ulid_bytes},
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

/// A1: an awareness update goes to the other connections of the room, not back to its sender.
#[tokio::test]
async fn awareness_goes_to_the_others() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let mut a = joined(&server, "alice", &document).await;
    let mut b = joined(&server, "alice", &document).await;
    let mut c = joined(&server, "alice", &document).await;
    send(&mut a, &document, &[(11, 1, r#"{"cursor":1}"#)]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 1, r#"{"cursor":1}"#)]));
    assert_eq!(relayed(&mut c, &document).await, expected(&[(11, 1, r#"{"cursor":1}"#)]));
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
    send(&mut a, &document, &[(11, 1, "{}"), (12, 3, "{}")]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 1, "{}"), (12, 3, "{}")]));
    send(&mut b, &document, &[(20, 1, r#"{"b":1}"#)]).await;
    assert_eq!(relayed(&mut a, &document).await, expected(&[(20, 1, r#"{"b":1}"#)]));
    drop(a);
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 2, "null"), (12, 4, "null")]), "one leave with both ids");
    assert_eq!(server.hub.rooms().room(&room).unwrap().awareness_entries(), 1);
    // A later connection of the same user: its snapshot holds the state of b only.
    let mut c = Client::connect(server.port, &test_id("alice")).await;
    open(&mut c, &document).await;
    assert_eq!(relayed(&mut c, &document).await, expected(&[(20, 1, r#"{"b":1}"#)]));
    probe(&mut c).await;
    // A `close` is a leave too.
    b.send_yjs(&frame(FrameKind::Close, &document, 0, Vec::new())).await;
    assert_eq!(relayed(&mut c, &document).await, expected(&[(20, 2, "null")]));
    assert_eq!(server.hub.rooms().room(&room).unwrap().awareness_entries(), 0);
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
/// each leave the room holds 1 entry, and the snapshot of each new connection holds the live state only.
#[tokio::test]
async fn left_entries_do_not_accumulate() {
    let server = start(SCHEMA).await;
    insert(&server, "docs", &["d1"], "alice");
    let document = document_of("d1");
    let room = DocumentId::from(document.as_str());
    let mut live = joined(&server, "alice", &document).await;
    send(&mut live, &document, &[(1, 1, r#"{"live":1}"#)]).await;
    probe(&mut live).await;
    for n in 0..1_000u64 {
        let mut client = joined(&server, "alice", &document).await;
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
    send(&mut a, &document, &[(11, 1, &over)]).await;
    let refused = a.next_binary().await;
    assert_eq!((code_of(&refused, FrameKind::Error), refused.document), ("invalid_message".to_string(), bits(&document)));
    a.send_yjs(&frame(FrameKind::Awareness, &document, 0, vec![0xff, 0xff, 0xff])).await;
    assert_eq!(code_of(&a.next_binary().await, FrameKind::Error), "invalid_message");
    let fits = "f".repeat(60);
    assert_eq!(awareness(&[(11, 2, &fits)]).len(), 64);
    send(&mut a, &document, &[(11, 2, &fits)]).await;
    assert_eq!(relayed(&mut b, &document).await, expected(&[(11, 2, &fits)]), "the frame over the limit never came");
    probe(&mut a).await;
}
