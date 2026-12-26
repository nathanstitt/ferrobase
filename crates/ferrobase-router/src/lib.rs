//! The router of many orgs (plan 9-2): it keeps the orgs in its own control database, places each org on a shard
//! process (`ferrobase shard`), opens and parks orgs, and sends each request to the shard of its org.
//!
//! The router is outside the core: no core crate depends on it, it does not depend on the crate `ferrobase`, and no
//! core source names it (`tests/outside_core.rs`, ruling 2). It talks to a shard only through the types of
//! `ferrobase-shard-protocol`.

pub mod admin;
pub mod backups;
pub mod binaries;
pub mod build_key;
pub mod builds;
pub mod cgroup;
pub mod child;
mod create;
pub mod dns;
mod engine;
pub mod fds;
pub mod forms;
pub mod front;
pub mod fsat;
pub mod helper;
pub mod hostnames;
pub mod idle;
mod jobs;
pub mod keys;
pub mod lifecycle;
pub mod lines;
pub mod lock;
pub mod mail;
pub mod mail_domains;
pub mod org_events;
pub mod org_files;
pub mod packages;
pub mod place;
pub mod private_temp;
pub mod privileged;
mod reap;
pub mod rollout;
pub mod root;
pub mod serve;
pub mod settings;
pub mod store;
pub mod supervise;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod tls;
pub mod tls_store;
pub mod uids;
