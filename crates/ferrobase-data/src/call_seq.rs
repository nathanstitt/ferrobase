//! The record of one call of a function. It is here, below each crate that calls a function, so that the caller of the
//! call service can hold it beside the call: a call that panicked still tells what it committed.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The record of one call: its commit sequence, the largest sequence of each commit that the call made (spec 8.2 step 7),
/// and the mark of a caller that a recheck found gone. The call and its caller each hold an `Arc` of it, so it is no state
/// of the process. Each sequence that it records is one of a commit that the writer published, so the hub sends the commit
/// frame of it to each connection.
#[derive(Debug, Default)]
pub struct CallSeq {
    seq: AtomicU64,
    caller_gone: AtomicBool,
}

impl CallSeq {
    /// A record with no commit.
    #[must_use]
    pub fn new() -> CallSeq {
        CallSeq::default()
    }

    /// Records the sequence of a commit of the call.
    pub fn record(&self, seq: u64) {
        self.seq.fetch_max(seq, Ordering::SeqCst);
    }

    /// The largest sequence recorded; `None` when the call made no commit. A commit never has the sequence 0.
    #[must_use]
    pub fn get(&self) -> Option<u64> {
        match self.seq.load(Ordering::SeqCst) {
            0 => None,
            seq => Some(seq),
        }
    }

    /// Marks the caller of the call as gone: a recheck before a write found that its session ended.
    pub fn mark_caller_gone(&self) {
        self.caller_gone.store(true, Ordering::SeqCst);
    }

    /// True when a recheck of the call found its caller gone ([`CallSeq::mark_caller_gone`]).
    #[must_use]
    pub fn caller_gone(&self) -> bool {
        self.caller_gone.load(Ordering::SeqCst)
    }
}
