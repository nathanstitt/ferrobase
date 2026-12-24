//! Log delivery of `serve` (part 1e-4).
//!
//! The crate turns each `tracing` event into a [`line::Line`]: the level, the real target, the message, the fields,
//! the spans and the request id (ruling 1 and 2 of the plan). The delivery layer keeps the lines in the log database
//! ([`database`], [`layer`]); later parts of the crate send the warnings, the errors and the panics to Sentry. Of the
//! workspace it depends on `ferrobase-data` and `ferrobase-spawn` only.
//!
//! In a shard (plan 9-1, ruling 16 as the controller changed it in Task 4a), the process has one subscriber with a
//! routing layer ([`route`]): each app has its own delivery and its own `org` span ([`OrgDispatch`]), and the helpers of
//! [`spawn`](mod@spawn) (the crate `ferrobase-spawn`, exported here again) keep the current span in each task and thread that our
//! code starts.

pub mod database;
pub mod filter;
pub mod held;
pub mod layer;
pub mod line;
pub mod read;
pub mod route;
pub mod sentry;
#[cfg(feature = "test-support")]
pub mod test_support;

/// The spawn helpers (the crate `ferrobase-spawn`).
pub use ferrobase_spawn as spawn;
pub use ferrobase_spawn::{
    ThreadBuilder, carry, spawn, spawn_blocking, spawn_blocking_on, spawn_detached, spawn_detached_on, spawn_in, spawn_on, spawn_scoped,
    spawn_thread, thread,
};
pub use route::{LogRoutes, ORG_TARGET, OrgDispatch};
