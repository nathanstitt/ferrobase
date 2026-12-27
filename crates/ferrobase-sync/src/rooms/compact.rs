//! The loads of a room from the store, its compaction (spec 2d section 11.3), the checkpoint of a park (section 11.1),
//! and the apply budget of the hub (ruling 32).
//!
//! A compaction and a park checkpoint encode the committed state, read from the store (the checkpoint and the log up to
//! the last sequence, in one read transaction), never the room's document in memory: that document also holds the
//! updates of batches that are not committed yet, and one of them can still be refused.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_data::{
    Database,
    yjs::{Compacted, DocTarget, DocumentId, Loaded, StoreError},
};
use ferrobase_yjs::{ReadLimits, UpdateScan, YDoc, clocks_of, server_client_id};

use super::OpenRefusal;
use crate::limits::YjsLimits;

/// A document as a load from the store built it.
pub(crate) struct Load {
    /// The document, with all the committed content.
    pub(crate) doc: YDoc,
    /// The server client id of the document.
    pub(crate) server_id: u64,
    /// The row field of the document.
    pub(crate) target: DocTarget,
    /// The document sequence of the load.
    pub(crate) seq: u64,
    /// The sequence that the derived text of the document holds.
    pub(crate) text_seq: u64,
    /// The state vector of the committed state, as a map.
    pub(crate) committed: BTreeMap<u64, u64>,
    /// The bytes and rows of the log after the checkpoint, and the bytes of the checkpoint.
    pub(crate) log: (u64, u64, u64),
    /// The size of the encoded full state.
    pub(crate) state_bytes: u64,
    /// The weight that the load took from the apply budget before it built the document, when it was given one; it goes
    /// back with the load.
    pub(crate) _held: Option<Weight>,
}

/// The apply weight of the stored parts of a document: the scan of the checkpoint and of each log batch (a part that
/// does not scan does not load either, and adds nothing).
pub(crate) fn weight_of_parts<'a>(parts: impl Iterator<Item = &'a [u8]>, limits: &ReadLimits) -> u64 {
    parts.filter_map(|part| ferrobase_yjs::scan_update(part, limits).ok()).fold(0, |total, scan| total.saturating_add(weight_of(&scan)))
}

/// The apply weight of the stored parts that `loaded` holds.
pub(crate) fn weight_of_load(loaded: &Loaded, limits: &ReadLimits) -> u64 {
    let parts = loaded.checkpoint.iter().chain(loaded.log.iter().map(|(_, update)| update)).map(Vec::as_slice);
    weight_of_parts(parts, limits)
}

/// The refusal of a failure of the store: a stop round of the WAL ceiling is `server_busy` (try again), another failure
/// `storage`.
pub(crate) fn store_refusal(failure: &StoreError) -> OpenRefusal {
    match failure {
        StoreError::UnknownDocument(_) => OpenRefusal::UnknownDocument,
        StoreError::Busy => OpenRefusal::ServerBusy,
        _ => OpenRefusal::Storage,
    }
}

/// A length as a `u64`.
pub(crate) fn len_of(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

/// The apply weight of an update (ruling 32): 400 bytes for each struct and 48 bytes for each delete range of its scan.
pub(crate) fn weight_of(scan: &UpdateScan) -> u64 {
    scan.structs.saturating_mul(400).saturating_add(scan.delete_ranges().saturating_mul(48))
}

/// Reads `document` from the store and builds it (spec 11.1), with `server_id` (the room's id for a copy of its committed
/// state; `None` for a load of the room, which reads the database id now: a first load, a rebuild and a reload, rulings 9
/// and 46) and the read limits `limits` (ruling 25). With `budget`, the weight of the stored parts is taken from it
/// before the document is built (ruling 32, M-7): a full budget is `ServerBusy`. It runs on a blocking thread: the replay
/// is CPU work.
pub(crate) fn load_document(
    database: &Database,
    document: &DocumentId,
    limits: &ReadLimits,
    server_id: Option<u64>,
    budget: Option<&Arc<ApplyBudget>>,
) -> Result<Load, OpenRefusal> {
    let loaded = database.yjs_load(document).map_err(|failure| store_refusal(&failure))?;
    let server_id = match server_id {
        Some(id) => id,
        None => server_client_id(database.database_id().map_err(|_| OpenRefusal::Storage)?),
    };
    let parts = loaded.checkpoint.iter().chain(loaded.log.iter().map(|(_, update)| update)).map(Vec::as_slice);
    let weight = weight_of_parts(parts, limits);
    let held = match budget {
        Some(budget) => Some(budget.take(weight).ok_or(OpenRefusal::ServerBusy)?),
        None => None,
    };
    let log: Vec<Vec<u8>> = loaded.log.into_iter().map(|(_, update)| update).collect();
    let doc = YDoc::load_with_limits(server_id, limits.clone(), loaded.checkpoint.as_deref(), &log).map_err(|_| OpenRefusal::Storage)?;
    let committed = doc.state_vector().ok().and_then(|vector| clocks_of(&vector).ok()).ok_or(OpenRefusal::Storage)?;
    let state_bytes = doc.encode_state().map(|state| len_of(&state)).map_err(|_| OpenRefusal::Storage)?;
    let checkpoint_bytes = loaded.checkpoint.as_deref().map_or(0, len_of);
    Ok(Load {
        doc,
        server_id,
        target: loaded.target,
        seq: loaded.seq,
        text_seq: loaded.text_seq,
        committed,
        log: (loaded.log_bytes, loaded.log_rows, checkpoint_bytes),
        state_bytes,
        _held: held,
    })
}

/// True when the compaction rule of spec 11.3 says that a log of `log_bytes` and `log_rows` over a checkpoint of
/// `checkpoint_bytes` compacts now.
pub(crate) fn compaction_due(limits: &YjsLimits, log_bytes: u64, log_rows: u64, checkpoint_bytes: u64) -> bool {
    // The ratio in millionths: a `Duration` of that many seconds gives it with no float cast.
    let millionths = Duration::try_from_secs_f64(limits.compact_ratio).map_or(0, |ratio| ratio.as_micros());
    let ratio_bytes = u64::try_from(u128::from(checkpoint_bytes).saturating_mul(millionths) / 1_000_000).unwrap_or(u64::MAX);
    log_bytes > limits.compact_log_bytes.max(ratio_bytes) || log_rows > limits.compact_max_rows
}

/// Writes a checkpoint of the committed state of `document` (spec 11.3): one read transaction gives the checkpoint and
/// the log up to the last sequence S; the state is encoded (GC on) and written with S, and the rows at or below S are
/// pruned in one transaction (checklist 4). With `only_when_log`, a document with no log row writes nothing (a park).
/// The copy takes the apply weight of its stored parts from `budget` before it is built (ruling 32, M-7); a full budget
/// writes nothing now (the next compaction or the next park writes it). The store writes nothing for an `S` below its
/// checkpoint (C-1). Both run on the Yjs writer task only, so `S` only grows. `after_read` runs between the read and the
/// build (a test gate). Gives the size of the new checkpoint and the log counters after it, or `None` when nothing was
/// written.
pub(crate) fn checkpoint(
    database: &Database,
    document: &DocumentId,
    limits: &ReadLimits,
    only_when_log: bool,
    budget: &Arc<ApplyBudget>,
    after_read: impl FnOnce(),
) -> Result<Option<(u64, Compacted)>, StoreError> {
    let loaded = database.yjs_load(document)?;
    if only_when_log && loaded.log_rows == 0 {
        return Ok(None);
    }
    after_read();
    let seq = loaded.seq;
    let (doc, _weight) = committed_copy(loaded, limits, budget)?;
    let state = doc.encode_state().map_err(|_| StoreError::Storage("the committed state of the document does not encode".into()))?;
    let bytes = len_of(&state);
    let compacted = database.yjs_compact(document, seq, state)?;
    Ok(compacted.written.then_some((bytes, compacted)))
}

/// A copy of the committed state that `loaded` holds, for a read of it (a checkpoint, the derived text): it makes no
/// edit. It takes the apply weight of its stored parts from `budget` before it is built; a full budget is
/// `StoreError::Busy`. The weight goes back when the caller drops it.
pub(crate) fn committed_copy(loaded: Loaded, limits: &ReadLimits, budget: &Arc<ApplyBudget>) -> Result<(YDoc, Weight), StoreError> {
    let Some(weight) = budget.take(weight_of_load(&loaded, limits)) else { return Err(StoreError::Busy) };
    let log: Vec<Vec<u8>> = loaded.log.into_iter().map(|(_, update)| update).collect();
    // The client id of the copy is never used: the copy makes no edit.
    let doc = YDoc::load_with_limits(0, limits.clone(), loaded.checkpoint.as_deref(), &log)
        .map_err(|_| StoreError::Storage("the committed state of the document does not load".into()))?;
    Ok((doc, weight))
}

/// The apply budget of the hub (`yjs.applyBudgetBytes`, ruling 32): the estimated memory of the applies that run now.
/// A request whose weight would take the total over it is refused at once (`server_busy`); it never waits.
pub(crate) struct ApplyBudget {
    limit: u64,
    used: Mutex<u64>,
}

/// A weight taken from the [`ApplyBudget`]; its drop gives it back, also when the apply failed.
pub(crate) struct Weight {
    budget: Arc<ApplyBudget>,
    weight: u64,
}

impl ApplyBudget {
    /// A budget of `limit` bytes.
    pub(crate) fn new(limit: u64) -> ApplyBudget {
        ApplyBudget { limit, used: Mutex::new(0) }
    }

    /// Takes `weight`, or `None` when the total would pass the limit.
    pub(crate) fn take(self: &Arc<Self>, weight: u64) -> Option<Weight> {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        let total = used.checked_add(weight).filter(|total| *total <= self.limit)?;
        *used = total;
        Some(Weight { budget: self.clone(), weight })
    }

    /// The whole budget: a larger weight is never taken.
    pub(crate) fn limit(&self) -> u64 {
        self.limit
    }

    /// The weight that the applies hold now.
    pub(crate) fn used(&self) -> u64 {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Weight {
    fn drop(&mut self) {
        let mut used = self.budget.used.lock().unwrap_or_else(PoisonError::into_inner);
        *used = used.saturating_sub(self.weight);
    }
}

#[cfg(test)]
mod tests {
    use super::compaction_due;
    use crate::limits::YjsLimits;

    #[test]
    fn a_log_compacts_past_the_ratio_of_its_checkpoint() {
        let limits = YjsLimits { compact_log_bytes: 10, compact_ratio: 0.25, compact_max_rows: 5, ..YjsLimits::default() };
        assert!(!compaction_due(&limits, 1_000, 1, 4_000));
        assert!(compaction_due(&limits, 1_001, 1, 4_000));
        // Under the floor of the log bytes, and at the row bound.
        assert!(!compaction_due(&limits, 10, 5, 0));
        assert!(compaction_due(&limits, 11, 5, 0));
        assert!(compaction_due(&limits, 0, 6, 0));
    }
}
