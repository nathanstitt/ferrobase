//! The output buffer of one connection (spec 8.7): the bytes of `ctx.write` that the socket did not take yet. Each byte
//! in it is reserved from the byte budget.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{Notify, watch};

use super::budget::{ByteBudget, Reserved};

/// The most bytes in the output buffer of one connection (spec 8.10).
pub const OUTPUT_BYTES: usize = 256 * 1024;

/// The bytes in the buffer and their reservation.
#[derive(Debug)]
struct Queue {
    bytes: VecDeque<u8>,
    reserved: Reserved,
}

/// The output of one connection: bytes queued, at most [`OUTPUT_BYTES`], each reserved from the budget.
#[derive(Debug)]
pub struct Output {
    budget: Arc<ByteBudget>,
    queue: Mutex<Queue>,
    /// Wakes the writers when the socket took bytes or the connection ended.
    room: Notify,
    /// Wakes the socket side when bytes come.
    ready: Notify,
    /// True when the connection ended: a write gives `Gone`.
    gone: watch::Sender<bool>,
    /// One write at a time, so the bytes of two writes never mix and the room that a write sees stays its own.
    writing: tokio::sync::Mutex<()>,
    #[cfg(feature = "test-support")]
    waiting: watch::Sender<usize>,
}

impl Output {
    /// An empty output whose bytes are reserved from `budget`.
    #[must_use]
    pub fn new(budget: Arc<ByteBudget>) -> Output {
        let reserved = Reserved::none(&budget);
        Output {
            budget,
            queue: Mutex::new(Queue { bytes: VecDeque::new(), reserved }),
            room: Notify::new(),
            ready: Notify::new(),
            gone: watch::channel(false).0,
            writing: tokio::sync::Mutex::new(()),
            #[cfg(feature = "test-support")]
            waiting: watch::channel(0).0,
        }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of at most `most` bytes from the front of the buffer.
    pub(crate) fn front(&self, most: usize) -> Vec<u8> {
        let queue = self.queue();
        let (first, _) = queue.bytes.as_slices();
        first[..first.len().min(most)].to_vec()
    }

    /// True when the buffer holds no byte.
    pub(crate) fn is_empty(&self) -> bool {
        self.queue().bytes.is_empty()
    }

    /// Removes the `count` bytes that the socket took, gives their reservation back, and wakes the writers.
    pub(crate) fn consume(&self, count: usize) {
        {
            let mut queue = self.queue();
            let count = count.min(queue.bytes.len());
            queue.bytes.drain(..count);
            let left = queue.bytes.len();
            queue.reserved.keep(left);
        }
        self.room.notify_waiters();
    }

    /// Waits until the buffer holds a byte.
    pub(crate) async fn wait_ready(&self) {
        while self.is_empty() {
            // `notify_one` keeps a permit, so a byte that comes between the check and the wait is not missed.
            self.ready.notified().await;
        }
    }

    /// Ends the output: the bytes and their reservation go, and each write gives `Gone` from now on.
    pub(crate) fn end(&self) {
        self.gone.send_replace(true);
        {
            let mut queue = self.queue();
            queue.bytes = VecDeque::new();
            queue.reserved.keep(0);
        }
        self.room.notify_waiters();
    }

    /// Puts `bytes` in the buffer, in pieces that fit the room of the buffer; each piece is reserved from the budget
    /// first. It waits while the buffer is full or the budget has no free byte. A piece waits for one byte only and
    /// then takes the bytes that are free, so a large write does not take each freed byte before a small read.
    async fn write(&self, bytes: &[u8]) -> Result<(), WriteError> {
        let _one = self.writing.lock().await;
        let mut gone = self.gone.subscribe();
        let mut rest = bytes;
        while !rest.is_empty() {
            let room = self.room().await?;
            let want = rest.len().min(room);
            let mut reserved = tokio::select! {
                biased;
                _ = gone.wait_for(|gone| *gone) => return Err(WriteError::Gone),
                reserved = self.budget.reserve(1) => reserved,
            };
            if reserved.bytes() > 0 {
                reserved.merge(self.budget.try_reserve_up_to(want - 1));
            }
            let piece = reserved.bytes();
            if piece == 0 {
                // A budget of no byte never takes a byte: the write waits until the connection ends.
                let _ = gone.wait_for(|gone| *gone).await;
                return Err(WriteError::Gone);
            }
            {
                let mut queue = self.queue();
                if *self.gone.borrow() {
                    return Err(WriteError::Gone);
                }
                queue.bytes.extend(&rest[..piece]);
                queue.reserved.merge(reserved);
            }
            self.ready.notify_one();
            rest = &rest[piece..];
        }
        Ok(())
    }

    /// Waits until the buffer has room, and gives the room.
    async fn room(&self) -> Result<usize, WriteError> {
        loop {
            let notified = self.room.notified();
            tokio::pin!(notified);
            // The wait is registered before the check, so a `notify_waiters` between the two is not missed.
            notified.as_mut().enable();
            {
                let queue = self.queue();
                if *self.gone.borrow() {
                    return Err(WriteError::Gone);
                }
                let room = OUTPUT_BYTES.saturating_sub(queue.bytes.len());
                if room > 0 {
                    return Ok(room);
                }
            }
            let _waiting = self.wait_mark();
            notified.await;
        }
    }

    #[cfg(feature = "test-support")]
    fn wait_mark(&self) -> WaitMark<'_> {
        self.waiting.send_modify(|count| *count += 1);
        WaitMark(Some(&self.waiting))
    }

    #[cfg(not(feature = "test-support"))]
    fn wait_mark(&self) -> WaitMark<'_> {
        WaitMark(None)
    }
}

/// Counts one write that waits for room, until it drops (the probe of feature `test-support`; else it holds nothing).
struct WaitMark<'a>(Option<&'a watch::Sender<usize>>);

impl Drop for WaitMark<'_> {
    fn drop(&mut self) {
        if let Some(waiting) = self.0 {
            waiting.send_modify(|count| *count = count.saturating_sub(1));
        }
    }
}

/// Why a write has no effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    /// The connection is gone.
    #[error("the connection is gone")]
    Gone,
}

/// The handle of the output buffer of one connection, for `ctx.write`.
#[derive(Debug, Clone)]
pub struct Writer {
    output: Arc<Output>,
}

impl Writer {
    /// A writer for `output`.
    #[must_use]
    pub fn new(output: Arc<Output>) -> Writer {
        Writer { output }
    }

    /// Waits until the bytes are in the buffer (spec 8.7): when the buffer or the budget is full, it waits until the
    /// socket takes bytes.
    ///
    /// # Errors
    /// `Gone` when the connection is gone.
    pub async fn write(&self, bytes: &[u8]) -> Result<(), WriteError> {
        self.output.write(bytes).await
    }

    /// The writes that wait for room in the buffer (feature `test-support`): a test knows then that the buffer is full.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn waiting(&self) -> watch::Receiver<usize> {
        self.output.waiting.subscribe()
    }

    /// A writer whose output no socket reads, and the [`Recorder`] that takes its bytes (feature `test-support`): the
    /// tests of the server code side see what a call wrote. The bytes are reserved from `budget`, as on a connection.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn recording(budget: Arc<ByteBudget>) -> (Writer, Recorder) {
        let output = Arc::new(Output::new(budget));
        (Writer { output: output.clone() }, Recorder { output })
    }
}

/// The reader of the output of [`Writer::recording`] (feature `test-support`).
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct Recorder {
    output: Arc<Output>,
}

#[cfg(feature = "test-support")]
impl Recorder {
    /// Takes each byte that is in the buffer now; their reservation goes back to the budget.
    #[must_use]
    pub fn take(&self) -> Vec<u8> {
        let mut taken = Vec::new();
        while !self.output.is_empty() {
            let piece = self.output.front(usize::MAX);
            self.output.consume(piece.len());
            taken.extend(piece);
        }
        taken
    }

    /// Ends the output, as the end of a connection does: each write gives `Gone` from now on.
    pub fn end(&self) {
        self.output.end();
    }
}
