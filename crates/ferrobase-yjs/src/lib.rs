//! The Yjs documents of the server: a document in memory ([`YDoc`]), the decode and the merge of updates, on the
//! vendored copy of y-octo 0.5.0 (`vendor/y-octo/VENDORED.md`), with the read limits of [`PRODUCTION_READ_LIMITS`].
//! Also the document logic of a room: the roots that an update changes ([`apply_with_roots`]), the text of a root
//! ([`extract_text`]), the restore of a version ([`restore_update`]), awareness ([`Awareness`]), and the server client
//! id with the raw wire checks of an update ([`server_client_id`], [`scan_update`]).
//!
//! The error text of y-octo and of `serde_json` can hold document content. [`DocError`] never carries it, and this
//! crate writes no log line.

mod awareness;
mod doc;
mod extract;
mod limits;
mod restore;
mod root_kinds;
mod roots;
mod server_id;
mod split;

pub use awareness::{Awareness, AwarenessMerge, MAX_BOUND_IDS, MAX_IDS_PER_CONNECTION, MAX_IDS_PER_PRINCIPAL, Relayed};
pub use doc::{
    DocError, MAX_STATE_BYTES, ServerEdit, YDoc, decode_update, decode_update_with_limits, merge_updates, merge_updates_with_limits,
};
pub use extract::extract_text;
pub use limits::{INTEGRATION_STEPS, PRODUCTION_READ_LIMITS, ReadLimits};
pub use restore::restore_update;
pub use roots::{AppliedUpdate, apply_with_roots, touches_protected};
pub use server_id::{
    SERVER_ID_END, SERVER_ID_MIN, ScannedUpdate, UpdateScan, clocks_of, has_new_blocks_of, has_new_deletes_of, scan_update,
    server_client_id, state_vector_of,
};
pub use split::{SLICE_BYTES, check_dependencies, split_update};
