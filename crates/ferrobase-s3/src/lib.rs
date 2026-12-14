//! The S3 store of the blobs of files (part 1e-5).
//!
//! The crate holds the configuration of the store ([`config`]), its HTTP client ([`client`]) and its errors
//! ([`error`]). With the feature `test-support` it also holds an S3 server for the tests ([`test_server`]) and its own
//! SigV4 verifier ([`sigv4`]); neither is in a release build. Of the workspace it depends on `ferrobase-data` only.
//!
//! A presigned URL holds the signature and the access key id, so no error, log line or `Debug` text of this crate holds
//! a URL, a query, a header or an answer body (ruling 10 of the plan).

pub mod client;
pub mod config;
pub mod error;
#[cfg(feature = "test-support")]
pub mod sigv4;
pub mod store;
#[cfg(feature = "test-support")]
pub mod test_server;

pub use client::http_client;
pub use config::{ObjectName, S3Config, S3ConfigError};
pub use error::S3Error;
pub use store::{PART_BYTES, S3Blobs, S3Limits, S3Secret};
