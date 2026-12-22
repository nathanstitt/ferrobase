//! The integration tests of ferrobase-s3, in one test binary: each module is one former test file.

mod client;
mod config;
mod facts_1e5;
mod http1_only;
mod named;
mod sigv4;
mod store;
mod sweep;
mod test_server;
