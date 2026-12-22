//! One Yjs document of the server in memory, and the decode and the merge of updates.
//!
//! Each call opens one `yrs` transaction and closes it before it returns: a transaction never stays open after a
//! call, so no transaction is open over an `.await` and no second transaction opens on the same thread.
//!
//! A panic inside `yrs` (an `unwrap`, the `debug_assert!` of `ClientID::new`, a clock overflow) is caught here. A
//! panic on input bytes (`apply`, `encode_diff`) becomes [`DocError::InvalidUpdate`]; a panic of a call with no input
//! (`encode_state`, `state_vector`, `has_pending`) becomes [`DocError::Poisoned`]. The document can then be in a wrong
//! state: it is poisoned and refuses each later call with [`DocError::Poisoned`]. Its owner drops it and loads the
//! document again.
//!
//! The catch covers a panic that unwinds cleanly. Two failures are not caught and abort the process:
//! - a second panic while the first unwinds, for example in `TransactionMut::drop`, which commits the transaction
//!   during the unwind (the room of Task 10 must take this into account);
//! - a stack overflow, which is not a panic: the depth limit of the vendored `yrs` (vendor/yrs/VENDORED.md) keeps a
//!   decode from it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{ClientID, Doc, OffsetKind, Options, ReadTxn, StateVector, Transact, Update};

/// The client id of each edit that the server makes (ruling 9).
pub const SERVER_CLIENT_ID: u64 = 0x7fff_fffe;

/// The largest checkpoint or log batch that [`YDoc::load`] reads (spec, `yjs.maxStateBytes`): 128 MiB.
pub const MAX_STATE_BYTES: usize = 128 * 1024 * 1024;

/// Why a document refused an update or a call. It never holds the error text of `yrs` or `serde_json`: that text
/// can hold document content.
#[derive(Debug, thiserror::Error)]
pub enum DocError {
    /// The bytes are not a valid update or state vector, or `yrs` refused or panicked on them.
    #[error("invalid_update")]
    InvalidUpdate,
    /// The bytes are larger than the limit ([`MAX_STATE_BYTES`]).
    #[error("document_too_large")]
    TooLarge,
    /// A call on this document panicked before, or a call with no input bytes (an encode) panicked now. The document
    /// can be wrong: drop it and load it again.
    #[error("document_poisoned")]
    Poisoned,
}

/// Runs `call`, and gives [`DocError::InvalidUpdate`] when it panics. The panic payload is dropped, not shown.
fn guarded<T>(call: impl FnOnce() -> Result<T, DocError>) -> Result<T, DocError> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(Err(DocError::InvalidUpdate))
}

/// One Yjs document of the server, with GC on, the server's client id and UTF-16 offsets.
pub struct YDoc {
    doc: Doc,
    poisoned: AtomicBool,
}

impl Default for YDoc {
    fn default() -> Self {
        Self::new()
    }
}

impl YDoc {
    /// An empty document.
    #[must_use]
    pub fn new() -> YDoc {
        let options =
            Options { client_id: ClientID::new(SERVER_CLIENT_ID), offset_kind: OffsetKind::Utf16, skip_gc: false, ..Options::default() };
        YDoc { doc: Doc::with_options(options), poisoned: AtomicBool::new(false) }
    }

    /// Loads a checkpoint (or nothing) and the log batches after it, in order.
    ///
    /// # Errors
    /// [`DocError::TooLarge`] when the checkpoint or a batch is larger than [`MAX_STATE_BYTES`] (checked before any
    /// decode); [`DocError::InvalidUpdate`] when one of them is not a valid update.
    pub fn load(checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<YDoc, DocError> {
        let parts = checkpoint.into_iter().chain(log.iter().map(Vec::as_slice));
        if parts.clone().any(|part| part.len() > MAX_STATE_BYTES) {
            return Err(DocError::TooLarge);
        }
        let doc = YDoc::new();
        for part in parts {
            doc.apply(part)?;
        }
        Ok(doc)
    }

    /// Runs `call` on the document, unless a call panicked before. A panic poisons the document and gives
    /// `on_panic`.
    fn run<T>(&self, on_panic: DocError, call: impl FnOnce(&Doc) -> Result<T, DocError>) -> Result<T, DocError> {
        if self.poisoned.load(Ordering::Acquire) {
            return Err(DocError::Poisoned);
        }
        match catch_unwind(AssertUnwindSafe(|| call(&self.doc))) {
            Ok(result) => result,
            Err(_) => {
                self.poisoned.store(true, Ordering::Release);
                Err(on_panic)
            }
        }
    }

    /// Applies one update (lib0 v1 encoding).
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not a valid update, or `yrs` refuses or panics on it (the
    /// document is then poisoned); [`DocError::Poisoned`] after a panic.
    pub fn apply(&self, update: &[u8]) -> Result<(), DocError> {
        self.run(DocError::InvalidUpdate, |doc| {
            let update = Update::decode_v1(update).map_err(|_| DocError::InvalidUpdate)?;
            doc.transact_mut().apply_update(update).map_err(|_| DocError::InvalidUpdate)
        })
    }

    /// `encode_state_as_update_v1` of the whole document, with the pending updates.
    ///
    /// # Errors
    /// [`DocError::Poisoned`] after a panic, also when this encode panics (the document is then poisoned).
    pub fn encode_state(&self) -> Result<Vec<u8>, DocError> {
        self.run(DocError::Poisoned, |doc| Ok(doc.transact().encode_state_as_update_v1(&StateVector::default())))
    }

    /// The diff against a state vector: `encode_state_as_update_v1(&sv)`. Not `encode_diff_v1`, which leaves out the
    /// pending updates.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not a valid state vector, or `yrs` panics on them (the document
    /// is then poisoned); [`DocError::Poisoned`] after a panic.
    pub fn encode_diff(&self, state_vector: &[u8]) -> Result<Vec<u8>, DocError> {
        self.run(DocError::InvalidUpdate, |doc| {
            let state_vector = StateVector::decode_v1(state_vector).map_err(|_| DocError::InvalidUpdate)?;
            Ok(doc.transact().encode_state_as_update_v1(&state_vector))
        })
    }

    /// The state vector of the document (lib0 v1 encoding).
    ///
    /// # Errors
    /// [`DocError::Poisoned`] after a panic, also when this encode panics (the document is then poisoned).
    pub fn state_vector(&self) -> Result<Vec<u8>, DocError> {
        self.run(DocError::Poisoned, |doc| Ok(doc.transact().state_vector().encode_v1()))
    }

    /// True when an update waits for a dependency (`ReadTxn::has_missing_updates`). The pending updates stay in the
    /// full state; the caller bounds them with the size of the full state.
    ///
    /// # Errors
    /// [`DocError::Poisoned`] after a panic, also when this call panics (the document is then poisoned).
    pub fn has_pending(&self) -> Result<bool, DocError> {
        self.run(DocError::Poisoned, |doc| Ok(doc.transact().has_missing_updates()))
    }
}

/// Decodes one update (lib0 v1 encoding).
///
/// # Errors
/// [`DocError::InvalidUpdate`] when the bytes are not a valid update, or the decode panics.
pub fn decode_update(bytes: &[u8]) -> Result<Update, DocError> {
    guarded(|| Update::decode_v1(bytes).map_err(|_| DocError::InvalidUpdate))
}

/// `merge_updates_v1` of the updates of one batch.
///
/// # Errors
/// [`DocError::InvalidUpdate`] when an update is not valid, or the merge panics.
pub fn merge_updates(updates: &[&[u8]]) -> Result<Vec<u8>, DocError> {
    guarded(|| yrs::merge_updates_v1(updates.iter().copied()).map_err(|_| DocError::InvalidUpdate))
}
