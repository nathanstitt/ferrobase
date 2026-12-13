//! Log delivery of `serve` (part 1e-4).
//!
//! The crate turns each `tracing` event into a [`line::Line`]: the level, the real target, the message, the fields,
//! the spans and the request id (ruling 1 and 2 of the plan). Later parts of the crate keep the lines in the log
//! database and send the warnings, the errors and the panics to Sentry. Of the workspace it depends on
//! `ferrobase-data` only.

// Until the layer of Task 2 uses the builders of a line, only the test support does.
#[cfg_attr(not(feature = "test-support"), expect(dead_code, reason = "the layer of Task 2 uses the builders of a line"))]
pub mod line;
#[cfg(feature = "test-support")]
pub mod test_support;
