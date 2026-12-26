//! One Yjs document of the server in memory, and the decode and the merge of updates, on y-octo.
//!
//! Each call takes the lock of the document, runs, and lets the lock go before it returns: no lock is held over an
//! `.await`.
//!
//! Each decode and each apply uses the [`ReadLimits`] of the document ([`PRODUCTION_READ_LIMITS`] in production):
//! y-octo refuses an input over a limit before it allocates for it, and stops an integration that takes more steps
//! than its step budget: 32 steps for each struct of `max_structs` (ruling 28).
//!
//! An apply that y-octo refuses after the size check poisons the document (spec ruling 27): y-octo keeps what it
//! integrated before the error, so the document can hold a part of the refused update. A panic inside y-octo is caught
//! here and poisons the document too. A poisoned document refuses each later call with [`DocError::Poisoned`]. Its
//! owner drops it and loads the document again from the store, which never got the refused update.
//!
//! The catch covers a panic that unwinds cleanly. A second panic while the first unwinds, and a stack overflow (which
//! is not a panic), abort the process; the `max_any_depth` limit keeps a decode from a deep recursion.
//!
//! The client id (plan ruling 31). y-octo is built without `random`, so an apply that moves the clock of the
//! document's own client id sets `client_required`: each later local edit then fails with `ClientIdRequired`, and
//! `Map::remove` panics. The server's own blocks come back to it in two ways, and each one sets the client id again
//! with `set_client` after the apply, so the next local edit continues at the next clock: a load (the checkpoint and
//! the log hold the server's earlier edits) and [`YDoc::apply_server_edit`] (the room's restore, made as an update).
//! A client update that sets the flag holds new blocks of the server's id: [`YDoc::apply`] refuses it and poisons the
//! document. The flag is never reset in silence.
//!
//! Each document gets its client id from its caller (ruling 9): the room gives the server client id of its database
//! (`server_client_id`), and tests give fixed ids.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use y_octo::{Doc, DocOptions, Origin, StateVector, Update};

use crate::limits::{PRODUCTION_READ_LIMITS, ReadLimits};
use crate::server_id::ScannedUpdate;

/// The update of a restore of the room (ruling 31 (g)). Only `restore_update` makes one; its field is private, so no
/// caller passes the bytes of a client or of server code to [`YDoc::apply_server_edit`].
#[derive(Debug, Clone)]
pub struct ServerEdit(Vec<u8>);

impl ServerEdit {
    /// Wraps the update of a restore. Only `restore_update` (and the unit tests of this module) call it.
    pub(crate) fn new(update: Vec<u8>) -> ServerEdit {
        ServerEdit(update)
    }

    /// The update (lib0 v1 encoding), to store and to send to the connections of the room.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The largest checkpoint or log batch that [`YDoc::load`] reads (spec, `yjs.maxStateBytes`): 128 MiB.
pub const MAX_STATE_BYTES: usize = 128 * 1024 * 1024;

/// The integration steps of an apply for each struct of `max_structs` (ruling 28).
const STEPS_PER_STRUCT: usize = 32;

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

/// One Yjs document of the server, with GC on and the client id that its caller gave.
pub struct YDoc {
    doc: Mutex<Doc>,
    client_id: u64,
    limits: ReadLimits,
    poisoned: AtomicBool,
}

impl YDoc {
    /// An empty document with the client id `client_id` and [`PRODUCTION_READ_LIMITS`].
    #[must_use]
    pub fn new(client_id: u64) -> YDoc {
        YDoc::new_with_limits(client_id, PRODUCTION_READ_LIMITS)
    }

    /// An empty document with the client id `client_id`, whose decodes and applies use `limits`.
    #[must_use]
    pub fn new_with_limits(client_id: u64, limits: ReadLimits) -> YDoc {
        let mut doc = DocOptions::from_identity(client_id, SERVER_GUID.to_string()).auto_gc(true).build();
        // Ruling 28: 32 steps for each struct of the read limits (y-octo takes its own default, not these limits).
        doc.set_max_remote_integration_steps(limits.max_structs.saturating_mul(STEPS_PER_STRUCT));
        YDoc { doc: Mutex::new(doc), client_id, limits, poisoned: AtomicBool::new(false) }
    }

    /// The integration step budget of each apply: y-octo stops an apply that takes more steps.
    #[must_use]
    pub fn integration_steps(&self) -> usize {
        self.doc.lock().unwrap_or_else(PoisonError::into_inner).max_remote_integration_steps()
    }

    /// Loads a checkpoint (or nothing) and the log batches after it, in order, with the client id `client_id` and
    /// [`PRODUCTION_READ_LIMITS`].
    ///
    /// # Errors
    /// As [`YDoc::load_with_limits`].
    pub fn load(client_id: u64, checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<YDoc, DocError> {
        YDoc::load_with_limits(client_id, PRODUCTION_READ_LIMITS, checkpoint, log)
    }

    /// Loads a checkpoint (or nothing) and the log batches after it, in order, with the client id `client_id` and
    /// `limits`.
    ///
    /// # Errors
    /// [`DocError::TooLarge`] when the checkpoint or a batch is larger than [`MAX_STATE_BYTES`] or `max_input_bytes`
    /// (checked before any decode); [`DocError::InvalidUpdate`] when one of them is not a valid update or is over a
    /// read limit.
    pub fn load_with_limits(client_id: u64, limits: ReadLimits, checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<YDoc, DocError> {
        let parts = checkpoint.into_iter().chain(log.iter().map(Vec::as_slice));
        if parts.clone().any(|part| part.len() > MAX_STATE_BYTES) {
            return Err(DocError::TooLarge);
        }
        let doc = YDoc::new_with_limits(client_id, limits);
        doc.run(DocError::InvalidUpdate, |inner| {
            for part in parts {
                doc.integrate(inner, part)?;
            }
            // The parts hold the server's earlier edits: take the client id again (ruling 31).
            inner.set_client(client_id);
            Ok(())
        })?;
        Ok(doc)
    }

    /// The client id of the document: the id of each block of an edit that the document makes.
    #[must_use]
    pub fn client_id(&self) -> u64 {
        self.client_id
    }

    /// The read limits of the document.
    pub(crate) fn limits(&self) -> &ReadLimits {
        &self.limits
    }

    /// Scans `update` with the document's own read limits ([`scan_update`](crate::scan_update)), for
    /// [`apply_with_roots`](crate::apply_with_roots) and the checks of the room (Task 7 fix round 4, M-b).
    ///
    /// # Errors
    /// As [`scan_update`](crate::scan_update).
    pub fn scan<'a>(&self, update: &'a [u8]) -> Result<ScannedUpdate<'a>, DocError> {
        ScannedUpdate::new(update, &self.limits)
    }

    /// Sets the poison: each later call gives [`DocError::Poisoned`].
    pub(crate) fn poison(&self) {
        self.poisoned.store(true, Ordering::Release);
    }

    /// Runs `call` on the document under its lock, unless the document is poisoned. A panic poisons the document and
    /// gives `on_panic`.
    pub(crate) fn run<T>(&self, on_panic: DocError, call: impl FnOnce(&mut Doc) -> Result<T, DocError>) -> Result<T, DocError> {
        // `call` runs inside `catch_unwind`, so no panic happens while the lock is held: the lock is never poisoned.
        let mut doc = self.doc.lock().unwrap_or_else(PoisonError::into_inner);
        // Read under the lock: a call that waited for the lock must see a poison set by the call before it.
        if self.poisoned.load(Ordering::Acquire) {
            return Err(DocError::Poisoned);
        }
        match catch_unwind(AssertUnwindSafe(|| call(&mut doc))) {
            Ok(result) => result,
            Err(_) => {
                self.poison();
                Err(on_panic)
            }
        }
    }

    /// Applies one update to `doc` under the lock: the size check, then the apply. An apply error poisons the
    /// document.
    fn integrate(&self, doc: &Doc, update: &[u8]) -> Result<(), DocError> {
        if update.len() > self.limits.max_input_bytes {
            return Err(DocError::TooLarge);
        }
        doc.apply_update_from_binary_v1_with_origin_and_limits(update, None::<Origin>, &self.limits).map_err(|_| {
            self.poison();
            DocError::InvalidUpdate
        })
    }

    /// Applies one update of a client (lib0 v1 encoding).
    ///
    /// An update that moves the clock of the server's client id (new blocks of the server's id) is refused, and the
    /// document is poisoned: y-octo applied it already, and the server's next local edit would fail (ruling 31). An
    /// update that holds only blocks of the server's id that the document holds already (a duplicate) passes. A block of
    /// the server's id that waits as pending sets the flag only when a later update fills its gap, so the refusal then
    /// falls on that later sender; the room's scan (`has_new_blocks_of`, ruling 9) refuses such a block before it can
    /// wait, so this check is the second guard.
    ///
    /// # Errors
    /// [`DocError::TooLarge`] when the bytes are larger than `max_input_bytes` (the document stays usable);
    /// [`DocError::InvalidUpdate`] when y-octo refuses the bytes or panics on them, or the update holds new blocks of
    /// the server's client id (the document is then poisoned); [`DocError::Poisoned`] when the document is poisoned.
    pub fn apply(&self, update: &[u8]) -> Result<(), DocError> {
        self.run(DocError::InvalidUpdate, |doc| self.apply_client_update(doc, update))
    }

    /// The body of [`YDoc::apply`], under the lock: the apply, then the refusal of new blocks of the server's id.
    pub(crate) fn apply_client_update(&self, doc: &Doc, update: &[u8]) -> Result<(), DocError> {
        self.integrate(doc, update)?;
        if doc.client_required() {
            self.poison();
            return Err(DocError::InvalidUpdate);
        }
        Ok(())
    }

    /// Applies a restore of the room itself, made by `restore_update` with the client id of this document, and then
    /// sets the client id again, so that the next local edit continues at the next clock (ruling 31 (b)). An update of
    /// a client, and an `apply` of server code (which never gets the server's client id), go through [`YDoc::apply`].
    ///
    /// # Errors
    /// As [`YDoc::apply`], except that new blocks of the document's client id are accepted.
    pub fn apply_server_edit(&self, edit: &ServerEdit) -> Result<(), DocError> {
        self.run(DocError::InvalidUpdate, |doc| {
            self.integrate(doc, edit.bytes())?;
            doc.set_client(self.client_id);
            Ok(())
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
    decode_update_with_limits(bytes, &PRODUCTION_READ_LIMITS)
}

/// Decodes one update (lib0 v1 encoding) with `limits` (the room's limits, which a test can make small).
///
/// # Errors
/// As [`decode_update`].
pub fn decode_update_with_limits(bytes: &[u8], limits: &ReadLimits) -> Result<Update, DocError> {
    guarded(|| Update::decode_v1_with_limits(bytes, limits).map_err(|_| DocError::InvalidUpdate))
}

/// The merge of the updates of one batch (lib0 v1 encoding), with [`PRODUCTION_READ_LIMITS`].
///
/// # Errors
/// [`DocError::InvalidUpdate`] when an update is not valid, is over a read limit, or the merge panics.
pub fn merge_updates(updates: &[&[u8]]) -> Result<Vec<u8>, DocError> {
    merge_updates_with_limits(updates, &PRODUCTION_READ_LIMITS)
}

/// The merge of the updates of one batch (lib0 v1 encoding), with `limits` (the room's limits).
///
/// # Errors
/// As [`merge_updates`].
pub fn merge_updates_with_limits(updates: &[&[u8]], limits: &ReadLimits) -> Result<Vec<u8>, DocError> {
    guarded(|| {
        let merged = y_octo::merge_updates_v1_with_limits(updates.iter().copied(), limits).map_err(|_| DocError::InvalidUpdate)?;
        merged.encode_v1().map_err(|_| DocError::InvalidUpdate)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixed client id of the documents of these tests.
    const SERVER_CLIENT_ID: u64 = (1 << 32) + 7;

    /// No input that makes y-octo panic is known (Task 1b, Task 4i), so this test puts the panic into the call that
    /// [`YDoc::run`] guards. The call gives `on_panic`, the document refuses each later call, and a new document takes
    /// the same good update.
    #[test]
    fn a_panic_in_the_engine_poisons_the_document() {
        let good: &[u8] = &[0, 0];
        let doc = YDoc::new(SERVER_CLIENT_ID);
        let caught: Result<(), DocError> = doc.run(DocError::InvalidUpdate, |_| panic!("a panic of the engine"));
        assert!(matches!(caught, Err(DocError::InvalidUpdate)));
        assert!(matches!(doc.apply(good), Err(DocError::Poisoned)));
        assert!(matches!(doc.encode_state(), Err(DocError::Poisoned)));
        assert!(matches!(doc.state_vector(), Err(DocError::Poisoned)));
        assert!(matches!(doc.encode_diff(&[0]), Err(DocError::Poisoned)));
        assert!(matches!(doc.has_pending(), Err(DocError::Poisoned)));

        let quiet = YDoc::new(SERVER_CLIENT_ID);
        let caught: Result<(), DocError> = quiet.run(DocError::Poisoned, |_| panic!("a panic of an encode"));
        assert!(matches!(caught, Err(DocError::Poisoned)));
        assert!(matches!(quiet.has_pending(), Err(DocError::Poisoned)));

        // The twin: a document with no panic takes the same good update.
        let other = YDoc::new(SERVER_CLIENT_ID);
        assert!(other.apply(good).is_ok());
        assert!(matches!(other.has_pending(), Ok(false)));
    }

    /// A state with the server's blocks: the text `t` = "hi" and the map key `m.k`, written with the server's client id
    /// (clocks 0 to 2).
    fn server_state() -> Vec<u8> {
        let source = DocOptions::from_identity(SERVER_CLIENT_ID, SERVER_GUID.to_string()).build();
        let text = source.get_or_create_text("t").unwrap_or_else(|e| panic!("{e}"));
        let map = source.get_or_create_map("m").unwrap_or_else(|e| panic!("{e}"));
        source
            .transact_mut(None::<Origin>, |txn| {
                txn.text(&text)?.insert(0, "hi")?;
                txn.map(&map)?.insert("k".to_string(), y_octo::Any::True)
            })
            .unwrap_or_else(|e| panic!("{e}"));
        source.encode_update_v1().unwrap_or_else(|e| panic!("{e}"))
    }

    /// A local edit of the server: a text insert at the end and the delete of the map key, in one transaction (the
    /// transaction form, never `Map::remove`, ruling 31).
    fn local_edit(doc: &Doc) -> Result<(), y_octo::JwstCodecError> {
        let text = doc.get_or_create_text("t")?;
        let map = doc.get_or_create_map("m")?;
        doc.transact_mut(None::<Origin>, |txn| {
            txn.text(&text)?.insert(2, "x")?;
            txn.map(&map)?.remove("k");
            Ok(())
        })
    }

    /// The edit of `doc` after `before` reaches a peer that holds `state`: the peer shows it. When the edit used an
    /// (id, clock) pair again, the peer takes it as a duplicate and does not show it.
    fn assert_the_edit_continues(doc: &Doc, before: &StateVector, state: &[u8]) {
        assert_eq!(doc.get_state_vector().get(&SERVER_CLIENT_ID), 4, "the insert takes clock 3");
        let diff = doc.encode_state_as_update_v1(before).unwrap_or_else(|e| panic!("{e}"));
        let peer = DocOptions::from_identity(9, SERVER_GUID.to_string()).build();
        for bytes in [state, diff.as_slice()] {
            peer.apply_update_from_binary_v1_with_origin_and_limits(bytes, None::<Origin>, &PRODUCTION_READ_LIMITS)
                .unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(peer.get_or_create_text("t").unwrap_or_else(|e| panic!("{e}")).to_string(), "hix");
        assert!(peer.get_or_create_map("m").unwrap_or_else(|e| panic!("{e}")).get("k").is_none());
    }

    /// Ruling 31 (a): a load of a state that holds the server's own blocks sets the client id again, so a local edit
    /// (a text insert and a map key delete) succeeds and continues at the next clock. The refuse twin: the same state
    /// applied with no `set_client` leaves y-octo's `client_required`, and the same edit fails.
    #[test]
    fn a_load_of_the_servers_blocks_keeps_local_edits() {
        let state = server_state();

        let raw = DocOptions::from_identity(SERVER_CLIENT_ID, SERVER_GUID.to_string()).build();
        raw.apply_update_from_binary_v1_with_origin_and_limits(&state, None::<Origin>, &PRODUCTION_READ_LIMITS)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(raw.client_required());
        let refused = catch_unwind(AssertUnwindSafe(|| local_edit(&raw)));
        assert!(!matches!(refused, Ok(Ok(()))), "the edit with no set_client must fail");

        let loaded = YDoc::load(SERVER_CLIENT_ID, Some(&state), &[]).unwrap_or_else(|e| panic!("{e}"));
        let result = loaded.run(DocError::Poisoned, |doc| {
            assert!(!doc.client_required());
            let before = doc.get_state_vector();
            local_edit(doc).unwrap_or_else(|e| panic!("{e}"));
            assert_the_edit_continues(doc, &before, &state);
            Ok(())
        });
        assert!(result.is_ok(), "{result:?}");
    }

    /// Ruling 31 (b): the room's restore, made as an update, goes through `apply_server_edit`, which sets the client
    /// id again; the next local edit continues. The same update through `apply` (the client path) is refused and
    /// poisons the document (ruling 31 (c)).
    #[test]
    fn a_server_edit_as_an_update_keeps_local_edits() {
        let state = server_state();
        let doc = YDoc::new(SERVER_CLIENT_ID);
        assert!(doc.apply_server_edit(&ServerEdit::new(state.clone())).is_ok());
        let result = doc.run(DocError::Poisoned, |inner| {
            let before = inner.get_state_vector();
            local_edit(inner).unwrap_or_else(|e| panic!("{e}"));
            assert_the_edit_continues(inner, &before, &state);
            Ok(())
        });
        assert!(result.is_ok(), "{result:?}");

        let client_path = YDoc::new(SERVER_CLIENT_ID);
        assert!(matches!(client_path.apply(&state), Err(DocError::InvalidUpdate)));
        assert!(matches!(client_path.has_pending(), Err(DocError::Poisoned)));
    }

    /// `guarded` gives `InvalidUpdate` for a panic of a decode or a merge.
    #[test]
    fn a_panic_of_a_decode_is_invalid_update() {
        let caught: Result<(), DocError> = guarded(|| panic!("a panic of a decode"));
        assert!(matches!(caught, Err(DocError::InvalidUpdate)));
        assert!(matches!(guarded(|| Ok(1)), Ok(1)));
    }
}
