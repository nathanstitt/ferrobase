//! The binary Yjs frame of protocol 8 (spec 2d sections 12.1 and 12.2). Each binary WebSocket frame is one Yjs frame: a
//! kind byte, the 128 bits of the document's ULID, a `seq` of 8 bytes, then the payload. All integers are big-endian.
//!
//! This module reads and writes bytes only. What a kind means for a room (who may send it, what `seq` holds) is the work
//! of the hub; a frame that does not decode here is `invalid_message`, and the socket stays open (spec 12.1).
use bytes::Bytes;
use ferrobase_data::RowId;

/// The bytes before the payload: the kind (1), the document id (16) and `seq` (8).
pub const HEADER_BYTES: usize = 25;

/// The bytes of a chunk header at the start of a `chunk` payload: the inner kind (1), `transfer` (4), `index` (4),
/// `count` (4) and `total_bytes` (8).
pub const CHUNK_HEADER_BYTES: usize = 21;

/// The payload of an `ack`: `doc_seq` (8).
pub const ACK_BYTES: usize = 8;

/// The payload of a `chunk_ack`: `transfer` (4) and `index` (4).
pub const CHUNK_ACK_BYTES: usize = 8;

/// The kind of a Yjs frame (spec 12.2). `Close` is `close` from a client and `closed` from the server: the same byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    /// `0x01`: one Yjs v1 update (client to server), or the merged updates of a batch (server to client).
    Update = 1,
    /// `0x02`: the client's state vector; it opens the room for the connection.
    StateRequest = 2,
    /// `0x03`: the flags, the server's state vector and the diff.
    StateReply = 3,
    /// `0x04`: one y-protocols awareness update.
    Awareness = 4,
    /// `0x05`: a part of a larger frame (spec 12.4).
    Chunk = 5,
    /// `0x06`: the document sequence that holds a client update.
    Ack = 6,
    /// `0x07`: the highest chunk of a transfer that came in order.
    ChunkAck = 7,
    /// `0x08`: an error for one update or for the document, as UTF-8 JSON.
    Error = 8,
    /// `0x09`: `close` (the connection leaves the room) or `closed` (the server removed it).
    Close = 9,
}

impl FrameKind {
    /// The kind of the byte `byte`, or `None` for a byte that no kind has.
    #[must_use]
    pub fn from_byte(byte: u8) -> Option<FrameKind> {
        Some(match byte {
            1 => FrameKind::Update,
            2 => FrameKind::StateRequest,
            3 => FrameKind::StateReply,
            4 => FrameKind::Awareness,
            5 => FrameKind::Chunk,
            6 => FrameKind::Ack,
            7 => FrameKind::ChunkAck,
            8 => FrameKind::Error,
            9 => FrameKind::Close,
            _ => return None,
        })
    }

    /// The byte of the kind.
    #[must_use]
    pub fn byte(self) -> u8 {
        // A field-less enum with `u8` values 1 to 9: the cast is the value of the variant and cannot truncate.
        self as u8
    }
}

/// One Yjs frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YjsFrame {
    /// The kind.
    pub kind: FrameKind,
    /// The 128 bits of the document's ULID ([`ulid_bytes`]).
    pub document: [u8; 16],
    /// The number of the frame; its meaning depends on the kind (spec 12.2).
    pub seq: u64,
    /// The bytes after the header.
    pub payload: Bytes,
}

/// Why bytes are not a Yjs frame, a chunk header or a fixed payload. Each is `invalid_message` (spec 12.1).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum WireError {
    /// A frame shorter than [`HEADER_BYTES`].
    #[error("a Yjs frame has at least 25 bytes; this one has {0}")]
    Short(usize),
    /// A kind byte that no kind has.
    #[error("no Yjs frame has the kind {0}")]
    UnknownKind(u8),
    /// A `chunk` payload shorter than [`CHUNK_HEADER_BYTES`].
    #[error("a chunk payload has at least 21 bytes of header; this one has {0}")]
    ShortChunk(usize),
    /// A chunk whose inner kind is not `update` or `state_reply`.
    #[error("a chunk carries an update or a state reply, not the kind {0}")]
    ChunkKind(u8),
    /// A payload of a fixed form (`ack`, `chunk_ack`, `state_reply`) that does not have it.
    #[error("the payload of a {0} frame does not have its form")]
    Payload(&'static str),
}

impl WireError {
    /// The code of the JSON `error` frame of the refusal.
    #[must_use]
    pub fn code(&self) -> &'static str {
        // Each refusal of the bytes is the same code (spec 12.1); the variants differ in the message only.
        match self {
            WireError::Short(_)
            | WireError::UnknownKind(_)
            | WireError::ShortChunk(_)
            | WireError::ChunkKind(_)
            | WireError::Payload(_) => "invalid_message",
        }
    }
}

/// Reads one Yjs frame from the bytes of a binary WebSocket frame.
///
/// # Errors
/// [`WireError::Short`] for fewer than 25 bytes, [`WireError::UnknownKind`] for a kind byte that no kind has.
pub fn decode_frame(bytes: &[u8]) -> Result<YjsFrame, WireError> {
    let Some((header, payload)) = bytes.split_first_chunk::<HEADER_BYTES>() else { return Err(WireError::Short(bytes.len())) };
    let kind = FrameKind::from_byte(header[0]).ok_or(WireError::UnknownKind(header[0]))?;
    let (document, seq) = header[1..].split_at(16);
    let document: [u8; 16] = document.try_into().map_err(|_| WireError::Short(bytes.len()))?;
    let seq: [u8; 8] = seq.try_into().map_err(|_| WireError::Short(bytes.len()))?;
    Ok(YjsFrame { kind, document, seq: u64::from_be_bytes(seq), payload: Bytes::copy_from_slice(payload) })
}

/// The bytes of `frame`: the header, then the payload.
#[must_use]
pub fn encode_frame(frame: &YjsFrame) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES + frame.payload.len());
    bytes.push(frame.kind.byte());
    bytes.extend_from_slice(&frame.document);
    bytes.extend_from_slice(&frame.seq.to_be_bytes());
    bytes.extend_from_slice(&frame.payload);
    bytes
}

/// The big-endian `u32` at `at` of `bytes`, or `None` past the end.
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4)?.try_into().ok().map(u32::from_be_bytes)
}

/// The big-endian `u64` at `at` of `bytes`, or `None` past the end.
fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    bytes.get(at..at + 8)?.try_into().ok().map(u64::from_be_bytes)
}

/// The header of a `chunk` payload (spec 12.2). `total_bytes` and `count` are the same in each chunk of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkHeader {
    /// The kind of the frame that the chunks make: `update` or `state_reply`.
    pub inner: FrameKind,
    /// The sender's number of the transfer.
    pub transfer: u32,
    /// The place of this chunk, from 0.
    pub index: u32,
    /// The number of chunks of the transfer.
    pub count: u32,
    /// The bytes of the whole inner payload.
    pub total_bytes: u64,
}

impl ChunkHeader {
    /// Reads the header at the start of a `chunk` payload; the rest is the data of the chunk.
    ///
    /// # Errors
    /// [`WireError::ShortChunk`] for fewer than 21 bytes, [`WireError::UnknownKind`] or [`WireError::ChunkKind`] for an
    /// inner kind that is not `update` or `state_reply`.
    pub fn read(payload: &[u8]) -> Result<(ChunkHeader, &[u8]), WireError> {
        let short = WireError::ShortChunk(payload.len());
        if payload.len() < CHUNK_HEADER_BYTES {
            return Err(short);
        }
        let inner = match FrameKind::from_byte(payload[0]) {
            Some(kind @ (FrameKind::Update | FrameKind::StateReply)) => kind,
            Some(_) => return Err(WireError::ChunkKind(payload[0])),
            None => return Err(WireError::UnknownKind(payload[0])),
        };
        let (Some(transfer), Some(index), Some(count), Some(total_bytes)) =
            (u32_at(payload, 1), u32_at(payload, 5), u32_at(payload, 9), u64_at(payload, 13))
        else {
            return Err(short);
        };
        Ok((ChunkHeader { inner, transfer, index, count, total_bytes }, &payload[CHUNK_HEADER_BYTES..]))
    }

    /// The payload of a `chunk` frame: this header, then `data`.
    #[must_use]
    pub fn write(&self, data: &[u8]) -> Vec<u8> {
        let mut payload = Vec::with_capacity(CHUNK_HEADER_BYTES + data.len());
        payload.push(self.inner.byte());
        payload.extend_from_slice(&self.transfer.to_be_bytes());
        payload.extend_from_slice(&self.index.to_be_bytes());
        payload.extend_from_slice(&self.count.to_be_bytes());
        payload.extend_from_slice(&self.total_bytes.to_be_bytes());
        payload.extend_from_slice(data);
        payload
    }
}

/// The 128 bits of the ULID `id`, or `None` when `id` is not a ULID (`ferrobase_data::is_ulid`). A document id is always
/// a ULID: the store refuses another id (`yjs::settle`).
#[must_use]
pub fn ulid_bytes(id: &RowId) -> Option<[u8; 16]> {
    let text = id.as_str();
    if !ferrobase_data::is_ulid(text) {
        return None;
    }
    let mut value: u128 = 0;
    for byte in text.bytes() {
        let digit = ULID_ALPHABET.iter().position(|letter| *letter == byte)?;
        // `is_ulid` holds the first character at 0 to 7 (3 bits): 3 + 25 × 5 = 128 bits, so no bit leaves the top.
        value = (value << 5) | u128::try_from(digit).ok()?;
    }
    Some(value.to_be_bytes())
}

/// The ULID text of 128 bits: 26 characters of Crockford base 32 in upper case. Each 16 bytes are a ULID.
#[must_use]
pub fn ulid_text(bytes: [u8; 16]) -> RowId {
    let value = u128::from_be_bytes(bytes);
    let text: String = (0..26_u32)
        .rev()
        .map(|place| {
            // The low 5 bits of each step: always an index of the alphabet.
            let digit = (value >> (5 * place)) & 0x1F;
            char::from(ULID_ALPHABET[usize::try_from(digit).unwrap_or(0)])
        })
        .collect();
    RowId::from(text)
}

/// The alphabet of a ULID: Crockford base 32.
const ULID_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The payload of a `state_reply`: `flags` (bit 0: read-only), `sv_len` (u32), the state vector, then the diff.
///
/// A state vector has one entry for each client of the document; the decode limits hold it far below 4 GiB, so its
/// length always fits `sv_len` (a longer one is written as `u32::MAX` and the receiver refuses the reply).
#[must_use]
pub fn state_reply_payload(read_only: bool, state_vector: &[u8], diff: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(5 + state_vector.len() + diff.len());
    payload.push(u8::from(read_only));
    payload.extend_from_slice(&u32::try_from(state_vector.len()).unwrap_or(u32::MAX).to_be_bytes());
    payload.extend_from_slice(state_vector);
    payload.extend_from_slice(diff);
    payload
}

/// The parts of a `state_reply` payload ([`read_state_reply`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateReply<'a> {
    /// Bit 0 of `flags`: the connection may read and not edit.
    pub read_only: bool,
    /// The server's state vector (v1).
    pub state_vector: &'a [u8],
    /// The diff (a v1 update).
    pub diff: &'a [u8],
}

/// Reads a `state_reply` payload.
///
/// # Errors
/// [`WireError::Payload`] for a payload shorter than 5 bytes, a flag bit other than bit 0 (each is 0 in protocol 8), or
/// an `sv_len` past the end.
pub fn read_state_reply(payload: &[u8]) -> Result<StateReply<'_>, WireError> {
    let wrong = WireError::Payload("state_reply");
    let (Some(&flags), Some(sv_len)) = (payload.first(), u32_at(payload, 1)) else { return Err(wrong) };
    if flags & !1 != 0 {
        return Err(wrong);
    }
    let end = usize::try_from(sv_len).ok().and_then(|length| length.checked_add(5)).ok_or(wrong.clone())?;
    let (Some(state_vector), Some(diff)) = (payload.get(5..end), payload.get(end..)) else { return Err(wrong) };
    Ok(StateReply { read_only: flags & 1 == 1, state_vector, diff })
}

/// The payload of an `ack`: `doc_seq`.
#[must_use]
pub fn ack_payload(doc_seq: u64) -> [u8; ACK_BYTES] {
    doc_seq.to_be_bytes()
}

/// Reads the `doc_seq` of an `ack` payload.
///
/// # Errors
/// [`WireError::Payload`] for a payload of another length than 8.
pub fn read_ack(payload: &[u8]) -> Result<u64, WireError> {
    let bytes: [u8; ACK_BYTES] = payload.try_into().map_err(|_| WireError::Payload("ack"))?;
    Ok(u64::from_be_bytes(bytes))
}

/// The payload of a `chunk_ack`: `transfer`, then `index`.
#[must_use]
pub fn chunk_ack_payload(transfer: u32, index: u32) -> [u8; CHUNK_ACK_BYTES] {
    let mut payload = [0; CHUNK_ACK_BYTES];
    payload[..4].copy_from_slice(&transfer.to_be_bytes());
    payload[4..].copy_from_slice(&index.to_be_bytes());
    payload
}

/// Reads the `transfer` and `index` of a `chunk_ack` payload.
///
/// # Errors
/// [`WireError::Payload`] for a payload of another length than 8.
pub fn read_chunk_ack(payload: &[u8]) -> Result<(u32, u32), WireError> {
    let wrong = || WireError::Payload("chunk_ack");
    if payload.len() != CHUNK_ACK_BYTES {
        return Err(wrong());
    }
    Ok((u32_at(payload, 0).ok_or_else(wrong)?, u32_at(payload, 4).ok_or_else(wrong)?))
}

/// The payload of an `error` or a `closed` frame: UTF-8 JSON `{"code": …, "message": …}`.
#[must_use]
pub fn error_payload(code: &str, message: &str) -> Vec<u8> {
    serde_json::json!({ "code": code, "message": message }).to_string().into_bytes()
}
