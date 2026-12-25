//! The `db.transaction` of a job run at an order number (spec 11.4; G130). Its key stores the hash of the writes that
//! it made. A run again runs the callback again and compares: the same writes are rolled back and get the stored answer;
//! other writes are new work.
use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use crate::{
    database::{Op, Writing},
    names::{CollectionName, RowId},
    scalar::Value,
    server_read::get_on,
    session::TxRequest,
    write_key::{PayloadHash, job_events_hash, job_write_hash},
};

/// The start of the stored hash of a transaction. With it, the begin of a transaction knows that the key at its place is
/// the key of a transaction: a record write or an event write at that place has a whole SHA-256 there.
const TAG: &[u8; 8] = b"fbjobtx\0";

/// The writes of the open transaction of a job run.
#[derive(Default)]
pub(crate) struct JobTx {
    writes: Sha256,
    /// The `(collection, id)` of each create, for `_writes.created`.
    pub(crate) created: Vec<(String, String)>,
    /// A run again (the key of the place is stored): what the first run created there.
    replay: Option<BTreeSet<(String, String)>>,
    /// The creates that became updates.
    pub(crate) as_updates: usize,
}

/// What one request adds to the writes of the transaction, when it does not fail.
pub(crate) struct Written {
    hash: PayloadHash,
    created: Vec<(String, String)>,
}

impl JobTx {
    /// The writes of a transaction whose key is stored when `replay` holds what the first run created.
    pub(crate) fn new(replay: Option<BTreeSet<(String, String)>>) -> JobTx {
        JobTx { replay, ..JobTx::default() }
    }

    /// The hash that the key of the transaction stores.
    pub(crate) fn hash(&self) -> PayloadHash {
        let writes = self.writes.clone().finalize();
        let mut hash = PayloadHash::default();
        for (to, from) in hash.iter_mut().zip(TAG.iter().chain(writes.iter())) {
            *to = *from;
        }
        hash
    }

    /// Adds a request that did not fail.
    pub(crate) fn add(&mut self, written: Written) {
        self.writes.update(written.hash);
        self.created.extend(written.created);
    }

    /// Makes the writes of a run again apply to the rows as the first run left them: a create of a row that the first
    /// run created here updates it, and a delete of a row that is gone does nothing. The hash is of the request as the
    /// code sent it ([`written`]), so this changes no comparison.
    pub(crate) fn adjust(&mut self, w: &Writing<'_, '_>, request: &mut TxRequest) {
        let (Some(created), TxRequest::Write { ops, .. }) = (&self.replay, request) else { return };
        let mut kept = Vec::with_capacity(ops.len());
        for op in ops.drain(..) {
            match op {
                Op::Insert { collection, mut row } => {
                    let own = match row.get("id") {
                        Some(Value::Text(id)) if created.contains(&(collection.to_string(), id.clone())) => Some(RowId::from(id.clone())),
                        _ => None,
                    };
                    // A failed read leaves the create as it is: it then fails as a create.
                    match own.filter(|id| exists(w, &collection, id) == Some(true)) {
                        Some(id) => {
                            row.remove("id");
                            self.as_updates += 1;
                            kept.push(Op::Update { collection, id, set: row });
                        }
                        None => kept.push(Op::Insert { collection, row }),
                    }
                }
                // Only a read that found no row drops a delete. The audit log is never read here: its delete stays, and
                // is refused.
                Op::Delete { collection, id } => {
                    if crate::audit::is_audit(&collection) || exists(w, &collection, &id) != Some(false) {
                        kept.push(Op::Delete { collection, id });
                    }
                }
                op => kept.push(op),
            }
        }
        *ops = kept;
    }
}

/// Whether the row `id` is stored, as the transaction sees it: `None` when the read failed.
fn exists(w: &Writing<'_, '_>, collection: &CollectionName, id: &RowId) -> Option<bool> {
    get_on(w.conn, w.schema, &crate::Authority::Full, collection, id, (None, None)).ok().map(|row| row.is_some())
}

/// What `request` adds to the writes of a transaction: `None` for a request that writes nothing. A raw statement gives
/// its hash also when it only reads; the caller drops it then.
pub(crate) fn written(request: &TxRequest) -> Option<Written> {
    let mut created = Vec::new();
    let hash = match request {
        TxRequest::Write { authority, ops, .. } => {
            for op in ops {
                if let Op::Insert { collection, row } = op
                    && let Some(Value::Text(id)) = row.get("id")
                {
                    created.push((collection.to_string(), id.clone()));
                }
            }
            job_write_hash(authority, ops)
        }
        TxRequest::Sql { text, params, .. } => text_hash(&["sql", text, &format!("{params:?}")]),
        TxRequest::Enqueue(job) => {
            text_hash(&["enqueue", &job.package, &job.name, &job.payload, &format!("{:?}", job.key), &job.delay_ms.to_string()])
        }
        TxRequest::Kv(op) if op.writes() => text_hash(&["kv", &format!("{op:?}")]),
        TxRequest::AuditEvent(event) => job_events_hash(std::slice::from_ref(event)),
        _ => return None,
    };
    Some(Written { hash, created })
}

/// The hash of `parts`, each with its length first.
fn text_hash(parts: &[&str]) -> PayloadHash {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

/// True for the stored hash of a transaction of a job run.
pub(crate) fn is_transaction_hash(hash: &[u8]) -> bool {
    hash.starts_with(TAG)
}
