//! Log delivery of `serve` (part 1e-4).
//!
//! The crate turns each `tracing` event into a [`line::Line`]: the level, the real target, the message, the fields,
//! the spans and the request id (ruling 1 and 2 of the plan). The delivery layer keeps the lines in the log database
//! ([`database`], [`layer`]); later parts of the crate send the warnings, the errors and the panics to Sentry. Of the
//! workspace it depends on `ferrobase-data` only.

pub mod database;
pub mod filter;
pub mod layer;
pub mod line;
pub mod read;
pub mod sentry;
#[cfg(feature = "test-support")]
pub mod test_support;
