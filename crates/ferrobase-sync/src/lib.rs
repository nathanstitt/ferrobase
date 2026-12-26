//! The sync server of Ferrobase: the WebSocket protocol, which change goes to which subscription,
//! and a [`server::Hub`] that serves a `ferrobase_data::Database` to clients and fans each commit out to them.
mod aggregates;
pub mod auth;
pub mod calls;
pub mod channels;
pub mod chunks;
pub mod client_write;
mod expand;
pub mod head_timeout;
pub mod http1_only;
mod keys;
pub mod limits;
pub mod matching;
pub mod protocol;
pub mod rooms;
pub mod server;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod time;
pub mod yjs_wire;
