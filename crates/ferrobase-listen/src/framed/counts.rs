//! The counts of the framed connections that closed, by reason (ruling 24).
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;

/// Why a connection closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseReason {
    /// The peer closed.
    Peer,
    /// The server code asked for the close.
    Close,
    /// The idle limit.
    Idle,
    /// A frame took too long.
    FrameSlow,
    /// A frame was over its limit.
    FrameTooLarge,
    /// A swap of the generation.
    Swap,
    /// A stop of the listener.
    Stop,
    /// A call threw, ran over a limit, or gave a wrong result.
    CallFailed,
    /// The session of the server code ended.
    SessionEnded,
    /// No call place came in the wait (`listeners.waitMs`).
    Busy,
    /// The generation does not define the listener.
    NotDefined,
}

const REASONS: usize = 11;

impl CloseReason {
    /// The reason in the `debug` line of a close (spec 8.12).
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            CloseReason::Peer => "peer",
            CloseReason::Close => "close",
            CloseReason::Idle => "idle",
            CloseReason::FrameSlow => "frame_slow",
            CloseReason::FrameTooLarge => "frame_too_large",
            CloseReason::Swap => "swap",
            CloseReason::Stop => "stop",
            CloseReason::CallFailed => "call_failed",
            CloseReason::SessionEnded => "session_ended",
            CloseReason::Busy => "busy",
            CloseReason::NotDefined => "not_defined",
        }
    }

    fn index(self) -> usize {
        match self {
            CloseReason::Peer => 0,
            CloseReason::Close => 1,
            CloseReason::Idle => 2,
            CloseReason::FrameSlow => 3,
            CloseReason::FrameTooLarge => 4,
            CloseReason::Swap => 5,
            CloseReason::Stop => 6,
            CloseReason::CallFailed => 7,
            CloseReason::SessionEnded => 8,
            CloseReason::Busy => 9,
            CloseReason::NotDefined => 10,
        }
    }
}

/// The connections that closed, by reason, with a watch that tells tests of each new count.
#[derive(Debug)]
pub struct FramedCounts {
    closed: [AtomicU64; REASONS],
    changed: watch::Sender<u64>,
}

impl Default for FramedCounts {
    fn default() -> Self {
        FramedCounts::new()
    }
}

impl FramedCounts {
    /// Counts that are all zero.
    #[must_use]
    pub fn new() -> FramedCounts {
        FramedCounts { closed: std::array::from_fn(|_| AtomicU64::new(0)), changed: watch::channel(0).0 }
    }

    /// The connections that closed for `reason`.
    #[must_use]
    pub fn closed(&self, reason: CloseReason) -> u64 {
        self.closed.get(reason.index()).map_or(0, |count| count.load(Ordering::SeqCst))
    }

    /// A watch of the number of closes in all; it changes at each close.
    #[must_use]
    pub fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Counts one close for `reason`.
    pub fn add(&self, reason: CloseReason) {
        if let Some(count) = self.closed.get(reason.index()) {
            count.fetch_add(1, Ordering::SeqCst);
        }
        self.changed.send_modify(|total| *total += 1);
    }
}
