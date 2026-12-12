//! The `tracing` context of a call (docs/specs/2026-12-06-js-runtime-3-design.md, section 12.2, items 2 and 4).
//!
//! The caller of a call makes the span of the call (`ferrobase.guard`, `ferrobase.before`, `ferrobase.before_commit`,
//! `ferrobase.after`, `ferrobase.job`) and captures its `TraceContext` in that span: `CallStart::trace`. The runtime
//! thread enters the context at each turn of the call and leaves it at the end of the turn, so an event of server code
//! has the span of its call, and two calls that take turns on one shared thread never log in the span of the other.
//!
//! The type is the one of the data core, whose writer thread carries the context of each command too.
use std::time::Instant;

pub use ferrobase_data::TraceContext;

use crate::CallError;

/// The value of the field `package` of each span of a call in 3a.
pub(crate) const PACKAGE: &str = "app";

/// The end of a call, as its span records it: `outcome` and, for a time-out or a recreation, `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub(crate) outcome: &'static str,
    pub(crate) reason: Option<&'static str>,
}

impl Outcome {
    pub(crate) const OK: Outcome = Outcome { outcome: "ok", reason: None };
    pub(crate) const REJECTED: Outcome = Outcome { outcome: "rejected", reason: None };
    pub(crate) const ERROR: Outcome = Outcome { outcome: "error", reason: None };

    /// The outcome of a top-level call from its result.
    pub(crate) fn of_result(result: &Result<String, CallError>) -> Outcome {
        match result {
            Ok(_) => Outcome::OK,
            Err(error) => Outcome { outcome: error.outcome(), reason: error.reason() },
        }
    }
}

/// Records the end of a call on its span: `duration_us` from `started`, `outcome`, and `reason` when there is one.
pub(crate) fn record_end(span: &tracing::Span, started: Instant, outcome: Outcome) {
    let duration_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    span.record("duration_us", duration_us);
    span.record("outcome", outcome.outcome);
    if let Some(reason) = outcome.reason {
        span.record("reason", reason);
    }
}
