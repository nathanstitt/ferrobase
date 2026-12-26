//! What the `yjs` functions of server code read and build outside the writer of a room (spec 2d section 15; plan 2d-3
//! Task 15): the committed state of a document, the slices of a large `apply`, and the copy of a document at the view
//! of a row transaction. Nothing here writes, and nothing reads the document of a room, which also holds batches with
//! no commit (ruling 47). Each call blocks, and takes its weight from the apply budget (ruling 32).

use ferrobase_data::yjs::{DocumentId, Loaded};
use ferrobase_yjs::{
    SLICE_BYTES, YDoc, apply_with_roots, has_new_blocks_of, has_new_deletes_of, restore_update, scan_update, server_client_id, split_update,
};

use super::{
    Rooms, ServerAppendError,
    compact::{Weight, len_of, weight_of, weight_of_load, weight_of_parts},
    writer::restore_weight,
};

/// The restore of a version over a copy of a document.
#[derive(Debug)]
pub struct CopyRestore {
    /// The update that restores the version.
    pub update: Vec<u8>,
    /// The full state before the restore.
    pub current: Vec<u8>,
    /// The database id that the update was built with.
    pub database_id: u64,
}

impl Rooms {
    /// The largest update that one batch of server code holds: `min(yjs.maxUpdateBytes, SLICE_BYTES)`.
    #[must_use]
    pub fn slice_bytes(&self) -> usize {
        SLICE_BYTES.min(self.limits().max_update_bytes)
    }

    /// True when `update` is an Update V1 within the read limits.
    #[must_use]
    pub fn scans(&self, update: &[u8]) -> bool {
        scan_update(update, &self.limits().read_limits).is_ok()
    }

    /// The committed full state of `document` and its sequence, from the store.
    ///
    /// # Errors
    /// `Gone`, `ServerBusy` or `Storage`.
    pub fn committed_state(&self, document: &DocumentId) -> Result<(Vec<u8>, u64), ServerAppendError> {
        let loaded = self.stored(document)?;
        let seq = loaded.seq;
        Ok((self.copy_state(&loaded)?, seq))
    }

    /// The full state of the parts that `Database::yjs_state_at` gives: a checkpoint or a version state, and the log
    /// after it.
    ///
    /// # Errors
    /// `ServerBusy` or `Storage`.
    pub fn state_of_parts(&self, base: Option<&[u8]>, log: &[Vec<u8>]) -> Result<Vec<u8>, ServerAppendError> {
        let limits = self.limits().read_limits.clone();
        let parts = base.into_iter().chain(log.iter().map(Vec::as_slice));
        let weight = weight_of_parts(parts, &limits);
        let _weight = self.apply_budget().take(weight).ok_or(ServerAppendError::ServerBusy)?;
        // The client id of this document is never used: it makes no edit.
        let doc = YDoc::load_with_limits(0, limits, base, log).map_err(|_| ServerAppendError::Storage)?;
        doc.encode_state().map_err(|_| ServerAppendError::Storage)
    }

    /// The full state of `loaded`.
    ///
    /// # Errors
    /// `ServerBusy` or `Storage`.
    pub fn copy_state(&self, loaded: &Loaded) -> Result<Vec<u8>, ServerAppendError> {
        let (doc, _, _weight) = self.copy_of(loaded)?;
        doc.encode_state().map_err(|_| ServerAppendError::Storage)
    }

    /// The slices of a large server `apply` (ruling 29): the checks of the whole update against the committed state of
    /// `document`, then `split_update`.
    ///
    /// # Errors
    /// `InvalidUpdate`, `Gone`, `ServerBusy` or `Storage`.
    pub fn server_slices(&self, document: &DocumentId, update: &[u8]) -> Result<Vec<Vec<u8>>, ServerAppendError> {
        // The size first: an update that no state can hold is not read.
        if len_of(update) > self.limits().max_state_bytes {
            return Err(ServerAppendError::TooLarge);
        }
        let loaded = self.stored(document)?;
        let (doc, server_id, _weight) = self.copy_of(&loaded)?;
        let vector = doc.state_vector().map_err(|_| ServerAppendError::Storage)?;
        self.check_server_id(&vector, update, server_id)?;
        // The split holds a copy of the update and one entry for each struct.
        let scan = scan_update(update, &self.limits().read_limits).map_err(|_| ServerAppendError::InvalidUpdate)?;
        let weight = len_of(update).saturating_add(weight_of(&scan));
        let _split = self.apply_budget().take(weight).ok_or(ServerAppendError::ServerBusy)?;
        split_update(update, self.slice_bytes(), &vector).map_err(|_| ServerAppendError::InvalidUpdate)
    }

    /// Applies `update` to a copy of `loaded` with the server client id: the checks of a server append, and no pending
    /// content.
    ///
    /// # Errors
    /// `InvalidUpdate`, `TooLarge`, `ServerBusy` or `Storage`.
    pub fn copy_apply(&self, loaded: &Loaded, update: &[u8]) -> Result<(), ServerAppendError> {
        let (doc, server_id, _weight) = self.copy_of(loaded)?;
        let vector = doc.state_vector().map_err(|_| ServerAppendError::Storage)?;
        self.check_server_id(&vector, update, server_id)?;
        let scanned = doc.scan(update).map_err(|_| ServerAppendError::InvalidUpdate)?;
        let _weight = self.apply_budget().take(weight_of(scanned.scan())).ok_or(ServerAppendError::ServerBusy)?;
        self.count_decode();
        match apply_with_roots(&doc, &scanned) {
            Ok(applied) if !applied.pending => {}
            _ => return Err(ServerAppendError::InvalidUpdate),
        }
        let state = doc.encode_state().map_err(|_| ServerAppendError::Storage)?;
        if len_of(&state) > self.limits().max_state_bytes {
            return Err(ServerAppendError::TooLarge);
        }
        Ok(())
    }

    /// The restore of `version_state` over a copy of `loaded`.
    ///
    /// # Errors
    /// `InvalidUpdate`, `ServerBusy` or `Storage`.
    pub fn copy_restore(&self, loaded: &Loaded, version_state: &[u8]) -> Result<CopyRestore, ServerAppendError> {
        let database = self.database().map_err(|_| ServerAppendError::Storage)?;
        let database_id = database.database_id().map_err(|_| ServerAppendError::Storage)?;
        let (doc, server_id, _weight) = self.copy_of(loaded)?;
        if server_client_id(database_id) != server_id {
            return Err(ServerAppendError::Storage);
        }
        let current = doc.encode_state().map_err(|_| ServerAppendError::Storage)?;
        let limits = self.limits().read_limits.clone();
        let _restore = self.apply_budget().take(restore_weight(&current, version_state, &limits)?).ok_or(ServerAppendError::ServerBusy)?;
        let version = YDoc::load_with_limits(server_id, limits, Some(version_state), &[]).map_err(|_| ServerAppendError::InvalidUpdate)?;
        let edit = restore_update(&doc, &version).map_err(|_| ServerAppendError::InvalidUpdate)?;
        Ok(CopyRestore { update: edit.bytes().to_vec(), current, database_id })
    }

    fn stored(&self, document: &DocumentId) -> Result<Loaded, ServerAppendError> {
        let database = self.database().map_err(|_| ServerAppendError::Storage)?;
        database.yjs_load(document).map_err(|failure| ServerAppendError::of_store(&failure))
    }

    /// A document built from `loaded` with the server client id, that id, and the weight that it holds.
    fn copy_of(&self, loaded: &Loaded) -> Result<(YDoc, u64, Weight), ServerAppendError> {
        let database = self.database().map_err(|_| ServerAppendError::Storage)?;
        let server_id = server_client_id(database.database_id().map_err(|_| ServerAppendError::Storage)?);
        let limits = self.limits().read_limits.clone();
        let weight = self.apply_budget().take(weight_of_load(loaded, &limits)).ok_or(ServerAppendError::ServerBusy)?;
        let log: Vec<Vec<u8>> = loaded.log.iter().map(|(_, update)| update.clone()).collect();
        let doc = YDoc::load_with_limits(server_id, limits, loaded.checkpoint.as_deref(), &log).map_err(|_| ServerAppendError::Storage)?;
        Ok((doc, server_id, weight))
    }

    /// Ruling 9: `update` writes no new block of the server id, and deletes none that the document does not hold.
    fn check_server_id(&self, vector: &[u8], update: &[u8], server_id: u64) -> Result<(), ServerAppendError> {
        let scan = scan_update(update, &self.limits().read_limits).map_err(|_| ServerAppendError::InvalidUpdate)?;
        if has_new_blocks_of(vector, &scan, server_id).unwrap_or(true) || has_new_deletes_of(vector, &scan, server_id).unwrap_or(true) {
            return Err(ServerAppendError::InvalidUpdate);
        }
        Ok(())
    }
}
