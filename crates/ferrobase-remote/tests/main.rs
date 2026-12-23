//! The integration tests of `ferrobase-remote`: one test binary, with one module for each test file. Run one file with
//! `cargo test -p ferrobase-remote --test integration <file>::`.

use std::time::Duration;

mod fake_server;
mod support;

mod contexts;
mod data_commands;
mod deps;
mod http;
mod login;
mod output;
mod store;
mod usage;

/// The longest wait of a test for an event that must come; reached on a failure path only (the `HANG_GUARD` of
/// `ferrobase_sync::test_support`, which this crate cannot depend on).
pub const HANG_GUARD: Duration = Duration::from_secs(60);
