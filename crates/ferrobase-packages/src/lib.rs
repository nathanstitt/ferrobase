//! Packages (sub-project 4): versions and ranges, the compiled manifest and its validator, the set check and the
//! dependency order.

pub mod grants;
pub mod itip;
pub mod manifest;
pub mod native;
pub mod npm;
pub mod offboard;
pub mod package_auth;
pub mod package_channels;
pub mod package_convert;
pub mod package_data;
pub mod package_guard;
pub mod package_handles;
pub mod package_rpc;
pub mod package_tls;
pub mod package_yjs;
pub mod peer_handles;
pub mod plan;
pub mod rust;
pub mod rust_package;
pub mod set;
pub mod shared_path;
pub mod solve;
pub mod supervisor;
pub mod version;

pub use supervisor::{Supervisor, SupervisorEvent};
