//! Log delivery of `serve` (part 1e-4).
//!
//! The crate turns each `tracing` event into a [`line::Line`]: the level, the real target, the message, the fields,
//! the spans and the request id (ruling 1 and 2 of the plan). The delivery layer keeps the lines in the log database
//! ([`database`], [`layer`]); later parts of the crate send the warnings, the errors and the panics to Sentry. Of the
//! workspace it depends on `ferrobase-data` only.
//!
//! In a shard (plan 9-1, ruling 16 as the controller changed it in Task 4a), the process has one subscriber with a
//! routing layer ([`route`]): each app has its own delivery and its own `org` span ([`OrgDispatch`]), and the helpers of
//! [`spawn`] keep the current span in each task and thread that our code starts.

pub mod database;
pub mod filter;
pub mod layer;
pub mod line;
pub mod read;
pub mod route;
pub mod sentry;
pub mod spawn;
#[cfg(feature = "test-support")]
pub mod test_support;

pub use route::{LogRoutes, ORG_TARGET, OrgDispatch, org_dispatch};
pub use spawn::{ThreadBuilder, spawn, spawn_blocking, thread};
