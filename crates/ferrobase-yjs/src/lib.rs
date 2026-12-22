//! The Yjs documents of the server: a document in memory ([`YDoc`]), the decode and the merge of updates, on the
//! vendored copy of `yrs` 0.28.2 (`vendor/yrs/VENDORED.md`).
//!
//! The error text of `yrs` and of `serde_json` can hold document content. [`DocError`] never carries it, and this
//! crate writes no log line.

mod doc;

pub use doc::{DocError, MAX_STATE_BYTES, SERVER_CLIENT_ID, YDoc, decode_update, merge_updates};
