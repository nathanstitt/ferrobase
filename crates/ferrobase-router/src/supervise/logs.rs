//! The log lines of the shard processes (plan 9-2, rulings 16 and 18): each line of the output of a shard after its
//! ready line, the count of the lines that the limits dropped, and the line of a crash with the meaning of its code.
//! The limits of the lines are applied before they reach the router, by the one module `lines` (in the helper in
//! `Helper` mode, in the router in `Direct` mode).
use crate::lines::{ChildLine, Stream};

/// The exit code of a shard whose org stop failed, whose writer died, or whose kept runtimes passed their bound.
pub const EXIT_STOP_FAILED: i32 = 70;

/// The exit code of a shard that failed at its start.
pub const EXIT_START_FAILED: i32 = 1;

/// Writes one output event of the shard `shard` to the router's log: a line as `shard output`, a count of dropped
/// lines as one `warn`.
pub(crate) fn output(shard: &str, line: &ChildLine) {
    match line {
        ChildLine::Line { stream, text } => {
            let stream = match stream {
                Stream::Stdout => "stdout",
                Stream::Stderr => "stderr",
            };
            tracing::info!(shard = %shard, stream, text = %text, "shard output");
        }
        ChildLine::Dropped { count } => {
            tracing::warn!(shard = %shard, count, "shard output: the limits dropped lines");
        }
    }
}

/// The meaning of the exit code `code` of a shard (ruling 18).
#[must_use]
pub fn meaning(code: Option<i32>) -> &'static str {
    match code {
        Some(EXIT_STOP_FAILED) => "the stop of an org failed, a writer died, or the kept runtimes passed their bound",
        Some(EXIT_START_FAILED) => "a failure at the start of the shard",
        Some(0) => "the shard stopped by itself",
        Some(_) => "an exit code that the shard does not give",
        None => "a signal ended the shard",
    }
}
