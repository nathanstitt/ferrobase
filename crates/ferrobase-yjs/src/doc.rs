//! One Yjs document of the server in memory, and the decode and the merge of updates, on y-octo.
//!
//! Each call takes the lock of the document, runs, and lets the lock go before it returns: no lock is held over an
//! `.await`.
//!
//! Each decode and each apply uses the [`ReadLimits`] of the document ([`PRODUCTION_READ_LIMITS`] in production):
//! y-octo refuses an input over a limit before it allocates for it, and stops an integration that takes more steps
//! than the budget of `max_structs`.
//!
//! An apply that y-octo refuses after the size check poisons the document (spec ruling 27): y-octo keeps what it
//! integrated before the error, so the document can hold a part of the refused update. A panic inside y-octo is caught
//! here and poisons the document too. A poisoned document refuses each later call with [`DocError::Poisoned`]. Its
//! owner drops it and loads the document again from the store, which never got the refused update.
//!
//! The catch covers a panic that unwinds cleanly. A second panic while the first unwinds, and a stack overflow (which
//! is not a panic), abort the process; the `max_any_depth` limit keeps a decode from a deep recursion.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use y_octo::{Doc, DocOptions, Origin, StateVector, Update};

use crate::limits::{PRODUCTION_READ_LIMITS, ReadLimits};

/// The client id of each edit that the server makes (ruling 9).
pub const SERVER_CLIENT_ID: u64 = 0x7fff_fffe;

/// The largest checkpoint or log batch that [`YDoc::load`] reads (spec, `yjs.maxStateBytes`): 128 MiB.
pub const MAX_STATE_BYTES: usize = 128 * 1024 * 1024;

/// The guid of each document of the server. The server keeps the identity of a document in its own records; the guid
/// is not in an update.
const SERVER_GUID: &str = "ferrobase";

/// Why a document refused an update or a call. It never holds the error text of y-octo or `serde_json`: that text can
/// hold document content.
#[derive(Debug, thiserror::Error)]
pub enum DocError {
    /// The bytes are not a valid update or state vector, they are over a read limit, or y-octo refused or panicked on
    /// them.
    #[error("invalid_update")]
    InvalidUpdate,
    /// The bytes are larger than the limit ([`MAX_STATE_BYTES`] for a load, `max_input_bytes` for an update).
    #[error("document_too_large")]
    TooLarge,
    /// An apply on this document failed or a call panicked before, or an encode failed now. The document can be wrong:
    /// drop it and load it again.
    #[error("document_poisoned")]
    Poisoned,
}

/// Runs `call`, and gives [`DocError::InvalidUpdate`] when it panics. The panic payload is dropped, not shown.
fn guarded<T>(call: impl FnOnce() -> Result<T, DocError>) -> Result<T, DocError> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(Err(DocError::InvalidUpdate))
}

/// One Yjs document of the server, with GC on and the server's client id.
pub struct YDoc {
    doc: Mutex<Doc>,
    limits: ReadLimits,
    poisoned: AtomicBool,
}

impl Default for YDoc {
    fn default() -> Self {
        Self::new()
    }
}

impl YDoc {
    /// An empty document with [`PRODUCTION_READ_LIMITS`].
    #[must_use]
    pub fn new() -> YDoc {
        YDoc::new_with_limits(PRODUCTION_READ_LIMITS)
    }

    /// An empty document whose decodes and applies use `limits`.
    #[must_use]
    pub fn new_with_limits(limits: ReadLimits) -> YDoc {
        let doc = DocOptions::from_identity(SERVER_CLIENT_ID, SERVER_GUID.to_string()).auto_gc(true).build();
        YDoc { doc: Mutex::new(doc), limits, poisoned: AtomicBool::new(false) }
    }

    /// Loads a checkpoint (or nothing) and the log batches after it, in order, with [`PRODUCTION_READ_LIMITS`].
    ///
    /// # Errors
    /// As [`YDoc::load_with_limits`].
    pub fn load(checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<YDoc, DocError> {
        YDoc::load_with_limits(PRODUCTION_READ_LIMITS, checkpoint, log)
    }

    /// Loads a checkpoint (or nothing) and the log batches after it, in order, with `limits`.
    ///
    /// # Errors
    /// [`DocError::TooLarge`] when the checkpoint or a batch is larger than [`MAX_STATE_BYTES`] or `max_input_bytes`
    /// (checked before any decode); [`DocError::InvalidUpdate`] when one of them is not a valid update or is over a
    /// read limit.
    pub fn load_with_limits(limits: ReadLimits, checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<YDoc, DocError> {
        let parts = checkpoint.into_iter().chain(log.iter().map(Vec::as_slice));
        if parts.clone().any(|part| part.len() > MAX_STATE_BYTES) {
            return Err(DocError::TooLarge);
        }
        let doc = YDoc::new_with_limits(limits);
        for part in parts {
            doc.apply(part)?;
        }
        Ok(doc)
    }

    /// Sets the poison: each later call gives [`DocError::Poisoned`].
    fn poison(&self) {
        self.poisoned.store(true, Ordering::Release);
    }

    /// Runs `call` on the document under its lock, unless the document is poisoned. A panic poisons the document and
    /// gives `on_panic`.
    fn run<T>(&self, on_panic: DocError, call: impl FnOnce(&Doc) -> Result<T, DocError>) -> Result<T, DocError> {
        // `call` runs inside `catch_unwind`, so no panic happens while the lock is held: the lock is never poisoned.
        let doc = self.doc.lock().unwrap_or_else(PoisonError::into_inner);
        // Read under the lock: a call that waited for the lock must see a poison set by the call before it.
        if self.poisoned.load(Ordering::Acquire) {
            return Err(DocError::Poisoned);
        }
        match catch_unwind(AssertUnwindSafe(|| call(&doc))) {
            Ok(result) => result,
            Err(_) => {
                self.poison();
                Err(on_panic)
            }
        }
    }

    /// Applies one update (lib0 v1 encoding).
    ///
    /// # Errors
    /// [`DocError::TooLarge`] when the bytes are larger than `max_input_bytes` (the document stays usable);
    /// [`DocError::InvalidUpdate`] when y-octo refuses the bytes or panics on them (the document is then poisoned);
    /// [`DocError::Poisoned`] when the document is poisoned.
    pub fn apply(&self, update: &[u8]) -> Result<(), DocError> {
        self.run(DocError::InvalidUpdate, |doc| {
            if update.len() > self.limits.max_input_bytes {
                return Err(DocError::TooLarge);
            }
            doc.apply_update_from_binary_v1_with_origin_and_limits(update, None::<Origin>, &self.limits).map_err(|_| {
                self.poison();
                DocError::InvalidUpdate
            })
        })
    }

    /// The full state of the document (`encode_state_as_update_v1` from the empty state vector), with the pending
    /// updates.
    ///
    /// # Errors
    /// [`DocError::Poisoned`] when the document is poisoned, also when this encode fails or panics (the document is
    /// then poisoned).
    pub fn encode_state(&self) -> Result<Vec<u8>, DocError> {
        self.run(DocError::Poisoned, |doc| {
            doc.encode_update_v1().map_err(|_| {
                self.poison();
                DocError::Poisoned
            })
        })
    }

    /// The diff against a state vector: `encode_state_as_update_v1(&sv)`, with the pending updates.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not a valid state vector, or y-octo panics on them (the document
    /// is then poisoned); [`DocError::Poisoned`] when the document is poisoned, also when the encode fails (the
    /// document is then poisoned).
    pub fn encode_diff(&self, state_vector: &[u8]) -> Result<Vec<u8>, DocError> {
        self.run(DocError::InvalidUpdate, |doc| {
            let state_vector = StateVector::decode_v1(state_vector).map_err(|_| DocError::InvalidUpdate)?;
            doc.encode_state_as_update_v1(&state_vector).map_err(|_| {
                self.poison();
                DocError::Poisoned
            })
        })
    }

    /// The state vector of the document (lib0 v1 encoding).
    ///
    /// # Errors
    /// [`DocError::Poisoned`] when the document is poisoned, also when this encode fails or panics (the document is
    /// then poisoned).
    pub fn state_vector(&self) -> Result<Vec<u8>, DocError> {
        self.run(DocError::Poisoned, |doc| {
            doc.get_state_vector().encode_v1().map_err(|_| {
                self.poison();
                DocError::Poisoned
            })
        })
    }

    /// True when an update waits for a dependency. The pending updates stay in the full state; the caller bounds them
    /// with the size of the full state.
    ///
    /// # Errors
    /// [`DocError::Poisoned`] when the document is poisoned, also when this call panics (the document is then
    /// poisoned).
    pub fn has_pending(&self) -> Result<bool, DocError> {
        self.run(DocError::Poisoned, |doc| Ok(doc.has_pending_updates()))
    }
}

/// Decodes one update (lib0 v1 encoding) with [`PRODUCTION_READ_LIMITS`].
///
/// # Errors
/// [`DocError::InvalidUpdate`] when the bytes are not a valid update, are over a read limit, or the decode panics.
pub fn decode_update(bytes: &[u8]) -> Result<Update, DocError> {
    guarded(|| Update::decode_v1_with_limits(bytes, &PRODUCTION_READ_LIMITS).map_err(|_| DocError::InvalidUpdate))
}

/// The merge of the updates of one batch (lib0 v1 encoding), with [`PRODUCTION_READ_LIMITS`].
///
/// # Errors
/// [`DocError::InvalidUpdate`] when an update is not valid, is over a read limit, or the merge panics.
pub fn merge_updates(updates: &[&[u8]]) -> Result<Vec<u8>, DocError> {
    guarded(|| {
        let merged =
            y_octo::merge_updates_v1_with_limits(updates.iter().copied(), &PRODUCTION_READ_LIMITS).map_err(|_| DocError::InvalidUpdate)?;
        merged.encode_v1().map_err(|_| DocError::InvalidUpdate)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No input that makes y-octo panic is known (Task 1b, Task 4i), so this test puts the panic into the call that
    /// [`YDoc::run`] guards. The call gives `on_panic`, the document refuses each later call, and a new document takes
    /// the same good update.
    #[test]
    fn a_panic_in_the_engine_poisons_the_document() {
        let good: &[u8] = &[0, 0];
        let doc = YDoc::new();
        let caught: Result<(), DocError> = doc.run(DocError::InvalidUpdate, |_| panic!("a panic of the engine"));
        assert!(matches!(caught, Err(DocError::InvalidUpdate)));
        assert!(matches!(doc.apply(good), Err(DocError::Poisoned)));
        assert!(matches!(doc.encode_state(), Err(DocError::Poisoned)));
        assert!(matches!(doc.state_vector(), Err(DocError::Poisoned)));
        assert!(matches!(doc.encode_diff(&[0]), Err(DocError::Poisoned)));
        assert!(matches!(doc.has_pending(), Err(DocError::Poisoned)));

        let quiet = YDoc::new();
        let caught: Result<(), DocError> = quiet.run(DocError::Poisoned, |_| panic!("a panic of an encode"));
        assert!(matches!(caught, Err(DocError::Poisoned)));
        assert!(matches!(quiet.has_pending(), Err(DocError::Poisoned)));

        // The twin: a document with no panic takes the same good update.
        let other = YDoc::new();
        assert!(other.apply(good).is_ok());
        assert!(matches!(other.has_pending(), Ok(false)));
    }

    /// `guarded` gives `InvalidUpdate` for a panic of a decode or a merge.
    #[test]
    fn a_panic_of_a_decode_is_invalid_update() {
        let caught: Result<(), DocError> = guarded(|| panic!("a panic of a decode"));
        assert!(matches!(caught, Err(DocError::InvalidUpdate)));
        assert!(matches!(guarded(|| Ok(1)), Ok(1)));
    }
}
