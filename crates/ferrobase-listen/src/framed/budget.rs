//! The byte budget that all connections of the JS listeners share (`listeners.bufferMb`, spec 8.10): the bytes of the
//! frames and of the output buffers that Rust holds.
use std::sync::Arc;

use tokio::sync::Semaphore;

/// The bytes of frames and output buffers of all connections (`listeners.bufferMb`).
#[derive(Debug)]
pub struct ByteBudget {
    bytes: Semaphore,
    capacity: usize,
    #[cfg(feature = "test-support")]
    waiting: tokio::sync::watch::Sender<usize>,
}

impl ByteBudget {
    /// A budget of `bytes`. A budget larger than a tokio semaphore can hold is cut to that size.
    #[must_use]
    pub fn new(bytes: usize) -> Arc<ByteBudget> {
        let capacity = bytes.min(Semaphore::MAX_PERMITS);
        Arc::new(ByteBudget {
            bytes: Semaphore::new(capacity),
            capacity,
            #[cfg(feature = "test-support")]
            waiting: tokio::sync::watch::channel(0).0,
        })
    }

    /// The size of the budget.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The bytes that no reservation holds.
    #[must_use]
    pub fn free(&self) -> usize {
        self.bytes.available_permits()
    }

    /// Reserves `n` bytes; it waits until they are free. `n` above the capacity is cut to the capacity.
    pub async fn reserve(self: &Arc<Self>, n: usize) -> Reserved {
        let n = n.min(self.capacity).min(MOST);
        if !self.try_take(n) {
            let _waiting = self.wait_mark();
            self.take(n).await;
        }
        Reserved { budget: self.clone(), bytes: n }
    }

    /// Reserves at most `most` of the bytes that are free now, with no wait; it can give no byte.
    #[must_use]
    pub fn try_reserve_up_to(self: &Arc<Self>, most: usize) -> Reserved {
        let ready = self.free().min(most).min(MOST);
        let bytes = if ready > 0 && self.try_take(ready) { ready } else { 0 };
        Reserved { budget: self.clone(), bytes }
    }

    /// Takes `n` bytes when they are free now.
    fn try_take(&self, n: usize) -> bool {
        let Ok(count) = u32::try_from(n) else { return false };
        match self.bytes.try_acquire_many(count) {
            Ok(permit) => {
                // The bytes go back by `Reserved`, which can give back a part of them.
                permit.forget();
                true
            }
            Err(_) => false,
        }
    }

    /// Waits until `n` bytes are free and takes them.
    async fn take(&self, n: usize) {
        let Ok(count) = u32::try_from(n) else { return std::future::pending().await };
        match self.bytes.acquire_many(count).await {
            Ok(permit) => permit.forget(),
            // The budget never closes its semaphore; a closed one never gives a byte.
            Err(_) => std::future::pending().await,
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

    /// The reservations that wait for free bytes (feature `test-support`): a test knows then that a reader or a writer
    /// waits for the budget.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn waiting(&self) -> tokio::sync::watch::Receiver<usize> {
        self.waiting.subscribe()
    }

    fn give_back(&self, bytes: usize) {
        if bytes > 0 {
            self.bytes.add_permits(bytes);
        }
    }
}

/// The most bytes of one reservation: the permits of one acquire of a tokio semaphore are a `u32`.
const MOST: usize = u32::MAX as usize;

/// Counts one reservation that waits, until it drops (the probe of feature `test-support`; else it holds nothing).
struct WaitMark<'a>(Option<&'a tokio::sync::watch::Sender<usize>>);

impl Drop for WaitMark<'_> {
    fn drop(&mut self) {
        if let Some(waiting) = self.0 {
            waiting.send_modify(|count| *count = count.saturating_sub(1));
        }
    }
}

/// Bytes reserved from a [`ByteBudget`]. They go back to the budget when the reservation drops.
#[derive(Debug)]
pub struct Reserved {
    budget: Arc<ByteBudget>,
    bytes: usize,
}

impl Reserved {
    /// A reservation of no byte.
    #[must_use]
    pub fn none(budget: &Arc<ByteBudget>) -> Reserved {
        Reserved { budget: budget.clone(), bytes: 0 }
    }

    /// The bytes of the reservation.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Adds the bytes of `other` to this reservation. A reservation of another budget is not added: it drops, and its
    /// bytes go back to its own budget.
    pub fn merge(&mut self, mut other: Reserved) {
        if Arc::ptr_eq(&self.budget, &other.budget) {
            self.bytes += std::mem::take(&mut other.bytes);
        }
    }

    /// Moves at most `count` bytes of this reservation to a new one.
    #[must_use]
    pub fn split(&mut self, count: usize) -> Reserved {
        let count = count.min(self.bytes);
        self.bytes -= count;
        Reserved { budget: self.budget.clone(), bytes: count }
    }

    /// Keeps at most `keep` bytes and gives the rest back to the budget.
    pub fn keep(&mut self, keep: usize) {
        if keep < self.bytes {
            self.budget.give_back(self.bytes - keep);
            self.bytes = keep;
        }
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.budget.give_back(self.bytes);
    }
}
