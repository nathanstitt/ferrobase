//! The binary Yjs frame (spec 2d sections 12.1 and 12.2), the chunked transfer (12.4), the `share` field of `hello`
//! (7.1) and the Yjs keys of `ready.limits` (plan 2d-3 Task 8, X1 to X10). The clock of a transfer is a test duration:
//! no test waits on time.
use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use ferrobase_data::RowId;
use ferrobase_sync::{
    chunks::{ChunkError, ChunkSender, Reassembly, ReassemblyBudget},
    limits::{HubConfig, Limits, YjsLimits},
    test_support::{Client, TestAuthenticator, start, start_with_config, test_id},
    yjs_wire::{
        CHUNK_HEADER_BYTES, ChunkHeader, FrameKind, HEADER_BYTES, WireError, YjsFrame, ack_payload, chunk_ack_payload, decode_frame,
        encode_frame, error_payload, read_ack, read_chunk_ack, read_state_reply, state_reply_payload, ulid_bytes, ulid_text,
    },
};
use serde_json::json;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

const ALL_KINDS: [(FrameKind, u8); 9] = [
    (FrameKind::Update, 1),
    (FrameKind::StateRequest, 2),
    (FrameKind::StateReply, 3),
    (FrameKind::Awareness, 4),
    (FrameKind::Chunk, 5),
    (FrameKind::Ack, 6),
    (FrameKind::ChunkAck, 7),
    (FrameKind::Error, 8),
    (FrameKind::Close, 9),
];

/// The document id 01 02 … 10.
fn document() -> [u8; 16] {
    std::array::from_fn(|n| u8::try_from(n + 1).unwrap())
}

/// Chunks of 4 bytes, transfers of at most 100 bytes, a budget of 100 bytes and an idle time of 30 s.
fn small_limits() -> YjsLimits {
    YjsLimits {
        chunk_bytes: 4,
        max_transfer_bytes: 100,
        reassembly_bytes: 100,
        transfer_idle: Duration::from_secs(30),
        ..YjsLimits::default()
    }
}

/// One chunk of a test: its header and its data.
type Chunk<'a> = (ChunkHeader, &'a [u8]);

fn header(transfer: u32, index: u32, count: u32, total_bytes: u64) -> ChunkHeader {
    ChunkHeader { inner: FrameKind::Update, transfer, index, count, total_bytes }
}

fn budget(limits: &YjsLimits) -> Arc<ReassemblyBudget> {
    Arc::new(ReassemblyBudget::new(limits.reassembly_bytes))
}

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// X1: the bytes of a frame of each kind, of a chunk header and of each fixed payload, and the ULID bits.
#[test]
fn the_frame_layout() {
    for (kind, byte) in ALL_KINDS {
        assert_eq!((kind.byte(), FrameKind::from_byte(byte)), (byte, Some(kind)), "{kind:?}");
        let frame = YjsFrame { kind, document: document(), seq: 0x0102_0304_0506_0708, payload: Bytes::from_static(&[0xAA, 0xBB]) };
        let mut expected = vec![byte];
        expected.extend(1..=16_u8);
        expected.extend(1..=8_u8);
        expected.extend([0xAA, 0xBB]);
        assert_eq!(encode_frame(&frame), expected, "{kind:?}");
        assert_eq!(decode_frame(&Bytes::from(expected)), Ok(frame), "{kind:?}");
    }
    assert_eq!(HEADER_BYTES, 25);
    assert_eq!(CHUNK_HEADER_BYTES, 21);

    let chunk = ChunkHeader { inner: FrameKind::StateReply, transfer: 0x0A0B_0C0D, index: 2, count: 3, total_bytes: 0x0102_0304_0506 };
    let payload = chunk.write(&[0xEE]);
    assert_eq!(payload, [3, 0x0A, 0x0B, 0x0C, 0x0D, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0xEE],);
    assert_eq!(ChunkHeader::read(&payload), Ok((chunk, &[0xEE][..])));

    let reply = state_reply_payload(true, &[7, 8], &[9]);
    assert_eq!(reply, [1, 0, 0, 0, 2, 7, 8, 9]);
    let parts = read_state_reply(&reply).unwrap();
    assert_eq!((parts.read_only, parts.state_vector, parts.diff), (true, &[7_u8, 8][..], &[9_u8][..]));
    assert_eq!(state_reply_payload(false, &[], &[]), [0, 0, 0, 0, 0]);

    assert_eq!(ack_payload(0x0102_0304_0506_0708), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(read_ack(&[1, 2, 3, 4, 5, 6, 7, 8]), Ok(0x0102_0304_0506_0708));
    assert_eq!(chunk_ack_payload(0x0102_0304, 0x0506_0708), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(read_chunk_ack(&[1, 2, 3, 4, 5, 6, 7, 8]), Ok((0x0102_0304, 0x0506_0708)));
    let error: serde_json::Value = serde_json::from_slice(&error_payload("transfer_order", "a \"chunk\"")).unwrap();
    assert_eq!(error, json!({"code": "transfer_order", "message": "a \"chunk\""}));

    // The 128 bits of a ULID: 26 characters of 5 bits, the first of 3.
    for (text, bytes) in [
        ("00000000000000000000000000", [0_u8; 16]),
        ("7ZZZZZZZZZZZZZZZZZZZZZZZZZ", [0xFF; 16]),
        ("0000000000000000000000000Z", std::array::from_fn(|n| if n == 15 { 0x1F } else { 0 })),
        ("00000000000000000000000010", std::array::from_fn(|n| if n == 15 { 0x20 } else { 0 })),
        ("40000000000000000000000000", std::array::from_fn(|n| if n == 0 { 0x80 } else { 0 })),
    ] {
        assert_eq!(ulid_bytes(&RowId::from(text)), Some(bytes), "{text}");
        assert_eq!(ulid_text(bytes), RowId::from(text), "{text}");
    }
    let id = ferrobase_data::new_ulid(1_765_065_600_000, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let bits = ulid_bytes(&RowId::from(id.as_str())).unwrap();
    assert_eq!(ulid_text(bits).as_str(), id, "a new ULID goes and comes back");
    for text in ["", "8ZZZZZZZZZZZZZZZZZZZZZZZZZ", "0000000000000000000000000I", "0000000000000000000000000a", "000"] {
        assert_eq!(ulid_bytes(&RowId::from(text)), None, "{text:?} is not a ULID");
    }
}

/// Ruling 84: the payload of a decoded frame is a slice of the frame's bytes, not a copy, so that the members of a room
/// share one large update.
#[test]
fn a_decoded_payload_shares_the_bytes_of_the_frame() {
    let frame = YjsFrame { kind: FrameKind::Update, document: document(), seq: 1, payload: Bytes::from_static(&[1, 2, 3]) };
    let bytes = Bytes::from(encode_frame(&frame));
    let decoded = decode_frame(&bytes).unwrap();
    assert_eq!(decoded.payload.as_ptr(), bytes[HEADER_BYTES..].as_ptr());
}

/// X2: a frame of fewer than 25 bytes, a kind that no kind has, a short chunk header, an inner kind that is not
/// `update` or `state_reply`, and a fixed payload of the wrong length are each refused; each has a twin that passes.
#[test]
fn a_short_frame_or_unknown_kind_is_refused() {
    let mut frame = vec![1_u8];
    frame.extend([0; 24]);
    let whole = |bytes: &[u8]| decode_frame(&Bytes::copy_from_slice(bytes));
    assert_eq!(whole(&frame).map(|frame| frame.payload.len()), Ok(0), "25 bytes are a frame with no payload");
    assert_eq!(whole(&frame[..24]), Err(WireError::Short(24)));
    assert_eq!(whole(&[]), Err(WireError::Short(0)));
    for kind in [0_u8, 10, 0xFF] {
        frame[0] = kind;
        assert_eq!(whole(&frame), Err(WireError::UnknownKind(kind)), "kind {kind}");
        assert_eq!(FrameKind::from_byte(kind), None);
    }
    assert_eq!(WireError::Short(3).code(), "invalid_message");

    let good = header(1, 0, 1, 1).write(&[5]);
    assert!(ChunkHeader::read(&good).is_ok(), "the twin");
    assert_eq!(ChunkHeader::read(&good[..20]), Err(WireError::ShortChunk(20)));
    assert_eq!(ChunkHeader::read(&[]), Err(WireError::ShortChunk(0)), "an empty chunk payload has no inner kind to read");
    let reply = ChunkHeader { inner: FrameKind::StateReply, ..header(1, 0, 1, 1) }.write(&[5]);
    assert!(ChunkHeader::read(&reply).is_ok(), "a state reply in chunks");
    for inner in [0_u8, 2, 4, 5, 6, 7, 8, 9, 10] {
        let mut bad = good.clone();
        bad[0] = inner;
        assert!(ChunkHeader::read(&bad).is_err(), "inner kind {inner}");
    }

    assert!(read_state_reply(&[0, 0, 0, 0, 0]).is_ok(), "the twin: an empty state reply");
    for bad in [&[0_u8, 0, 0, 0][..], &[0, 0, 0, 0, 3, 1, 2], &[2, 0, 0, 0, 0], &[0x81, 0, 0, 0, 0]] {
        assert!(read_state_reply(bad).is_err(), "{bad:?}");
    }
    assert!(read_ack(&[0; 7]).is_err());
    assert!(read_ack(&[0; 9]).is_err());
    assert!(read_chunk_ack(&[0; 7]).is_err());
    assert!(read_chunk_ack(&[0; 9]).is_err());
}

/// Sends `payload` through a sender and a receiver with no loss: each chunk goes as a frame, and each is acknowledged.
fn round_trip(payload: &[u8], limits: &YjsLimits) -> Vec<u8> {
    let budget = budget(limits);
    let mut sender = ChunkSender::new(FrameKind::Update, document(), 5, 77, Bytes::copy_from_slice(payload), limits).unwrap();
    let mut reassembly: Option<Reassembly> = None;
    loop {
        let frame = sender.next_frame().expect("a chunk before the end");
        let bytes = Bytes::from(encode_frame(&frame));
        let frame = decode_frame(&bytes).unwrap();
        assert_eq!((frame.kind, frame.document, frame.seq), (FrameKind::Chunk, document(), 5));
        let (header, data) = ChunkHeader::read(&frame.payload).unwrap();
        assert!(data.len() <= limits.chunk_bytes, "a chunk holds at most chunk_bytes");
        let transfer = match reassembly.as_mut() {
            Some(transfer) => transfer,
            None => reassembly.insert(Reassembly::start(&header, limits, &budget, at(0)).unwrap()),
        };
        let done = transfer.push(&header, data, at(1)).unwrap();
        sender.ack(header.transfer, header.index).unwrap();
        if let Some(whole) = done {
            assert!(sender.is_done(), "the sender is done when the last chunk is acknowledged");
            assert_eq!(sender.next_frame(), None);
            return whole;
        }
    }
}

/// X3: a payload in chunks of 4 bytes comes back whole; so do a payload of exactly 4 chunks and one of a single chunk.
#[test]
fn a_chunked_transfer_reassembles() {
    let limits = small_limits();
    for length in [1_usize, 4, 5, 16, 17, 100] {
        let payload: Vec<u8> = (0..length).map(|n| u8::try_from(n % 251).unwrap()).collect();
        assert_eq!(round_trip(&payload, &limits), payload, "{length} bytes");
    }
    // By hand: three chunks of 4, 4 and 2 bytes, with the budget held during the transfer and freed after it.
    let budget = budget(&limits);
    let mut transfer = Reassembly::start(&header(9, 0, 3, 10), &limits, &budget, at(0)).unwrap();
    assert_eq!(budget.used(), 10);
    assert_eq!(transfer.push(&header(9, 0, 3, 10), b"abcd", at(0)), Ok(None));
    assert_eq!(transfer.push(&header(9, 1, 3, 10), b"efgh", at(0)), Ok(None));
    assert_eq!(transfer.push(&header(9, 2, 3, 10), b"ij", at(0)), Ok(Some(b"abcdefghij".to_vec())));
    drop(transfer);
    assert_eq!(budget.used(), 0);
}

/// Re-review 3 M2: the bytes that did not come yet leave out the room that the buffer already holds. The buffer grows by
/// doubling to the total (4, 8, 16, 32, 64, 100 bytes): after 17 chunks of 4 bytes it holds the whole total.
#[test]
fn the_remaining_bytes_count_the_capacity_of_the_buffer() {
    let limits = small_limits();
    let budget = budget(&limits);
    let mut transfer = Reassembly::start(&header(1, 0, 25, 100), &limits, &budget, at(0)).unwrap();
    assert_eq!(transfer.remaining(), 100);
    let mut remaining = Vec::new();
    for index in 0..17 {
        assert_eq!(transfer.push(&header(1, index, 25, 100), b"abcd", at(0)), Ok(None));
        remaining.push(transfer.remaining());
    }
    assert_eq!(&remaining[..4], [96, 92, 84, 84], "the capacity of 4, 8, 16 and 16 bytes");
    assert_eq!(remaining[16], 0, "68 bytes came, and the buffer holds 100");
}

/// X4: `total_bytes` over `yjs.maxTransferBytes` is `transfer_too_large`; exactly the limit starts. A refused start holds
/// none of the budget.
#[test]
fn over_max_transfer_is_too_large() {
    let limits = YjsLimits { chunk_bytes: 50, ..small_limits() };
    let budget = budget(&limits);
    let refused = Reassembly::start(&header(1, 0, 3, 101), &limits, &budget, at(0)).map(|_| ());
    assert_eq!(refused, Err(ChunkError::TooLarge));
    assert_eq!(ChunkError::TooLarge.code(), "transfer_too_large");
    assert_eq!(budget.used(), 0);
    let twin = Reassembly::start(&header(1, 0, 2, 100), &limits, &budget, at(0)).unwrap();
    assert_eq!(budget.used(), 100, "the twin at exactly the limit");
    drop(twin);
    let big = ChunkSender::new(FrameKind::Update, document(), 1, 1, Bytes::from(vec![0; 10]), &YjsLimits { chunk_bytes: 1, ..limits });
    assert!(big.is_ok(), "a sender splits any payload that its count can hold");
}

/// X5: a first chunk that is not index 0, has a count of 0 or carries a kind that is not chunked, a chunk out of order, a
/// changed header, data of 0 bytes or over `chunk_bytes`, data past `total_bytes`, a short last chunk, a chunk after a
/// refused one and a chunk after the last are each `transfer_order`.
#[test]
fn out_of_order_or_changed_header_is_order() {
    let limits = small_limits();
    let budget = budget(&limits);
    assert_eq!(ChunkError::Order.code(), "transfer_order");
    let awareness = ChunkHeader { inner: FrameKind::Awareness, ..header(1, 0, 1, 1) };
    for first in [header(1, 1, 3, 10), header(1, 0, 0, 10), header(1, 0, 0, 0), header(1, 0, 11, 10), header(1, 0, 2, 10), awareness] {
        assert_eq!(Reassembly::start(&first, &limits, &budget, at(0)).map(|_| ()), Err(ChunkError::Order), "{first:?}");
        assert_eq!(budget.used(), 0, "a refused start holds no budget");
    }
    // Each case: the chunks that go in well, then the one that is refused.
    let changed_inner = ChunkHeader { inner: FrameKind::StateReply, ..header(1, 1, 3, 10) };
    let cases: [(&str, Vec<Chunk<'_>>, ChunkHeader, &[u8]); 11] = [
        ("an index that skips", vec![(header(1, 0, 3, 10), b"abcd")], header(1, 2, 3, 10), b"ijkl"),
        ("the same index again", vec![(header(1, 0, 3, 10), b"abcd")], header(1, 0, 3, 10), b"abcd"),
        ("a changed count", vec![(header(1, 0, 3, 10), b"abcd")], header(1, 1, 4, 10), b"efgh"),
        ("a changed total", vec![(header(1, 0, 3, 10), b"abcd")], header(1, 1, 3, 11), b"efgh"),
        ("a changed transfer", vec![(header(1, 0, 3, 10), b"abcd")], header(2, 1, 3, 10), b"efgh"),
        ("a changed inner kind", vec![(header(1, 0, 3, 10), b"abcd")], changed_inner, b"efgh"),
        ("no data", vec![(header(1, 0, 3, 10), b"abcd")], header(1, 1, 3, 10), b""),
        ("too much data", vec![(header(1, 0, 3, 10), b"abcd")], header(1, 1, 3, 10), b"efghi"),
        ("a short last chunk", vec![(header(1, 0, 3, 10), b"abcd"), (header(1, 1, 3, 10), b"ef")], header(1, 2, 3, 10), b"gh"),
        ("data past the total", vec![(header(1, 0, 3, 6), b"abcd"), (header(1, 1, 3, 6), b"e")], header(1, 2, 3, 6), b"fg"),
        ("data past the total before the last chunk", vec![(header(1, 0, 3, 6), b"abcd")], header(1, 1, 3, 6), b"efg"),
    ];
    for (name, good, bad, data) in cases {
        let mut transfer = Reassembly::start(&good[0].0, &limits, &budget, at(0)).unwrap();
        for (header, data) in &good {
            assert_eq!(transfer.push(header, data, at(0)), Ok(None), "{name}: the chunks before");
        }
        assert_eq!(transfer.push(&bad, data, at(0)), Err(ChunkError::Order), "{name}");
    }
    // A refused chunk ends the transfer: the chunk that would have been the right next one is refused after it.
    let mut transfer = Reassembly::start(&header(1, 0, 3, 10), &limits, &budget, at(0)).unwrap();
    assert_eq!(transfer.push(&header(1, 0, 3, 10), b"abcd", at(0)), Ok(None));
    assert_eq!(transfer.push(&header(1, 2, 3, 10), b"ijkl", at(0)), Err(ChunkError::Order), "an index that skips");
    assert_eq!(transfer.push(&header(1, 1, 3, 10), b"efgh", at(0)), Err(ChunkError::Order), "the next chunk after a refusal");
    // A chunk after the last; the twin of each case above is the transfer of X3.
    let mut transfer = Reassembly::start(&header(1, 0, 1, 2), &limits, &budget, at(0)).unwrap();
    assert_eq!(transfer.push(&header(1, 0, 1, 2), b"ab", at(0)), Ok(Some(b"ab".to_vec())));
    assert_eq!(transfer.push(&header(1, 1, 1, 2), b"cd", at(0)), Err(ChunkError::Order));
    assert_eq!(transfer.push(&header(1, 0, 1, 2), b"ab", at(0)), Err(ChunkError::Order));
}

/// X6: two transfers fill the budget of the hub, so a third is `server_busy`; after one is dropped, the third starts.
#[test]
fn the_budget_is_shared_and_freed() {
    let limits = YjsLimits { chunk_bytes: 50, ..small_limits() };
    let budget = budget(&limits);
    let first = Reassembly::start(&header(1, 0, 2, 60), &limits, &budget, at(0)).unwrap();
    let second = Reassembly::start(&header(2, 0, 1, 40), &limits, &budget, at(0)).unwrap();
    assert_eq!((budget.used(), budget.limit()), (100, 100));
    let third = Reassembly::start(&header(3, 0, 1, 1), &limits, &budget, at(0)).map(|_| ());
    assert_eq!(third, Err(ChunkError::Busy));
    assert_eq!(ChunkError::Busy.code(), "server_busy");
    assert_eq!(budget.used(), 100, "a busy start takes nothing");
    drop(second);
    assert_eq!(budget.used(), 60);
    let third = Reassembly::start(&header(3, 0, 1, 40), &limits, &budget, at(0)).unwrap();
    assert_eq!(budget.used(), 100, "the third starts in the freed bytes");
    let fourth = Reassembly::start(&header(4, 0, 1, 1), &limits, &budget, at(0)).map(|_| ());
    assert_eq!(fourth, Err(ChunkError::Busy));
    drop((first, third));
    assert_eq!(budget.used(), 0);
    // A transfer that is refused in the middle gives its bytes back when it is dropped.
    let mut failed = Reassembly::start(&header(5, 0, 2, 100), &limits, &budget, at(0)).unwrap();
    assert_eq!(failed.push(&header(5, 1, 2, 100), b"x", at(0)), Err(ChunkError::Order));
    drop(failed);
    assert_eq!(budget.used(), 0);
}

/// X7: a transfer with no chunk for `yjs.transferIdleMs` is stalled; each chunk starts the time again.
#[test]
fn a_stalled_transfer() {
    let limits = small_limits();
    let budget = budget(&limits);
    let mut transfer = Reassembly::start(&header(1, 0, 3, 10), &limits, &budget, at(0)).unwrap();
    assert_eq!(transfer.transfer(), 1);
    assert!(!transfer.stalled(at(29)), "29 s after the start");
    assert!(!transfer.stalled(Duration::from_millis(29_999)));
    assert!(transfer.stalled(at(30)), "30 s after the start");
    assert_eq!(transfer.push(&header(1, 0, 3, 10), b"abcd", at(10)), Ok(None));
    assert!(!transfer.stalled(at(39)), "the chunk at 10 s starts the time again");
    assert!(transfer.stalled(at(40)));
    assert!(!transfer.stalled(at(5)), "a time before the last chunk is not stalled");
}

/// X8: the sender keeps at most `yjs.chunkWindow` chunks with no `chunk_ack`. An ack of a chunk that was not sent, or of
/// another transfer, is `transfer_order`.
#[test]
fn the_sender_keeps_at_most_the_window() {
    let limits = YjsLimits { chunk_window: 3, ..small_limits() };
    let payload: Vec<u8> = (0..38_u8).collect();
    let mut sender = ChunkSender::new(FrameKind::StateReply, document(), 9, 4, Bytes::from(payload.clone()), &limits).unwrap();
    assert_eq!((sender.count(), sender.transfer()), (10, 4));
    let mut data = Vec::new();
    let mut take = |sender: &mut ChunkSender| {
        let frame = sender.next_frame().expect("a chunk in the window");
        let (header, chunk) = ChunkHeader::read(&frame.payload).unwrap();
        assert_eq!((header.inner, header.transfer, header.count, header.total_bytes), (FrameKind::StateReply, 4, 10, 38));
        data.extend_from_slice(chunk);
        header.index
    };
    assert_eq!([take(&mut sender), take(&mut sender), take(&mut sender)], [0, 1, 2]);
    assert_eq!(sender.next_frame(), None, "the window is full");
    assert_eq!(sender.in_flight(), 3);
    assert_eq!(sender.ack(4, 3), Err(ChunkError::Order), "chunk 3 was not sent");
    assert_eq!(sender.ack(5, 0), Err(ChunkError::Order), "another transfer");
    assert_eq!(sender.ack(4, 0), Ok(()));
    assert_eq!(sender.in_flight(), 2);
    assert_eq!(take(&mut sender), 3);
    assert_eq!(sender.next_frame(), None);
    assert_eq!(sender.ack(4, 3), Ok(()), "an ack of the highest chunk acknowledges each before it");
    assert_eq!(sender.ack(4, 1), Ok(()), "an old ack changes nothing");
    assert_eq!(sender.in_flight(), 0);
    while !sender.is_done() {
        let index = take(&mut sender);
        if sender.in_flight() == 3 || index == 9 {
            sender.ack(4, index).unwrap();
        }
    }
    assert_eq!(data, payload, "the chunks hold the payload in order");
    assert_eq!(sender.next_frame(), None);
    for (inner, payload) in [(FrameKind::Awareness, vec![1]), (FrameKind::Update, Vec::new())] {
        assert!(ChunkSender::new(inner, document(), 1, 1, Bytes::from(payload), &limits).is_err(), "{inner:?}");
    }
}

/// X9: a `hello` has exactly one of `token` and `share`. Both or neither is `invalid_message`, and the socket stays open
/// (the twin: a `hello` with the token on the same socket). A `share` hello to a hub with no share verifier gets
/// `invalid_token` and the close 4002 (Task 13; `yjs_share` has the hub with a verifier).
#[tokio::test]
async fn hello_needs_exactly_one_of_token_and_share() {
    let server = start(SCHEMA).await;
    let token = TestAuthenticator::token(&test_id("alice"));
    for hello in [
        json!({"t": "hello", "protocol": 9, "token": token, "share": "s1"}),
        json!({"t": "hello", "protocol": 9}),
        json!({"t": "hello", "protocol": 9, "share": null}),
    ] {
        let mut client = Client::connect_raw(server.port).await;
        client.send(hello.clone()).await;
        let answer = client.next().await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{hello}: {answer}");
        client.send(json!({"t": "hello", "protocol": 9, "token": token})).await;
        assert_eq!(client.next().await["t"], "ready", "the twin on the same socket after {hello}");
    }
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 9, "share": "s1"})).await;
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_token")), "{answer}");
    assert_eq!(client.close_code().await, Some(4002));
}

/// X10: `ready.limits` has the seven Yjs keys, with the defaults of spec 19 and with the values of the hub.
#[tokio::test]
async fn ready_limits_have_the_yjs_keys() {
    let server = start(SCHEMA).await;
    let (_client, ready) = Client::connect_with_token(server.port, &TestAuthenticator::token(&test_id("alice"))).await;
    let limits = &ready["limits"];
    let yjs = |limits: &serde_json::Value| {
        ["maxDocuments", "maxUpdateBytes", "chunkBytes", "chunkWindow", "maxTransferBytes", "yjsRatePerSecond", "yjsRateBurst"]
            .map(|key| limits[key].clone())
    };
    assert_eq!(yjs(limits), [32, 262_144, 262_144, 8, 67_108_864, 100, 400].map(serde_json::Value::from), "{ready}");

    let set = YjsLimits {
        max_documents_per_connection: 3,
        max_update_bytes: 1_000,
        chunk_bytes: 2_000,
        chunk_window: 4,
        max_transfer_bytes: 5_000,
        rate_per_second: 6,
        rate_burst: 7,
        ..YjsLimits::default()
    };
    let config = HubConfig { limits: Limits { yjs: set, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(SCHEMA, config).await;
    let (_client, ready) = Client::connect_with_token(server.port, &TestAuthenticator::token(&test_id("alice"))).await;
    assert_eq!(yjs(&ready["limits"]), [3, 1_000, 2_000, 4, 5_000, 6, 7].map(serde_json::Value::from), "{ready}");
}
