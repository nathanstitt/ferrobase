//! Chunked transfers of Yjs frames (spec 2d section 12.4): the reassembly of one inbound transfer ([`Reassembly`]) under
//! a budget of the whole hub ([`ReassemblyBudget`]), and the sender of an outbound one with its window ([`ChunkSender`]).
//!
//! The rules of a transfer:
//! - `total_bytes` of one transfer is at most `yjs.maxTransferBytes`: over it is [`ChunkError::TooLarge`]
//!   (`transfer_too_large`).
//! - The chunks come in order, from index 0, each with the `count`, `total_bytes`, transfer and inner kind of the first;
//!   each holds 1 to `yjs.chunkBytes` bytes, and the data of all chunks is exactly `total_bytes`. Else
//!   [`ChunkError::Order`] (`transfer_order`).
//! - A transfer reserves its `total_bytes` from the budget at its first chunk and gives them back when it is dropped (done,
//!   refused or stalled). A transfer that does not fit is [`ChunkError::Busy`] (`server_busy`).
//! - A transfer with no chunk for `yjs.transferIdleMs` is stalled ([`Reassembly::stalled`]); the caller drops it and sends
//!   `transfer_order`.
//!
//! The clock is the caller's: each call takes `now`, so a test moves it with no wait.
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;

use crate::{
    limits::YjsLimits,
    yjs_wire::{ChunkHeader, FrameKind, YjsFrame},
};

/// The bytes of all reassembly buffers of one hub (`yjs.reassemblyBytes`). Each [`Reassembly`] reserves its
/// `total_bytes` here at its start and gives them back when it is dropped. The hub owns one (no process-wide state).
#[derive(Debug)]
pub struct ReassemblyBudget {
    limit: u64,
    used: Mutex<u64>,
}

impl ReassemblyBudget {
    /// A budget of `limit` bytes, with none used.
    #[must_use]
    pub fn new(limit: u64) -> ReassemblyBudget {
        ReassemblyBudget { limit, used: Mutex::new(0) }
    }

    /// The bytes that the transfers hold now.
    #[must_use]
    pub fn used(&self) -> u64 {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The bytes of the budget.
    #[must_use]
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// Takes `bytes` and returns true, or returns false and takes nothing when they do not fit.
    fn take(&self, bytes: u64) -> bool {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        match used.checked_add(bytes) {
            Some(after) if after <= self.limit => {
                *used = after;
                true
            }
            _ => false,
        }
    }

    /// Gives back `bytes` that [`ReassemblyBudget::take`] took.
    fn give(&self, bytes: u64) {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        *used = used.saturating_sub(bytes);
    }
}

/// Why a chunk or a transfer is refused. The caller drops the transfer; the socket stays open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ChunkError {
    /// `total_bytes` is over `yjs.maxTransferBytes`, or the payload of a sender needs more than `u32::MAX` chunks.
    #[error("the transfer is larger than the server takes")]
    TooLarge,
    /// A chunk out of order, a changed header, a chunk of no data or too much data, a second transfer for the same
    /// document, or a stalled transfer.
    #[error("the chunk does not follow the transfer")]
    Order,
    /// The reassembly buffers of the hub are full: the client tries again after its back-off.
    #[error("the server holds too many transfers now")]
    Busy,
}

impl ChunkError {
    /// The code of the binary `error` frame (spec 24).
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            ChunkError::TooLarge => "transfer_too_large",
            ChunkError::Order => "transfer_order",
            ChunkError::Busy => "server_busy",
        }
    }
}

/// One inbound transfer of one document of one connection. It holds its `total_bytes` of the budget until it is dropped.
#[derive(Debug)]
pub struct Reassembly {
    first: ChunkHeader,
    chunk_bytes: usize,
    idle: Duration,
    next: u32,
    received: u64,
    buffer: Vec<u8>,
    last: Duration,
    /// The transfer is whole, or a chunk was refused: each later chunk is `Order`.
    done: bool,
    budget: Arc<ReassemblyBudget>,
    reserved: u64,
}

/// True for the two kinds that a chunk may carry (spec 12.2).
fn chunked_kind(kind: FrameKind) -> bool {
    matches!(kind, FrameKind::Update | FrameKind::StateReply)
}

impl Reassembly {
    /// Starts the transfer of `header`, the header of its first chunk (index 0), at `now`. The data of that chunk goes in
    /// with [`Reassembly::push`].
    ///
    /// # Errors
    /// [`ChunkError::TooLarge`] for `total_bytes` over `max_transfer_bytes`; [`ChunkError::Order`] for an index that is
    /// not 0, a count of 0, a count larger than `total_bytes` (a chunk holds at least one byte) or a `total_bytes` that
    /// `count` chunks of `chunk_bytes` cannot hold; [`ChunkError::Busy`] when the budget cannot hold `total_bytes`.
    pub fn start(
        header: &ChunkHeader,
        limits: &YjsLimits,
        budget: &Arc<ReassemblyBudget>,
        now: Duration,
    ) -> Result<Reassembly, ChunkError> {
        if header.total_bytes > limits.max_transfer_bytes {
            return Err(ChunkError::TooLarge);
        }
        let count = u64::from(header.count);
        let room = count.saturating_mul(u64::try_from(limits.chunk_bytes).unwrap_or(u64::MAX));
        let fits = header.index == 0 && count > 0 && count <= header.total_bytes && header.total_bytes <= room;
        if !fits || !chunked_kind(header.inner) {
            return Err(ChunkError::Order);
        }
        if !budget.take(header.total_bytes) {
            return Err(ChunkError::Busy);
        }
        Ok(Reassembly {
            first: *header,
            chunk_bytes: limits.chunk_bytes,
            idle: limits.transfer_idle,
            next: 0,
            received: 0,
            buffer: Vec::new(),
            last: now,
            done: false,
            budget: Arc::clone(budget),
            reserved: header.total_bytes,
        })
    }

    /// Adds the chunk of `header` with `data` at `now`. `Some` holds the whole inner payload after the last chunk.
    ///
    /// # Errors
    /// [`ChunkError::Order`] for a header whose inner kind, transfer, count or `total_bytes` differs from the first, an
    /// index that is not the next, data of 0 bytes or more than `chunk_bytes`, data past `total_bytes`, a last chunk that
    /// leaves the payload short, or a chunk after the last.
    pub fn push(&mut self, header: &ChunkHeader, data: &[u8], now: Duration) -> Result<Option<Vec<u8>>, ChunkError> {
        let result = self.take_chunk(header, data, now);
        if result.is_err() {
            self.done = true;
        }
        result
    }

    /// The checks and the copy of [`Reassembly::push`].
    fn take_chunk(&mut self, header: &ChunkHeader, data: &[u8], now: Duration) -> Result<Option<Vec<u8>>, ChunkError> {
        let first = &self.first;
        let same = header.inner == first.inner
            && header.transfer == first.transfer
            && header.count == first.count
            && header.total_bytes == first.total_bytes;
        if self.done || !same || header.index != self.next || data.is_empty() || data.len() > self.chunk_bytes {
            return Err(ChunkError::Order);
        }
        let received = self.received.checked_add(u64::try_from(data.len()).map_err(|_| ChunkError::Order)?).ok_or(ChunkError::Order)?;
        let last = header.index.checked_add(1) == Some(first.count);
        if received > first.total_bytes || (last && received != first.total_bytes) {
            return Err(ChunkError::Order);
        }
        // The buffer grows by doubling up to the total, so a sender that names a large total and stops after a small
        // chunk holds little memory; the budget still counts the whole total. `with_capacity` gives exactly the capacity
        // that it is asked for (`reserve_exact` may give more), so the buffer never holds more than the total.
        let needed = usize::try_from(received).map_err(|_| ChunkError::Order)?;
        if self.buffer.capacity() < needed {
            let total = usize::try_from(first.total_bytes).map_err(|_| ChunkError::Order)?;
            let target = self.buffer.capacity().saturating_mul(2).max(needed).min(total);
            let mut grown = Vec::with_capacity(target);
            grown.extend_from_slice(&self.buffer);
            self.buffer = grown;
        }
        self.buffer.extend_from_slice(data);
        self.received = received;
        self.next = self.next.saturating_add(1);
        self.last = now;
        if last {
            self.done = true;
            return Ok(Some(std::mem::take(&mut self.buffer)));
        }
        Ok(None)
    }

    /// True when no chunk came for `yjs.transferIdleMs` (from `last`, the time of the start or of the last chunk).
    #[must_use]
    pub fn stalled(&self, now: Duration) -> bool {
        now.saturating_sub(self.last) >= self.idle
    }

    /// The transfer number of the sender.
    #[must_use]
    pub fn transfer(&self) -> u32 {
        self.first.transfer
    }

    /// The `total_bytes` of the transfer: the bytes that it holds of the budget.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.reserved
    }

    /// The bytes of the transfer that its buffer has no room for yet. The buffer grows by doubling, so its capacity can
    /// be more than the bytes that came: the room that it holds already is not counted again (re-review 3 M2).
    #[must_use]
    pub fn remaining(&self) -> u64 {
        let held = u64::try_from(self.buffer.capacity()).unwrap_or(u64::MAX).max(self.received);
        self.reserved.saturating_sub(held)
    }

    /// The time of the start or of the last chunk: the transfer is stalled at this time plus `yjs.transferIdleMs`.
    #[must_use]
    pub fn last_chunk_at(&self) -> Duration {
        self.last
    }
}

impl Drop for Reassembly {
    fn drop(&mut self) {
        self.budget.give(self.reserved);
    }
}

/// The sender of one chunked frame: it splits the payload into chunks of `yjs.chunkBytes` and sends at most
/// `yjs.chunkWindow` of them with no `chunk_ack`.
#[derive(Debug)]
pub struct ChunkSender {
    inner: FrameKind,
    document: [u8; 16],
    seq: u64,
    transfer: u32,
    payload: Bytes,
    chunk_bytes: usize,
    window: u32,
    count: u32,
    next: u32,
    acked: u32,
}

impl ChunkSender {
    /// The sender of `payload`, the payload of a frame of the kind `inner` (`update` or `state_reply`) with `seq`, for
    /// `document`, as the transfer `transfer`.
    ///
    /// # Errors
    /// [`ChunkError::Order`] for an empty payload or an inner kind that is not `update` or `state_reply`;
    /// [`ChunkError::TooLarge`] for a payload of more than `u32::MAX` chunks.
    pub fn new(
        inner: FrameKind,
        document: [u8; 16],
        seq: u64,
        transfer: u32,
        payload: Bytes,
        limits: &YjsLimits,
    ) -> Result<ChunkSender, ChunkError> {
        let chunk_bytes = limits.chunk_bytes;
        if !chunked_kind(inner) || payload.is_empty() || chunk_bytes == 0 {
            return Err(ChunkError::Order);
        }
        let count = u32::try_from(payload.len().div_ceil(chunk_bytes)).map_err(|_| ChunkError::TooLarge)?;
        // A window of 0 would send nothing: the settings hold it at 1 or more, and so does this.
        let window = u32::try_from(limits.chunk_window).unwrap_or(u32::MAX).max(1);
        Ok(ChunkSender { inner, document, seq, transfer, payload, chunk_bytes, window, count, next: 0, acked: 0 })
    }

    /// The next `chunk` frame, or `None` when all are sent or the window is full.
    pub fn next_frame(&mut self) -> Option<YjsFrame> {
        if self.next >= self.count || self.in_flight() >= self.window {
            return None;
        }
        let start = usize::try_from(self.next).ok()?.checked_mul(self.chunk_bytes)?;
        let end = start.saturating_add(self.chunk_bytes).min(self.payload.len());
        let header = ChunkHeader {
            inner: self.inner,
            transfer: self.transfer,
            index: self.next,
            count: self.count,
            total_bytes: u64::try_from(self.payload.len()).ok()?,
        };
        let payload = header.write(self.payload.get(start..end)?);
        self.next = self.next.saturating_add(1);
        Some(YjsFrame { kind: FrameKind::Chunk, document: self.document, seq: self.seq, payload: Bytes::from(payload) })
    }

    /// Takes a `chunk_ack`: chunks up to `index` came in order. An ack below an earlier one changes nothing.
    ///
    /// # Errors
    /// [`ChunkError::Order`] for another transfer, or an index of a chunk that was not sent.
    pub fn ack(&mut self, transfer: u32, index: u32) -> Result<(), ChunkError> {
        if transfer != self.transfer || index >= self.next {
            return Err(ChunkError::Order);
        }
        self.acked = self.acked.max(index.saturating_add(1));
        Ok(())
    }

    /// The chunks that are sent and not acknowledged.
    #[must_use]
    pub fn in_flight(&self) -> u32 {
        self.next.saturating_sub(self.acked)
    }

    /// The number of chunks of the transfer.
    #[must_use]
    pub fn count(&self) -> u32 {
        self.count
    }

    /// True when the receiver acknowledged each chunk.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.acked == self.count
    }

    /// The transfer number.
    #[must_use]
    pub fn transfer(&self) -> u32 {
        self.transfer
    }
}
