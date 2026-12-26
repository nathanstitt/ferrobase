//! The binary Yjs frames of one connection (spec 2d sections 12.1 to 12.4, 12.6): their bucket, the documents that the
//! connection has open, its inbound transfers and the senders of its chunked `state_reply` and `update` frames.
//!
//! - Each binary frame after `hello` takes one token of the binary bucket (`yjs.ratePerSecond`, `yjs.rateBurst`, on the
//!   hub's clock), which is not the bucket of the text frames. Over it, an `awareness` frame is dropped, and each other
//!   frame gets `error` `rate_limited` with its `seq`.
//! - A frame that does not decode, a kind that a client does not send, and a frame for a document that the connection
//!   has not opened (other than `state_request`) are a JSON `error` `invalid_message`, which names the document as
//!   `y:<ULID>`; for a share connection a frame for a document that it has not opened is a binary `error` `not_allowed`
//!   with its seq (ruling 54). The socket stays open.
//! - `state_request` opens the room ([`super::Rooms::open`]); `close` leaves it.
//! - A `chunk` of an inbound transfer is checked and reassembled (`chunks::Reassembly`). One connection holds at most
//!   `yjs.maxTransferBytes` of the hub's reassembly budget at a time (ruling 41): a start over it is `server_busy`. A
//!   second transfer of the same document, and a client chunk of a `state_reply`, are refused.
//! - A `state_reply` over `yjs.chunkBytes` goes as chunks, at most `yjs.chunkWindow` with no `chunk_ack`. A connection
//!   that acknowledges none for `yjs.transferIdleMs` leaves the room with `closed` `slow_client`.
//! - A connection has two byte budgets (ruling 85, [`super::ByteBound`]). A room frame past the frame budget closes the
//!   connection with `fell_behind`. A chunked transfer that does not fit in the transfer budget waits, in order: for a
//!   `state_reply` the connection leaves the room, and the open runs again; a room `update` stays held. One
//!   `state_reply` is built at a time.
//! - The inbound bound (ruling 87): the client frames that wait for opens and updates, the updates being applied and the
//!   transfers that come in hold at most `yjs.maxTransferBytes` together; a frame past that gets `rate_limited`.
//! - An `awareness` frame (spec 12.5) goes to the room, which sends it to the other connections, at most
//!   `yjs.awarenessPerSecond` for each document in each second of the hub's clock; over it, the newest waits for the end
//!   of the second and the others are dropped with no error. Over the bound of the frames that wait for an open or an
//!   update it is dropped with no error too (Task 9 N2). The snapshot of the room follows the `state_reply`.
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use ferrobase_data::yjs::DocumentId;
use ferrobase_yjs::AwarenessMerge;
use futures_util::{FutureExt as _, future::BoxFuture, stream::FuturesUnordered};
use tokio::sync::mpsc;

use super::{ByteBound, Charge, Joined, OpenRefusal, Reply, RoomConn, RoomFrame, UpdateAnswer, batch::message_of, compact::len_of};
use crate::{
    chunks::{ChunkSender, Reassembly},
    limits::{MAX_FRAME_BYTES, TokenBucket, YjsLimits},
    protocol::ServerMessage,
    server::{CLOSE_TRY_AGAIN, Connection, blocking, error},
    yjs_wire::{
        ChunkHeader, FrameKind, HEADER_BYTES, YjsFrame, chunk_ack_payload, decode_frame, encode_frame, error_payload, read_chunk_ack,
        read_state_reply, ulid_text,
    },
};

/// A chunked frame that the server sends: its sender, and the time of its start or of its last `chunk_ack`.
#[derive(Debug)]
struct Outbound {
    sender: ChunkSender,
    last: Duration,
    /// The payload counts against the transfer budget until the last `chunk_ack` (ruling 85).
    _charge: Charge,
}

/// A transfer that waits for room in the transfer budget (ruling 85), with the bytes that it needs.
enum Deferred {
    /// A `state_request` whose reply did not fit at its last encode. The connection is not in the room.
    Reply { request: YjsFrame, need: u64 },
    /// A large `update` of a room: the first of the held updates of its document, which all wait behind it.
    Update { document: [u8; 16], need: u64 },
}

/// An inbound transfer: the `seq` of the frame that its chunks make, and its reassembly.
#[derive(Debug)]
struct Inbound {
    seq: u64,
    reassembly: Reassembly,
}

/// The Yjs side of one connection.
pub(crate) struct ConnYjs {
    /// The binary bucket.
    bucket: TokenBucket,
    /// The documents that the connection has open, by the 128 bits of their id.
    open: HashMap<[u8; 16], DocumentId>,
    /// The inbound transfers, one for each document at most.
    inbound: HashMap<[u8; 16], Inbound>,
    /// The chunked `state_reply` and `update` frames that the server sends, one for each document at most.
    outbound: HashMap<[u8; 16], Outbound>,
    /// The number of the next outbound transfer.
    next_transfer: u32,
    /// The sender of the frames that the rooms send to this connection (`RoomConn::out`).
    out_tx: mpsc::Sender<RoomFrame>,
    /// Their receiver; the task loop drains it.
    pub(crate) out_rx: mpsc::Receiver<RoomFrame>,
    /// The frame budget (ruling 85): the room frames in `out_rx`, in the hold of a room, in `held` or in `pending`.
    out_bytes: Arc<ByteBound>,
    /// The transfer budget: the payloads of `outbound`, and of a reply that was built and not yet taken.
    transfer_bytes: Arc<ByteBound>,
    /// The binary frames that go out after the text frames of this turn, in order.
    pub(crate) pending: Vec<Bytes>,
    /// The room frames whose bytes are in `pending`: they count until the send ends.
    pub(crate) sending: Vec<RoomFrame>,
    /// The transfers that wait for room in the transfer budget, in order. The frames of a reply wait in `waiting`, as
    /// during an open; those of an `update` wait in `held`.
    deferred: VecDeque<Deferred>,
    /// The `state_request` frames that wait for the open that runs (ruling 85: one reply is built at a time), in order.
    /// Their frames wait in `waiting` too.
    queued: VecDeque<YjsFrame>,
    /// The document of the deferred open that runs again.
    resuming: Option<[u8; 16]>,
    /// The opens that run (spec 12.3): pending work of the connection, polled by its task loop, so that text frames,
    /// commits and the frames of other documents go on during a load.
    pub(crate) opens: FuturesUnordered<BoxFuture<'static, OpenDone>>,
    /// The frames of each document whose open runs, in the order of arrival (at most `RATE_BURST`).
    waiting: HashMap<[u8; 16], VecDeque<YjsFrame>>,
    /// The updates that run (I-4): pending work of the connection, polled by its task loop, so that pings, commits and
    /// the frames of other documents go on while an update waits for the work lock of its room. One runs at a time for
    /// each document.
    pub(crate) updates: FuturesUnordered<BoxFuture<'static, UpdateDone>>,
    /// The bytes of the updates of `updates`.
    applying: u64,
    /// The frames of each document whose update runs, in the order of arrival (at most `RATE_BURST`): the updates of a
    /// document keep their order.
    behind: HashMap<[u8; 16], VecDeque<YjsFrame>>,
    /// The frames of the line that drains now (`Connection::run_waited`) and that did not run yet, in order: they count
    /// against the inbound bound until they run or move to a new line (re-review 3 I1). All are of one document.
    replay: VecDeque<YjsFrame>,
    /// The room frames of each document that came before its `state_reply` went out whole (the open runs, or the reply
    /// goes as chunks): they go after the reply (Task 9 review M2; ruling 49).
    held: HashMap<[u8; 16], Held>,
    /// The bound of the held `update` frames of all documents: the bound of the queue of the rooms (`commit_buffer`).
    /// Over it the connection closes with `fell_behind` (rulings 44, 49).
    held_bound: usize,
    /// The awareness rate of each open document (spec 12.5).
    awareness: HashMap<[u8; 16], AwarenessWindow>,
}

/// The room frames of one document that wait for its `state_reply` (ruling 49).
#[derive(Default)]
struct Held {
    /// The `update` frames with their document sequences, in order. They count against `ConnYjs::held_bound`.
    updates: VecDeque<(u64, RoomFrame)>,
    /// The awareness snapshot and the `awareness` frames, merged into the newest entry of each client id: bounded by
    /// the entries of the room.
    awareness: AwarenessMerge,
    /// The newest `state_reply` of a role change (spec 14.1), with the `refused_read_only` error that comes with it
    /// (ruling 48): they go last, so that the flag of the newest role is the one that the client keeps. A newer role
    /// replaces them: at most two frames.
    role: Vec<RoomFrame>,
    /// The `closed` of a recheck that came while the open runs: the open's answer is this `closed`, not its reply, when
    /// the room no longer has the connection (else it is of an old entry, and is dropped).
    closed: Option<RoomFrame>,
}

/// The awareness frames of one connection for one document in the second that started at `start` (the hub's clock).
#[derive(Debug)]
struct AwarenessWindow {
    start: Duration,
    /// The frames that went to the room in this second.
    count: u32,
    /// The newest frame over `yjs.awarenessPerSecond` in this second: it goes to the room at the end of the second.
    newest: Option<Bytes>,
}

/// The length of the window of the awareness rate (`yjs.awarenessPerSecond`).
const AWARENESS_SECOND: Duration = Duration::from_secs(1);

/// The end of an open: the document, and its `state_reply` with the awareness snapshot, or the refusal.
pub(crate) struct OpenDone {
    document: [u8; 16],
    id: DocumentId,
    /// The `state_request`, to run the open again when its reply does not fit in the transfer budget.
    request: YjsFrame,
    result: Result<Joined, OpenRefusal>,
}

/// The text of a `rate_limited` of the inbound bound.
const INBOUND_FULL: &str = "the bytes of this connection that the server holds are at their bound; send fewer";

/// The bytes of a frame with the payload `payload`.
fn frame_len(payload: &[u8]) -> u64 {
    len_of(payload).saturating_add(HEADER_BYTES as u64)
}

/// The end of an update: its document and counter, and the answer of the room.
pub(crate) struct UpdateDone {
    document: [u8; 16],
    seq: u64,
    /// What it counted against the inbound bound.
    bytes: u64,
    answer: UpdateAnswer,
}

/// The `id` of a JSON `error` that names a document: `y:` and its ULID text (spec 12.1).
fn document_ref(document: [u8; 16]) -> String {
    format!("y:{}", ulid_text(document).as_str())
}

/// The JSON `error` `invalid_message` for a binary frame of `document`.
fn invalid(document: [u8; 16], message: &str) -> ServerMessage {
    error("invalid_message", message, Some(document_ref(document)))
}

/// A frame of the server with a JSON `{code, message}` payload: an `error` or a `closed`.
pub(crate) fn coded(kind: FrameKind, document: [u8; 16], seq: u64, code: &str, message: &str) -> Bytes {
    encode_frame(&YjsFrame { kind, document, seq, payload: Bytes::from(error_payload(code, message)) }).into()
}

/// True for the payload of the `refused_read_only` error of ruling 48, which goes with the `state_reply` before it.
fn is_refused_read_only(payload: &[u8]) -> bool {
    ferrobase_json::from_slice::<serde_json::Value>(payload).is_ok_and(|body| body["code"] == super::access::REFUSED_READ_ONLY)
}

/// True when the held role frame `frame` (a `state_reply` of a role change, or the `refused_read_only` error of ruling
/// 48) agrees with `role`, the read-only flag and the stickiness of the connection in the room now (`None`: the room
/// does not have it).
fn agrees_with(frame: &Bytes, role: Option<(bool, bool)>) -> bool {
    let (Ok(decoded), Some((read_only, sticky))) = (decode_frame(frame), role) else { return false };
    match decoded.kind {
        FrameKind::StateReply => read_state_reply(&decoded.payload).is_ok_and(|reply| reply.read_only == read_only),
        FrameKind::Error => sticky,
        _ => true,
    }
}

/// A transfer is due at this time: stalled (inbound) or with no `chunk_ack` (outbound). `due_ms` (the wake) and
/// `yjs_due` (the action) both use it, so the two never disagree.
fn due_at(last: Duration, idle: Duration) -> Duration {
    last.saturating_add(idle)
}

impl ConnYjs {
    /// The Yjs side of a new connection at `now` on the hub's clock. `queue` bounds the frames that the rooms hold for it.
    pub(crate) fn new(limits: &YjsLimits, now: Duration, queue: usize) -> ConnYjs {
        let (out_tx, out_rx) = mpsc::channel(queue.max(1));
        ConnYjs {
            bucket: TokenBucket::new(limits.rate_per_second, limits.rate_burst, now),
            open: HashMap::new(),
            inbound: HashMap::new(),
            outbound: HashMap::new(),
            next_transfer: 1,
            out_tx,
            out_rx,
            // Two room updates of the largest size, with their headers, and a margin for the small frames held with them.
            out_bytes: ByteBound::new(
                limits.max_transfer_bytes.saturating_add(HEADER_BYTES as u64).saturating_mul(2).saturating_add(MAX_FRAME_BYTES as u64),
            ),
            transfer_bytes: ByteBound::of_transfers(limits.max_state_bytes),
            pending: Vec::new(),
            sending: Vec::new(),
            deferred: VecDeque::new(),
            queued: VecDeque::new(),
            resuming: None,
            opens: FuturesUnordered::new(),
            waiting: HashMap::new(),
            updates: FuturesUnordered::new(),
            applying: 0,
            behind: HashMap::new(),
            replay: VecDeque::new(),
            held: HashMap::new(),
            held_bound: queue.max(1),
            awareness: HashMap::new(),
        }
    }

    /// The queue that a frame of `document` waits in: the open of the document runs, or one of its updates.
    fn line_of(&mut self, document: [u8; 16]) -> Option<&mut VecDeque<YjsFrame>> {
        if self.waiting.contains_key(&document) {
            return self.waiting.get_mut(&document);
        }
        self.behind.get_mut(&document)
    }

    /// The bytes that count against the inbound bound: the client frames that wait in `waiting`, `behind` and `replay`,
    /// the updates being applied, and the transfers that come in.
    fn inbound_bytes(&self) -> u64 {
        // The frames of `replay` came after the ones that it moved to the line of its document (`line_of`), so they
        // follow them there, one time only.
        let replaying = self.replay.front().map(|frame| frame.document);
        let empty = VecDeque::new();
        let waiting = self.waiting.iter().map(|(document, line)| (*document, line, true));
        let behind = self.behind.iter().map(|(document, line)| (*document, line, !self.waiting.contains_key(document)));
        let replay_alone = replaying.filter(|document| !self.waiting.contains_key(document) && !self.behind.contains_key(document));
        let lines = waiting.chain(behind).chain(replay_alone.map(|document| (document, &empty, true)));
        let lines = lines.map(|(document, line, first)| {
            let mut declared = self.declared(document);
            let after = if first && replaying == Some(document) { &self.replay } else { &empty };
            line.iter().chain(after).map(|frame| self.line_cost(frame, &mut declared)).fold(0, u64::saturating_add)
        });
        lines.fold(self.applying.saturating_add(self.held()), u64::saturating_add)
    }

    /// The bytes that `frame` adds to the inbound bytes when it waits in the line of its document.
    fn cost_to_wait(&self, frame: &YjsFrame) -> u64 {
        let mut declared = self.declared(frame.document);
        for waits in self.waiting.get(&frame.document).or_else(|| self.behind.get(&frame.document)).into_iter().flatten() {
            self.line_cost(waits, &mut declared);
        }
        self.line_cost(frame, &mut declared)
    }

    /// The bytes that the running transfer of `document` declared and that did not come yet (ruling 88).
    fn declared(&self, document: [u8; 16]) -> u64 {
        self.inbound.get(&document).map_or(0, |inbound| inbound.reassembly.remaining())
    }

    /// The bytes of a frame that waits, as the inbound bound counts them (ruling 88). A `close` and a `chunk_ack` of
    /// their fixed size count nothing: the frames of a line have their own bound. A chunk of the running transfer of its
    /// document counts nothing while its data is in `declared`, the bytes of that transfer that no chunk before it has.
    fn line_cost(&self, frame: &YjsFrame, declared: &mut u64) -> u64 {
        match frame.kind {
            FrameKind::Close if frame.payload.is_empty() => return 0,
            FrameKind::ChunkAck if frame.payload.len() == chunk_ack_payload(0, 0).len() => return 0,
            FrameKind::Chunk => {
                if let Some(inbound) = self.inbound.get(&frame.document)
                    && inbound.seq == frame.seq
                    && let Ok((header, data)) = ChunkHeader::read(&frame.payload)
                    && header.transfer == inbound.reassembly.transfer()
                    && let Some(left) = declared.checked_sub(len_of(data))
                {
                    *declared = left;
                    return 0;
                }
            }
            _ => {}
        }
        frame_len(&frame.payload)
    }

    /// The earliest time, in milliseconds on the hub's clock, at which a transfer stalls, a sender waits too long for its
    /// `chunk_ack`, or an awareness frame that waits ends its second; `None` with none of them. A part of a millisecond
    /// rounds up: a wake before the due time finds nothing due and would wake again at once.
    pub(crate) fn due_ms(&self, idle: Duration) -> Option<i64> {
        let inbound = self.inbound.values().map(|inbound| due_at(inbound.reassembly.last_chunk_at(), idle));
        let outbound = self.outbound.values().map(|outbound| due_at(outbound.last, idle));
        let awareness =
            self.awareness.values().filter(|window| window.newest.is_some()).map(|window| due_at(window.start, AWARENESS_SECOND));
        inbound.chain(outbound).chain(awareness).min().map(|at| {
            let part = u128::from(at.subsec_nanos() % 1_000_000 != 0);
            i64::try_from(at.as_millis().saturating_add(part)).unwrap_or(i64::MAX)
        })
    }

    /// Forgets all: the end of the connection. The drop of the transfers gives their bytes back to the budget; the drop
    /// of an open that runs gives back its count and its place as an opener (the load goes on in its own task).
    pub(crate) fn clear(&mut self) {
        self.opens.clear();
        self.waiting.clear();
        self.updates.clear();
        self.applying = 0;
        self.behind.clear();
        self.replay.clear();
        self.held.clear();
        self.awareness.clear();
        self.open.clear();
        self.inbound.clear();
        self.outbound.clear();
        self.pending.clear();
        self.sending.clear();
        self.deferred.clear();
        self.queued.clear();
        self.resuming = None;
    }

    /// Queues a frame of a room for the socket; it counts against the frame budget until the send ends.
    fn send_room_frame(&mut self, frame: RoomFrame) {
        self.pending.push(frame.bytes().clone());
        self.sending.push(frame);
    }

    /// True when a transfer or an open that waits can go on now ([`Connection::yjs_resume`]).
    pub(crate) fn can_resume(&self) -> bool {
        self.first_deferred_fits() || (self.opens.is_empty() && !self.queued.is_empty())
    }

    /// True when the first transfer that waits has room in the transfer budget; a reply also needs that no open runs.
    fn first_deferred_fits(&self) -> bool {
        match self.deferred.front() {
            Some(Deferred::Reply { need, .. }) => self.opens.is_empty() && self.transfer_bytes.fits(*need),
            // A reply that waited runs again: no update takes its room before it does.
            Some(Deferred::Update { need, .. }) => self.resuming.is_none() && self.transfer_bytes.fits(*need),
            None => false,
        }
    }

    /// The replies that wait for room in the transfer budget.
    fn deferred_replies(&self) -> usize {
        self.deferred.iter().filter(|deferred| matches!(deferred, Deferred::Reply { .. })).count()
    }

    /// True when a large `update` of `document` waits for room in the transfer budget.
    fn update_waits(&self, document: [u8; 16]) -> bool {
        self.deferred.iter().any(|deferred| matches!(deferred, Deferred::Update { document: of, .. } if *of == document))
    }

    /// Forgets the document `document`: its transfers and its place in `open`.
    fn forget(&mut self, document: [u8; 16]) -> Option<DocumentId> {
        self.held.remove(&document);
        self.awareness.remove(&document);
        self.inbound.remove(&document);
        self.outbound.remove(&document);
        self.deferred.retain(|deferred| !matches!(deferred, Deferred::Update { document: of, .. } if *of == document));
        self.open.remove(&document)
    }

    /// The bytes of the budget that the inbound transfers of this connection hold.
    fn held(&self) -> u64 {
        self.inbound.values().map(|inbound| inbound.reassembly.total_bytes()).fold(0, u64::saturating_add)
    }

    /// Queues the next chunks of the sender of `document` that the window allows; forgets a sender that is done. True
    /// when the sender is done: the `state_reply` went out whole.
    fn send_window(&mut self, document: [u8; 16]) -> bool {
        let Some(outbound) = self.outbound.get_mut(&document) else { return false };
        while let Some(frame) = outbound.sender.next_frame() {
            self.pending.push(encode_frame(&frame).into());
        }
        if !outbound.sender.is_done() {
            return false;
        }
        self.outbound.remove(&document);
        true
    }

    /// Queues the held frames of `document`: its transfer went out whole. The merged awareness goes first (as few
    /// frames as fit), then the `update` frames in order, then the newest role change. `role` is the read-only flag and
    /// the stickiness of the connection in the room now: a role frame that does not agree with it (of an old entry of
    /// the document, before an open again) is dropped, so the flag that the client keeps is the room's.
    ///
    /// An `update` over `chunk_bytes` is given back to send as chunks; the frames after it stay held.
    fn release_held(&mut self, document: [u8; 16], role: Option<(bool, bool)>, chunk_bytes: usize) -> Option<RoomFrame> {
        let mut held = self.held.remove(&document)?;
        for part in std::mem::take(&mut held.awareness).parts(MAX_FRAME_BYTES - HEADER_BYTES) {
            let frame = YjsFrame { kind: FrameKind::Awareness, document, seq: 0, payload: Bytes::from(part) };
            self.pending.push(encode_frame(&frame).into());
        }
        while let Some((_, frame)) = held.updates.pop_front() {
            if frame.bytes().len() > HEADER_BYTES.saturating_add(chunk_bytes) {
                self.held.insert(document, held);
                return Some(frame);
            }
            self.send_room_frame(frame);
        }
        for frame in held.role.into_iter().filter(|frame| agrees_with(frame.bytes(), role)) {
            self.send_room_frame(frame);
        }
        None
    }

    /// The held `update` frames of all documents.
    fn held_updates(&self) -> usize {
        self.held.values().map(|held| held.updates.len()).sum()
    }
}

impl Connection {
    /// A binary frame of the client. The answers in text frames are returned; the binary answers are in
    /// `self.yjs.pending`.
    pub(crate) async fn on_binary(&mut self, bytes: Bytes) -> Vec<ServerMessage> {
        if !self.ready() {
            return vec![error("invalid_message", "send hello before a binary frame", None)];
        }
        let now = self.hub.rooms().now();
        let took = self.yjs.bucket.try_take(now);
        let frame = match decode_frame(&bytes) {
            Ok(frame) => frame,
            Err(refused) if took => return vec![error(refused.code(), refused.to_string(), None)],
            Err(_) => return vec![error("rate_limited", "the connection sent more binary frames than its rate allows", None)],
        };
        if !took {
            // Awareness over the rate is dropped with no error (spec 12.5).
            if frame.kind != FrameKind::Awareness {
                tracing::debug!(code = "rate_limited", "refused");
                let message = "the connection sent more binary frames than its rate allows; send fewer";
                self.yjs.pending.push(coded(FrameKind::Error, frame.document, frame.seq, "rate_limited", message));
            }
            return Vec::new();
        }
        // The open of the document runs, or one of its updates: its frames wait in order (spec 12.3), at most
        // `RATE_BURST` for the document. The inbound bound (ruling 87) is `yjs.maxTransferBytes` for the connection: these
        // frames, the updates being applied and the transfers that come in. A reply can wait for as long as the client
        // leaves the transfer budget full.
        let bound = usize::try_from(self.hub.limits.rate_burst).unwrap_or(usize::MAX).max(1);
        let most_bytes = self.hub.rooms().limits().max_transfer_bytes;
        let used = self.yjs.inbound_bytes();
        let full = used.saturating_add(len_of(&bytes)) > most_bytes;
        let waits_full = match self.yjs.cost_to_wait(&frame) {
            0 => false,
            cost => used.saturating_add(cost) > most_bytes,
        };
        if let Some(waiting) = self.yjs.line_of(frame.document) {
            let full = waits_full || waiting.len() >= bound;
            if full && frame.kind == FrameKind::Awareness {
                // Over the bound an awareness frame is dropped with no error, as over the rate (spec 12.5; Task 9 N2).
            } else if full {
                tracing::debug!(code = "rate_limited", "refused");
                let message = "the frames that wait for the state reply or an update of this document are at their bound; send fewer";
                self.yjs.pending.push(coded(FrameKind::Error, frame.document, frame.seq, "rate_limited", message));
            } else {
                waiting.push_back(frame);
            }
            return Vec::new();
        }
        // An update alone always goes: with nothing else counted, its size has its own limits.
        if full && used > 0 && frame.kind == FrameKind::Update && self.yjs.open.contains_key(&frame.document) {
            tracing::debug!(code = "rate_limited", "refused");
            self.yjs.pending.push(coded(FrameKind::Error, frame.document, frame.seq, "rate_limited", INBOUND_FULL));
            return Vec::new();
        }
        self.yjs_frame(frame, now).await
    }

    /// A decoded binary frame that took its token, for a document whose open does not run.
    async fn yjs_frame(&mut self, frame: YjsFrame, now: Duration) -> Vec<ServerMessage> {
        let opened = self.yjs.open.contains_key(&frame.document);
        match frame.kind {
            FrameKind::StateRequest => self.state_request(frame, false).await,
            FrameKind::StateReply | FrameKind::Ack | FrameKind::Error => {
                vec![invalid(frame.document, "a client does not send a frame of this kind")]
            }
            // Ruling 54: a share connection has one document; a frame of any other is a binary `not_allowed` with its seq.
            _ if !opened && self.share.is_some() => {
                tracing::debug!(code = "not_allowed", "refused");
                let message = "a share connection opens one document; this frame names another";
                self.yjs.pending.push(coded(FrameKind::Error, frame.document, frame.seq, "not_allowed", message));
                Vec::new()
            }
            _ if !opened => vec![invalid(frame.document, "the connection has not opened this document; send a state request first")],
            FrameKind::Close => {
                if let Some(document) = self.yjs.forget(frame.document) {
                    self.hub.rooms().leave(self.id, &document);
                }
                Vec::new()
            }
            FrameKind::Update => self.yjs_update(frame.document, frame.seq, frame.payload.to_vec(), false).await,
            FrameKind::Chunk => self.yjs_chunk(&frame, now).await,
            FrameKind::ChunkAck => self.yjs_chunk_ack(&frame, now),
            FrameKind::Awareness => self.yjs_awareness(frame, now).await,
        }
    }

    /// An `awareness` frame of an open document (spec 12.5): its size (`yjs.awarenessBytes`), the actor check of the
    /// connection (ruling 42), then the rate. At most `yjs.awarenessPerSecond` frames of the document go to the room in
    /// each second; of the frames over it the newest waits for the end of the second, and the others are dropped with no
    /// error.
    async fn yjs_awareness(&mut self, frame: YjsFrame, now: Duration) -> Vec<ServerMessage> {
        let document = frame.document;
        let limits = self.hub.rooms().limits();
        let per_second = limits.awareness_per_second;
        if frame.payload.len() > limits.awareness_bytes {
            tracing::debug!(code = "invalid_message", "refused");
            let message = "the awareness update is larger than yjs.awarenessBytes";
            self.yjs.pending.push(coded(FrameKind::Error, document, 0, "invalid_message", message));
            return Vec::new();
        }
        if let Some(refusal) = self.yjs_actor_refusal(document).await {
            return refusal;
        }
        self.roll_awareness(document, now);
        let window = self.yjs.awareness.entry(document).or_insert(AwarenessWindow { start: now, count: 0, newest: None });
        if window.count < per_second {
            window.count = window.count.saturating_add(1);
            self.relay_awareness(document, &frame.payload);
        } else {
            window.newest = Some(frame.payload);
        }
        Vec::new()
    }

    /// The end of the awareness second of `document` at `now`: the newest frame that waited goes to the room and starts
    /// the next second; with none the window goes.
    fn roll_awareness(&mut self, document: [u8; 16], now: Duration) {
        let Some(window) = self.yjs.awareness.get_mut(&document) else { return };
        if now < due_at(window.start, AWARENESS_SECOND) {
            return;
        }
        let Some(newest) = window.newest.take() else {
            self.yjs.awareness.remove(&document);
            return;
        };
        window.start = now;
        window.count = 1;
        self.relay_awareness(document, &newest);
    }

    /// Gives an awareness update of this connection to the room of `document`, which sends it to the other connections.
    /// An update that does not decode gets `error` `invalid_message`.
    fn relay_awareness(&mut self, document: [u8; 16], update: &[u8]) {
        let Some(room) = self.yjs.open.get(&document).and_then(|id| self.hub.rooms().room(id)) else { return };
        // Ruling 59: a share link binds at most 32 ids for each of its connection places. Ruling 60: never more than a
        // quarter of the room cap, so a high connection limit does not let one link fill the room.
        let share_total = self
            .hub
            .limits
            .max_connections_per_user
            .saturating_mul(ferrobase_yjs::MAX_IDS_PER_PRINCIPAL)
            .min(ferrobase_yjs::MAX_BOUND_IDS / 4);
        if room.relay_awareness(self.id, update, share_total).is_err() {
            tracing::debug!(code = "invalid_message", "refused");
            let message = "the awareness frame does not hold an awareness update";
            self.yjs.pending.push(coded(FrameKind::Error, document, 0, "invalid_message", message));
        }
    }

    /// A whole or reassembled (`chunked`) `update` of an open document (spec 11.2 steps 1 to 4): the actor check of the
    /// connection first (ruling 42), then the checks and the apply of the room on a blocking thread, as pending work of
    /// the connection (I-4): the later frames of the document wait for it, and the other work of the connection goes on.
    /// An accepted update gets its `ack` after the commit of its batch; a refused one gets `error` with its `seq` at the
    /// end of its apply ([`Connection::finish_update`]).
    async fn yjs_update(&mut self, document: [u8; 16], seq: u64, update: Vec<u8>, chunked: bool) -> Vec<ServerMessage> {
        if let Some(refusal) = self.yjs_actor_refusal(document).await {
            return refusal;
        }
        let Some(id) = self.yjs.open.get(&document).cloned() else { return Vec::new() };
        let Some(room) = self.hub.rooms().room(&id) else {
            self.yjs.pending.push(coded(FrameKind::Error, document, seq, "storage", message_of("storage")));
            return Vec::new();
        };
        let (rooms, conn_id) = (self.hub.rooms().clone(), self.id);
        let bytes = frame_len(&update);
        self.yjs.applying = self.yjs.applying.saturating_add(bytes);
        let work = async move {
            let answer = blocking(move || rooms.client_update(&room, conn_id, seq, update, chunked))
                .await
                .unwrap_or(UpdateAnswer::Refused("storage"));
            UpdateDone { document, seq, bytes, answer }
        };
        self.yjs.updates.push(work.boxed());
        self.yjs.behind.insert(document, VecDeque::new());
        Vec::new()
    }

    /// The end of an update that ran as pending work: its `error` when the room refused it, then the frames of the
    /// document that waited for it, in order.
    pub(crate) async fn finish_update(&mut self, done: UpdateDone) -> Vec<ServerMessage> {
        self.yjs.applying = self.yjs.applying.saturating_sub(done.bytes);
        if let UpdateAnswer::Refused(code) = done.answer {
            tracing::debug!(code, "refused");
            self.yjs.pending.push(coded(FrameKind::Error, done.document, done.seq, code, message_of(code)));
        }
        let waited = self.yjs.behind.remove(&done.document).unwrap_or_default();
        self.run_waited(waited).await
    }

    /// The frames that waited for an open or an update, in order. A frame after one that started an open or an update
    /// waits for that one.
    async fn run_waited(&mut self, waited: VecDeque<YjsFrame>) -> Vec<ServerMessage> {
        // The frames that did not run yet stay counted (`ConnYjs::replay`): a chunk 0 among them sees them in the bound.
        self.yjs.replay = waited;
        let mut answers = Vec::new();
        while let Some(frame) = self.yjs.replay.pop_front() {
            if let Some(line) = self.yjs.line_of(frame.document) {
                line.push_back(frame);
                continue;
            }
            let now = self.hub.rooms().now();
            answers.extend(self.yjs_frame(frame, now).await);
        }
        answers
    }

    /// The actor check of an impersonation connection (ruling 42) before a binary frame that reads or writes the document
    /// `document`: a `state_request`, an `update` and an `awareness` frame. A refusal is the JSON `error` with the id `y:<ULID>` and the close
    /// of spec 9.3; the frame does not run.
    pub(crate) async fn yjs_actor_refusal(&mut self, document: [u8; 16]) -> Option<Vec<ServerMessage>> {
        self.actor_check(document_ref(document)).await
    }

    /// A `state_request`: the checks of the connection (its scopes, its actor), then the open of the room as pending work
    /// of the connection ([`Connection::finish_open`] sends its answer). The frames of the document wait until then.
    /// One open runs at a time, so that the replies being built are bounded (ruling 85): another one waits in `queued`.
    /// `turn` is true for a request that waited and has its turn now.
    async fn state_request(&mut self, frame: YjsFrame, turn: bool) -> Vec<ServerMessage> {
        let document = ulid_text(frame.document);
        // A share connection (spec 14.5) has no user: the room checks its claims in place of the row rules, and its
        // role is the role of its credential.
        let (user, share, scopes) = match (self.session.as_ref(), self.share.as_ref()) {
            (Some(session), _) => (Some(session.user.clone()), None, session.scopes),
            (None, Some(share)) => (None, Some(share.claims.clone()), None),
            (None, None) => return Vec::new(),
        };
        let request = frame.clone();
        // The scopes of an API token; a share has none. The role of a share is the edit right of `share_rights`, which
        // is the role of its claims, at the open and at each recheck (fix round 1: a second copy of it here had no effect).
        let may_write = scopes.is_none_or(|scopes| scopes.write);
        let (out, waiting, transfers) = (self.yjs.out_tx.clone(), self.yjs.out_bytes.clone(), self.yjs.transfer_bytes.clone());
        let closer = self.hub.closer(self.id);
        let conn = RoomConn { id: self.id, user, share, may_write, out, waiting, transfers, closer };
        // A document is data: an API token with no `read` scope opens none.
        if scopes.is_some_and(|scopes| !scopes.read) {
            // A refusal never waits for a budget or for another open.
            self.answer_open(OpenDone { document: frame.document, id: document, request, result: Err(OpenRefusal::NotAllowed) });
            return Vec::new();
        }
        if let Some(refusal) = self.yjs_actor_refusal(frame.document).await {
            return refusal;
        }
        // A `state_request` of a document that the connection has open opens it again: the connection leaves the room
        // first, so that no frame of its old entry (a role of a recheck, or the read-only state of ruling 48) comes after
        // the new reply.
        if let Some(open) = self.yjs.forget(frame.document) {
            self.hub.rooms().leave(self.id, &open);
        }
        if !self.yjs.opens.is_empty() || (!turn && !self.yjs.queued.is_empty()) {
            self.queue_open(request);
            return Vec::new();
        }
        let hub = self.hub.clone();
        let bits = frame.document;
        let work = async move {
            let result = hub.rooms().open(&conn, &document, &frame.payload, frame.seq).await;
            #[cfg(feature = "test-support")]
            hub.rooms().hold_open_answer().await;
            OpenDone { document: bits, id: document, request, result }
        };
        self.yjs.opens.push(work.boxed());
        self.hub.rooms().count_running_opens(self.yjs.opens.len());
        self.yjs.waiting.insert(bits, VecDeque::new());
        Vec::new()
    }

    /// The end of an open that ran as pending work: its answer, then the frames of the document that waited for it, in
    /// order.
    pub(crate) async fn finish_open(&mut self, done: OpenDone) -> Vec<ServerMessage> {
        let waited = self.yjs.waiting.remove(&done.document).unwrap_or_default();
        let document = done.document;
        if self.answer_open(done) {
            self.yjs.waiting.insert(document, waited);
            return Vec::new();
        }
        self.run_waited(waited).await
    }

    /// The next transfer or open that waits goes on (`ConnYjs::can_resume`): the first transfer that waits for the
    /// transfer budget, else the first queued open. The frames of an open's document go on to wait behind it.
    pub(crate) async fn yjs_resume(&mut self) -> Vec<ServerMessage> {
        let deferred = if self.yjs.first_deferred_fits() { self.yjs.deferred.pop_front() } else { None };
        let (request, deferred) = match deferred {
            Some(Deferred::Update { document, .. }) => {
                self.release_room_frames(document, true);
                return Vec::new();
            }
            Some(Deferred::Reply { request, .. }) => (request, true),
            None => match self.yjs.queued.pop_front() {
                Some(request) => (request, false),
                None => return Vec::new(),
            },
        };
        let document = request.document;
        let waited = self.yjs.waiting.remove(&document).unwrap_or_default();
        self.yjs.resuming = deferred.then_some(document);
        let answers = self.state_request(request, true).await;
        match self.yjs.waiting.get_mut(&document) {
            Some(line) => *line = waited,
            None => self.yjs.resuming = None,
        }
        answers
    }

    /// True when the connection has its most documents open or waiting, with `more` besides those open; then the
    /// document `document` gets a `closed`.
    fn too_many_documents(&mut self, document: [u8; 16], more: usize) -> bool {
        let most = self.hub.rooms().limits().max_documents_per_connection;
        if self.yjs.open.len().saturating_add(more) < most {
            return false;
        }
        let refusal = OpenRefusal::TooManyDocuments;
        tracing::debug!(code = refusal.code(), "refused");
        self.yjs.pending.push(coded(FrameKind::Close, document, 0, refusal.code(), refusal.message()));
        true
    }

    /// Keeps a `state_request` until the open that runs ends, unless the connection has its most documents.
    fn queue_open(&mut self, request: YjsFrame) {
        let others = [self.yjs.opens.len(), self.yjs.queued.len(), self.yjs.deferred_replies()];
        if !self.too_many_documents(request.document, others.into_iter().fold(0, usize::saturating_add)) {
            self.yjs.waiting.insert(request.document, VecDeque::new());
            self.yjs.queued.push_back(request);
        }
    }

    /// Keeps the `state_request` whose reply of `need` bytes does not fit in the transfer budget; `first` puts it before
    /// the ones that wait. False, with a `closed`, when the connection has its most documents open or waiting.
    fn defer(&mut self, request: YjsFrame, need: u64, first: bool) -> bool {
        let deferred_replies = self.yjs.deferred_replies();
        if self.too_many_documents(request.document, deferred_replies) {
            return false;
        }
        let deferred = Deferred::Reply { request, need };
        if first {
            self.yjs.deferred.push_front(deferred);
        } else {
            self.yjs.deferred.push_back(deferred);
        }
        true
    }

    /// The answer of an open: the `state_reply` (whole, or the first chunks of the window), or a `closed` with the
    /// refusal. A refusal of a document that the connection had open removes it from the room. True when the reply waits
    /// for room in the transfer budget (ruling 84): the connection leaves the room, and the open runs again later.
    fn answer_open(&mut self, done: OpenDone) -> bool {
        self.hub.rooms().count_answered_open();
        let resumed = self.yjs.resuming == Some(done.document);
        if resumed {
            self.yjs.resuming = None;
        }
        let closed = if done.result.is_ok() { self.yjs.held.get_mut(&done.document).and_then(|held| held.closed.take()) } else { None };
        // A `closed` that came during the open. A recheck leaves the room before it sends one: when the room has the
        // connection, the `closed` is of its old entry (before an open again) and is dropped. Else a recheck closed the
        // document after the join and before this answer (spec 14.1): the client gets the `closed` in place of the reply,
        // and the connection is not left in the room.
        if let Some(closed) = closed
            && !self.hub.rooms().is_member(self.id, &done.id)
        {
            self.yjs.forget(done.document);
            self.hub.rooms().leave(self.id, &done.id);
            self.yjs.send_room_frame(closed);
            return false;
        }
        match done.result {
            Ok(Joined { seq, reply, awareness }) => {
                // A transfer goes after the ones that wait already.
                let reply = match reply {
                    Reply::Chunked(payload, _) if !resumed && !self.yjs.deferred.is_empty() => Reply::Waits(len_of(&payload)),
                    reply => reply,
                };
                if let Reply::Waits(need) = reply {
                    self.hub.rooms().leave(self.id, &done.id);
                    self.yjs.forget(done.document);
                    return self.defer(done.request, need, resumed);
                }
                self.yjs.open.insert(done.document, done.id);
                self.yjs.outbound.remove(&done.document);
                let held = self.yjs.held.entry(done.document).or_default();
                // The updates that the room sent before the join are in the state of the reply.
                held.updates.retain(|(update_seq, _)| *update_seq > seq);
                // The awareness snapshot goes after the reply (spec 12.5). It merges with the awareness frames that the
                // room sent after the join: the newest entry of each client id stays.
                for part in &awareness {
                    if held.awareness.add(part).is_err() {
                        tracing::warn!("an awareness snapshot of a room does not decode; it is dropped");
                    }
                }
                match reply {
                    Reply::Whole(payload) => {
                        let frame = YjsFrame { kind: FrameKind::StateReply, document: done.document, seq, payload };
                        self.yjs.pending.push(encode_frame(&frame).into());
                    }
                    Reply::Chunked(payload, charge) => self.send_chunked(FrameKind::StateReply, done.document, seq, payload, charge),
                    // Deferred above.
                    Reply::Waits(_) => {}
                }
                if !self.yjs.outbound.contains_key(&done.document) {
                    self.release_room_frames(done.document, false);
                }
            }
            Err(refusal) => {
                tracing::debug!(code = refusal.code(), "refused");
                if let Some(document) = self.yjs.forget(done.document) {
                    self.hub.rooms().leave(self.id, &document);
                }
                self.yjs.pending.push(coded(FrameKind::Close, done.document, 0, refusal.code(), refusal.message()));
            }
        }
        false
    }

    /// A frame that a room sent to this connection. A `closed` (the room broke) also ends the document on this side. An
    /// `update` or an `awareness` frame of a document whose `state_reply` has not gone out whole waits for it (Task 9
    /// review M2; spec 12.5: the awareness of a new connection starts after its reply), bounded (ruling 49): an
    /// `awareness` frame merges into the newest entry of each client id, and an `update` past the bound of the queue
    /// of the rooms closes the connection with `fell_behind`, as a full queue does (ruling 44).
    pub(crate) fn yjs_room_frame(&mut self, frame: RoomFrame) {
        let Ok(decoded) = decode_frame(frame.bytes()) else {
            self.yjs.send_room_frame(frame);
            return;
        };
        let opening = self.yjs.waiting.contains_key(&decoded.document);
        // A large `update` that waits for the transfer budget holds the later frames, as one that goes out does.
        let before_reply = opening || self.yjs.outbound.contains_key(&decoded.document) || self.yjs.update_waits(decoded.document);
        match decoded.kind {
            FrameKind::Close if opening => {
                // The open's answer becomes this `closed` (`answer_open`): a `closed` before the reply would leave the
                // client with a reply for a document that the room no longer has it in.
                self.hub.rooms().count_held();
                self.yjs.held.entry(decoded.document).or_default().closed = Some(frame);
                return;
            }
            FrameKind::Close => {
                // A recheck and a broken room take the connection out of the room before they send a `closed`: when the
                // room has the connection, the `closed` is of its old entry (before an open again whose answer went
                // first) and is dropped, as `answer_open` drops one that came during the open.
                let open_again = self.yjs.open.get(&decoded.document).is_some_and(|id| self.hub.rooms().is_member(self.id, id));
                if open_again {
                    return;
                }
                self.yjs.forget(decoded.document);
            }
            // A frame of a document that the connection no longer has open (it sent `close`, or a recheck closed it): the
            // client gets nothing more of it.
            _ if !before_reply && !self.yjs.open.contains_key(&decoded.document) => return,
            FrameKind::StateReply if before_reply => {
                self.yjs.held.entry(decoded.document).or_default().role = vec![frame];
                return;
            }
            FrameKind::Error if before_reply && is_refused_read_only(&decoded.payload) => {
                self.yjs.held.entry(decoded.document).or_default().role.push(frame);
                return;
            }
            FrameKind::Awareness if before_reply => {
                self.hub.rooms().count_held();
                let held = self.yjs.held.entry(decoded.document).or_default();
                if held.awareness.add(&decoded.payload).is_err() {
                    tracing::warn!("an awareness frame of a room does not decode; it is dropped");
                }
                return;
            }
            FrameKind::Update if before_reply => {
                self.hub.rooms().count_held();
                if self.yjs.held_updates() >= self.yjs.held_bound {
                    let bound = self.yjs.held_bound;
                    tracing::warn!(bound, "closing a connection whose held updates passed the queue bound; the client reconnects");
                    self.close_with = Some((CLOSE_TRY_AGAIN, "fell_behind"));
                    return;
                }
                self.yjs.held.entry(decoded.document).or_default().updates.push_back((decoded.seq, frame));
                return;
            }
            // A large `update` goes as chunks (spec 12.4); the later frames of the document are held until it is done.
            FrameKind::Update if decoded.payload.len() > self.hub.rooms().limits().chunk_bytes => {
                self.send_large_update(frame, false);
                return;
            }
            _ => {}
        }
        self.yjs.send_room_frame(frame);
    }

    /// Queues the first chunks of a `state_reply` or an `update` whose payload is over `yjs.chunkBytes`. `charge` counts
    /// the payload until its last `chunk_ack`.
    fn send_chunked(&mut self, kind: FrameKind, document: [u8; 16], seq: u64, payload: Bytes, charge: Charge) {
        let limits = self.hub.rooms().limits();
        let transfer = self.yjs.next_transfer;
        self.yjs.next_transfer = transfer.wrapping_add(1).max(1);
        match ChunkSender::new(kind, document, seq, transfer, payload, limits) {
            Ok(sender) => {
                let last = self.hub.rooms().now();
                self.yjs.outbound.insert(document, Outbound { sender, last, _charge: charge });
                self.send_window(document);
            }
            Err(_) => {
                // A state that needs more than `u32::MAX` chunks: the decode limits keep a state far below it.
                if let Some(document) = self.yjs.forget(document) {
                    self.hub.rooms().leave(self.id, &document);
                }
                let refusal = OpenRefusal::Storage;
                self.yjs.pending.push(coded(FrameKind::Close, document, 0, refusal.code(), refusal.message()));
            }
        }
    }

    /// Queues the next chunks of the transfer of `document`; after the last one, the frames that it held.
    fn send_window(&mut self, document: [u8; 16]) {
        if self.yjs.send_window(document) {
            self.release_room_frames(document, false);
        }
    }

    /// Queues the held frames of `document` (`ConnYjs::release_held`), with the role of the connection in the room now.
    /// `turn` is true when its large `update` waited for the transfer budget and has its turn now.
    fn release_room_frames(&mut self, document: [u8; 16], turn: bool) {
        let role = self.yjs.open.get(&document).and_then(|id| self.hub.rooms().role_of(self.id, id));
        let chunk_bytes = self.hub.rooms().limits().chunk_bytes;
        if let Some(large) = self.yjs.release_held(document, role, chunk_bytes) {
            self.send_large_update(large, turn);
        }
    }

    /// Sends a large `update` of a room as chunks, and its payload moves from the frame budget to the transfer budget.
    /// Without room there, or behind a transfer that waits or a reply that runs again (unless it has its `turn`), the
    /// frame stays held, first of its document.
    fn send_large_update(&mut self, large: RoomFrame, turn: bool) {
        let Ok(frame) = decode_frame(large.bytes()) else { return };
        let need = len_of(&frame.payload);
        let free = self.yjs.deferred.is_empty() && self.yjs.resuming.is_none();
        let charge = if turn || free { self.yjs.transfer_bytes.charge(need) } else { None };
        match charge {
            Some(charge) => self.send_chunked(FrameKind::Update, frame.document, frame.seq, frame.payload, charge),
            None => {
                self.yjs.held.entry(frame.document).or_default().updates.push_front((frame.seq, large));
                self.yjs.deferred.push_back(Deferred::Update { document: frame.document, need });
            }
        }
    }

    /// A `chunk_ack` of a chunked `state_reply` or `update`: the window moves on.
    fn yjs_chunk_ack(&mut self, frame: &YjsFrame, now: Duration) -> Vec<ServerMessage> {
        let Ok((transfer, index)) = read_chunk_ack(&frame.payload) else {
            return vec![invalid(frame.document, "the payload of a chunk_ack is a transfer and an index of 4 bytes each")];
        };
        let acked = self.yjs.outbound.get_mut(&frame.document).map(|outbound| {
            let acked = outbound.sender.ack(transfer, index);
            if acked.is_ok() {
                outbound.last = now;
            }
            acked
        });
        match acked {
            Some(Ok(())) => self.send_window(frame.document),
            Some(Err(refused)) => {
                let message = "the chunk_ack names a transfer or a chunk that the server did not send";
                self.yjs.pending.push(coded(FrameKind::Error, frame.document, 0, refused.code(), message));
            }
            None => {
                let message = "no transfer of the server waits for a chunk_ack of this document";
                self.yjs.pending.push(coded(FrameKind::Error, frame.document, 0, "transfer_order", message));
            }
        }
        Vec::new()
    }

    /// A `chunk` of an inbound transfer: its checks, its reassembly, its `chunk_ack`, and the whole frame at its last
    /// chunk.
    async fn yjs_chunk(&mut self, frame: &YjsFrame, now: Duration) -> Vec<ServerMessage> {
        let document = frame.document;
        let (header, data) = match ChunkHeader::read(&frame.payload) {
            Ok(read) => read,
            Err(refused) => return vec![invalid(document, &refused.to_string())],
        };
        if header.inner == FrameKind::StateReply {
            return vec![invalid(document, "a client does not send a state reply")];
        }
        let refuse =
            |yjs: &mut ConnYjs, code: &str, message: &str| yjs.pending.push(coded(FrameKind::Error, document, frame.seq, code, message));
        let limits = self.hub.rooms().limits();
        // A chunk 0 while a transfer of the document runs is a second transfer: the push below refuses it (`Order`, its
        // index is not the next), and both go (spec 12.4); the first gives its bytes back.
        let starts = header.index == 0 && !self.yjs.inbound.contains_key(&document);
        if starts {
            // Ruling 41: one connection holds at most `yjs.maxTransferBytes` of the hub's budget at a time.
            let over_cap = self.yjs.held().saturating_add(header.total_bytes) > limits.max_transfer_bytes;
            if over_cap && header.total_bytes <= limits.max_transfer_bytes {
                refuse(&mut self.yjs, "server_busy", "the transfers of this connection hold the most bytes that one connection may hold");
                return Vec::new();
            }
            // A transfer over the limit gets its own refusal here (`transfer_too_large`), which a retry does not help.
            match Reassembly::start(&header, limits, self.hub.rooms().budget(), now) {
                Ok(reassembly) => {
                    self.yjs.inbound.insert(document, Inbound { seq: frame.seq, reassembly });
                }
                Err(refused) => {
                    refuse(&mut self.yjs, refused.code(), &refused.to_string());
                    return Vec::new();
                }
            }
        }
        let Some(inbound) = self.yjs.inbound.get_mut(&document) else {
            refuse(&mut self.yjs, "transfer_order", "no transfer of this document runs; a transfer starts at chunk 0");
            return Vec::new();
        };
        if inbound.seq != frame.seq {
            self.yjs.inbound.remove(&document);
            refuse(&mut self.yjs, "transfer_order", "the chunk has another seq than the transfer");
            return Vec::new();
        }
        match inbound.reassembly.push(&header, data, now) {
            Err(refused) => {
                self.yjs.inbound.remove(&document);
                refuse(&mut self.yjs, refused.code(), &refused.to_string());
            }
            Ok(whole) => {
                // The whole transfer counts against the inbound bound from its first chunk (ruling 87). The check runs
                // with the transfer in `inbound` and its chunk 0 in the buffer, so the later chunks that wait in a line
                // count as they will from now on: one time, inside its declared bytes (ruling 88). A transfer alone
                // always goes in.
                let total = header.total_bytes;
                let others = self.yjs.inbound_bytes().saturating_sub(total);
                if starts && others > 0 && others.saturating_add(total) > limits.max_transfer_bytes {
                    self.yjs.inbound.remove(&document);
                    refuse(&mut self.yjs, "rate_limited", INBOUND_FULL);
                    return Vec::new();
                }
                let ack = YjsFrame {
                    kind: FrameKind::ChunkAck,
                    document,
                    seq: 0,
                    payload: Bytes::copy_from_slice(&chunk_ack_payload(header.transfer, header.index)),
                };
                self.yjs.pending.push(encode_frame(&ack).into());
                if let Some(whole) = whole {
                    self.yjs.inbound.remove(&document);
                    return self.yjs_update(document, frame.seq, whole, true).await;
                }
            }
        }
        Vec::new()
    }

    /// The work whose time is up at `now`: an awareness frame that waited for the end of its second goes to the room; a
    /// stalled inbound transfer is dropped with `transfer_order`; a connection
    /// whose chunked `state_reply` or `update` waited `yjs.transferIdleMs` for a `chunk_ack` leaves the room with `closed`
    /// `slow_client` (the socket stays).
    pub(crate) fn yjs_due(&mut self, now: Duration) {
        // The awareness frames that waited for the end of their second (spec 12.5).
        let waited: Vec<[u8; 16]> = self
            .yjs
            .awareness
            .iter()
            .filter(|(_, window)| window.newest.is_some() && now >= due_at(window.start, AWARENESS_SECOND))
            .map(|(document, _)| *document)
            .collect();
        for document in waited {
            self.roll_awareness(document, now);
        }
        let idle = self.hub.rooms().limits().transfer_idle;
        // The same time as `due_ms` (`due_at`), so that a wake at the due time always finds the transfer due.
        let stalled: Vec<[u8; 16]> = self
            .yjs
            .inbound
            .iter()
            .filter(|(_, inbound)| now >= due_at(inbound.reassembly.last_chunk_at(), idle))
            .map(|(document, _)| *document)
            .collect();
        for document in stalled {
            if let Some(inbound) = self.yjs.inbound.remove(&document) {
                let message = "the transfer had no chunk for the transfer idle time";
                self.yjs.pending.push(coded(FrameKind::Error, document, inbound.seq, "transfer_order", message));
            }
        }
        let slow: Vec<[u8; 16]> =
            self.yjs.outbound.iter().filter(|(_, outbound)| now >= due_at(outbound.last, idle)).map(|(document, _)| *document).collect();
        for document in slow {
            if let Some(left) = self.yjs.forget(document) {
                self.hub.rooms().leave(self.id, &left);
            }
            let message = "the connection did not acknowledge the chunks of the server in time";
            self.yjs.pending.push(coded(FrameKind::Close, document, 0, "slow_client", message));
        }
    }

    /// The connection leaves each room: the end of the connection.
    pub(crate) fn yjs_release(&mut self) {
        self.yjs.clear();
        self.hub.rooms().leave_all(self.id);
    }
}
