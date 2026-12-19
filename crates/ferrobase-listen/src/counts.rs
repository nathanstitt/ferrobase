//! The counts of a listener.
use std::sync::atomic::{AtomicU64, Ordering};

/// What a listener did so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListenerCounts {
    /// The connections that are open now.
    pub open: usize,
    /// The connections that the caps and the throttle admitted.
    pub accepted: u64,
    /// The connections that the cap of the listener refused.
    pub refused_open: u64,
    /// The connections that the cap of one peer address refused.
    pub refused_peer: u64,
    /// The connections that the throttle refused.
    pub refused_throttle: u64,
    /// The connections that the idle limit closed.
    pub closed_idle: u64,
    /// The connections whose TLS handshake failed or took too long.
    pub closed_handshake: u64,
    /// The connections that the stop aborted after the grace time.
    pub closed_stop: u64,
    /// The bytes that a client sent before a STARTTLS handshake, which the layer dropped.
    pub dropped_before_tls: u64,
}

/// The counters that the tasks of a listener share. `open` is read from the cap.
#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) accepted: AtomicU64,
    pub(crate) refused_open: AtomicU64,
    pub(crate) refused_peer: AtomicU64,
    pub(crate) refused_throttle: AtomicU64,
    pub(crate) closed_idle: AtomicU64,
    pub(crate) closed_handshake: AtomicU64,
    pub(crate) closed_stop: AtomicU64,
    pub(crate) dropped_before_tls: AtomicU64,
}

impl Counters {
    /// Adds one to `counter`.
    pub(crate) fn add(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Adds `count` to `counter`.
    pub(crate) fn add_many(counter: &AtomicU64, count: usize) {
        counter.fetch_add(u64::try_from(count).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// The counts now, with `open` connections.
    pub(crate) fn snapshot(&self, open: usize) -> ListenerCounts {
        let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        ListenerCounts {
            open,
            accepted: read(&self.accepted),
            refused_open: read(&self.refused_open),
            refused_peer: read(&self.refused_peer),
            refused_throttle: read(&self.refused_throttle),
            closed_idle: read(&self.closed_idle),
            closed_handshake: read(&self.closed_handshake),
            closed_stop: read(&self.closed_stop),
            dropped_before_tls: read(&self.dropped_before_tls),
        }
    }
}
