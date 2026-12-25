//! The integration tests of `ferrobase-router`: one test binary, with one module for each test file. Run one file with
//! `cargo test -p ferrobase-router --test integration <file>::`.

mod admin;
mod builds;
// The helpers that the test files share.
mod common;
mod end_to_end;
mod front;
mod helper;
mod hostnames;
mod idle;
mod mail_domains;
mod mail_front;
mod mail_mx;
mod moves;
mod open;
mod org_events;
mod org_files;
mod org_ops;
mod outside_core;
mod rollout;
mod root_harness;
mod root_uid;
mod settings;
mod store;
mod supervise;
mod tls;
