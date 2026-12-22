//! The Yjs documents of the server: a document in memory ([`YDoc`]), the decode and the merge of updates, on the
//! vendored copy of y-octo 0.5.0 (`vendor/y-octo/VENDORED.md`), with the read limits of [`PRODUCTION_READ_LIMITS`].
//!
//! The error text of y-octo and of `serde_json` can hold document content. [`DocError`] never carries it, and this
//! crate writes no log line.

mod doc;
mod limits;

pub use doc::{
    DocError, MAX_STATE_BYTES, SERVER_CLIENT_ID, YDoc, decode_update, decode_update_with_limits, merge_updates, merge_updates_with_limits,
};
pub use limits::{INTEGRATION_STEPS, PRODUCTION_READ_LIMITS, ReadLimits};
