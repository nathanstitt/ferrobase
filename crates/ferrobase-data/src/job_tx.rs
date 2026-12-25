//! The `db.transaction` of a job run at an order number (spec 11.4; G130). Its key stores the hash of the writes that
//! it made and of the authority of each read. A run again runs the callback again and compares: the same hash is rolled
//! back and gets the stored answer; another one is new work.
use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use crate::{
    Authority,
    database::{Op, Writing},
    names::{CollectionName, RowId},
    scalar::Value,
    server_read::get_on,
    session::TxRequest,
    write_key::{PayloadHash, enqueue_hash, job_events_hash, job_write_hash, kv_hash, put_authority, put_user, sql_hash},
};

/// The start of the stored hash of a transaction. With it, the begin of a transaction knows that the key at its place is
/// the key of a transaction: a record write or an event write at that place has a whole SHA-256 there.
const TAG: &[u8; 8] = b"fbjobtx\0";

/// The start of the collection text of a delete in `_writes.created`: no collection name has it, so no create matches it.
const DELETED: char = '-';

/// The start of the collection text of the ids of a replaced key in `_writes.created`, in their order: no collection
/// name has it, so no create and no delete matches it.
const REUSE: char = '*';

/// The `_writes.created` list of a replaced key: `created` of the key that it replaces and of the new one, so that the
/// rows of the run stay its rows, then the ids `ids` that a run again takes at this place. The first of these entries is
/// empty and says that the key replaced one, also with no id.
pub(crate) fn replaced_list(created: impl IntoIterator<Item = (String, String)>, ids: &[(String, String)]) -> Vec<(String, String)> {
    let kept: BTreeSet<(String, String)> = created.into_iter().filter(|(collection, _)| !collection.starts_with(REUSE)).collect();
    let marked = |collection: &str, id: &str| (format!("{REUSE}{collection}"), id.to_string());
    let reused = std::iter::once(marked("", "")).chain(ids.iter().map(|(collection, id)| marked(collection, id)));
    kept.into_iter().chain(reused).collect()
}

/// The ids that [`replaced_list`] put in `created`; `None` for a key that replaced none.
pub(crate) fn reused_ids(created: Vec<(String, String)>) -> Option<Vec<(String, String)>> {
    let mut marked = created.into_iter().filter_map(|(collection, id)| Some((collection.strip_prefix(REUSE)?.to_string(), id)));
    marked.next()?;
    Some(marked.collect())
}

/// The `(collection, id)` of each create and of each delete of a transaction.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Touched {
    pub(crate) created: BTreeSet<(String, String)>,
    pub(crate) deleted: BTreeSet<(String, String)>,
}

impl Touched {
    /// The list that `_writes.created` stores: the creates, and the deletes with [`DELETED`] before the collection.
    pub(crate) fn stored(&self) -> Vec<(String, String)> {
        let deleted = self.deleted.iter().map(|(collection, id)| (format!("{DELETED}{collection}"), id.clone()));
        self.created.iter().cloned().chain(deleted).collect()
    }

    /// The reverse of [`Touched::stored`].
    pub(crate) fn parse(stored: Vec<(String, String)>) -> Touched {
        let mut touched = Touched::default();
        for (collection, id) in stored.into_iter().filter(|(collection, _)| !collection.starts_with(REUSE)) {
            match collection.strip_prefix(DELETED) {
                Some(collection) => touched.deleted.insert((collection.to_string(), id)),
                None => touched.created.insert((collection, id)),
            };
        }
        touched
    }
}

/// The writes of the open transaction of a job run.
#[derive(Default)]
pub(crate) struct JobTx {
    hasher: Sha256,
    /// The requests that write and did not fail. With none, the key stores no answer.
    writes: usize,
    pub(crate) touched: Touched,
    /// A run again (the key of the place is stored): what the first run created and deleted there.
    replay: Option<Touched>,
}

/// What one request adds to the hash of the transaction.
pub(crate) enum Part {
    /// A read, with its authority: it counts whether it fails or not.
    Read(PayloadHash),
    /// A write: it counts when it does not fail.
    Write(PayloadHash, Touched),
}

impl JobTx {
    /// The writes of a transaction whose key is stored when `replay` holds what the first run touched.
    pub(crate) fn new(replay: Option<Touched>) -> JobTx {
        JobTx { replay, ..JobTx::default() }
    }

    /// The hash that the key of the transaction stores.
    pub(crate) fn hash(&self) -> PayloadHash {
        let parts = self.hasher.clone().finalize();
        let mut hash = PayloadHash::default();
        for (to, from) in hash.iter_mut().zip(TAG.iter().chain(parts.iter())) {
            *to = *from;
        }
        hash
    }

    /// True when a write of the transaction did not fail.
    pub(crate) fn wrote(&self) -> bool {
        self.writes > 0
    }

    /// Adds the part of a request. `failed` is the outcome of the request.
    pub(crate) fn add(&mut self, part: Part, failed: bool) {
        match part {
            Part::Read(hash) => self.hasher.update(hash),
            Part::Write(hash, touched) if !failed => {
                self.hasher.update(hash);
                self.writes += 1;
                self.touched.created.extend(touched.created);
                self.touched.deleted.extend(touched.deleted);
            }
            Part::Write(..) => {}
        }
    }

    /// Drops each delete of a run again that the first run made of a row that is gone, so that the comparison can
    /// finish. The hash is of the request as the code sent it ([`part`]), so this changes no comparison. The creates of
    /// rows that an earlier run made are updates already (`TxRequest::JobWrite`).
    pub(crate) fn adjust(&self, w: &Writing<'_, '_>, request: &mut TxRequest) {
        let (Some(first), TxRequest::Write { ops, .. }) = (&self.replay, request) else { return };
        ops.retain(|op| match op {
            // Only a read that found no row drops a delete: a failed one leaves it, and it then fails as a delete.
            Op::Delete { collection, id } => {
                !(first.deleted.contains(&(collection.to_string(), id.as_str().to_string())) && exists(w, collection, id) == Some(false))
            }
            Op::Insert { .. } | Op::Update { .. } => true,
        });
    }
}

/// Whether the row `id` is stored, as the transaction sees it: `None` when the read failed.
fn exists(w: &Writing<'_, '_>, collection: &CollectionName, id: &RowId) -> Option<bool> {
    get_on(w.conn, w.schema, &Authority::Full, collection, id, (None, None)).ok().map(|row| row.is_some())
}

/// What `request` adds to the hash of a transaction: `None` for a request that neither reads nor writes. A raw statement
/// is given as a write; one that only reads is [`raw_read`].
pub(crate) fn part(request: &TxRequest) -> Option<Part> {
    let mut touched = Touched::default();
    let hash = match request {
        TxRequest::Get { authority, .. } | TxRequest::Find { authority, .. } | TxRequest::Aggregate { authority, .. } => {
            return Some(read(authority));
        }
        TxRequest::Check { user, .. } => {
            let mut hasher = Sha256::new();
            hasher.update(b"read");
            put_user(&mut hasher, user);
            return Some(Part::Read(hasher.finalize().into()));
        }
        TxRequest::Write { authority, ops, .. } => {
            for op in ops {
                match op {
                    Op::Insert { collection, row } => {
                        if let Some(Value::Text(id)) = row.get("id") {
                            touched.created.insert((collection.to_string(), id.clone()));
                        }
                    }
                    Op::Delete { collection, id } => {
                        touched.deleted.insert((collection.to_string(), id.as_str().to_string()));
                    }
                    Op::Update { .. } => {}
                }
            }
            job_write_hash(authority, ops)
        }
        TxRequest::Sql { text, params, .. } => sql_hash(text, params),
        TxRequest::Enqueue(job) => enqueue_hash(job),
        // A KV read has full authority.
        TxRequest::Kv(op) => match kv_hash(op) {
            Some(hash) => hash,
            None => return Some(read(&Authority::Full)),
        },
        TxRequest::AuditEvent(event) => job_events_hash(std::slice::from_ref(event)),
        _ => return None,
    };
    Some(Part::Write(hash, touched))
}

/// A raw statement that only reads: full authority, as each raw statement has.
pub(crate) fn raw_read() -> Part {
    read(&Authority::Full)
}

/// A read with `authority`: its result is not part of the hash.
fn read(authority: &Authority) -> Part {
    let mut hasher = Sha256::new();
    hasher.update(b"read");
    put_authority(&mut hasher, authority);
    Part::Read(hasher.finalize().into())
}

/// True for the stored hash of a transaction of a job run.
pub(crate) fn is_transaction_hash(hash: &[u8]) -> bool {
    hash.starts_with(TAG)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{kv::KvOp, test_id};

    fn hash_of(parts: Vec<(Part, bool)>) -> (PayloadHash, bool) {
        let mut job = JobTx::default();
        for (part, failed) in parts {
            job.add(part, failed);
        }
        (job.hash(), job.wrote())
    }

    fn delete(name: &str) -> Part {
        let collection = CollectionName::parse("demo/docs").unwrap();
        let ops = vec![Op::Delete { collection, id: RowId::from(test_id(name)) }];
        part(&TxRequest::Write { authority: Authority::Full, ops, records: false }).unwrap()
    }

    fn user_read(name: &str, role: &str) -> Part {
        read(&Authority::User(crate::test_user(test_id(name), role)))
    }

    #[test]
    fn a_stored_hash_of_a_transaction_has_the_tag() {
        let (hash, wrote) = hash_of(Vec::new());
        assert!(is_transaction_hash(&hash) && !wrote);
        assert!(!is_transaction_hash(&sql_hash("DELETE FROM a", &[])));
        assert!(!is_transaction_hash(b"fbjobt"));
    }

    #[test]
    fn a_kv_read_and_a_raw_read_are_reads_and_a_failed_write_is_nothing() {
        let get = TxRequest::Kv(KvOp::Get { package: "demo".into(), key: "k".into() });
        assert!(matches!(part(&get), Some(Part::Read(_))));
        assert!(matches!(raw_read(), Part::Read(_)));
        assert!(part(&TxRequest::Rollback).is_none());
        assert_eq!(hash_of(vec![(delete("a"), true)]), hash_of(Vec::new()));
        assert!(hash_of(vec![(delete("a"), false)]).1);
    }

    #[test]
    fn the_hash_sees_the_user_and_the_role_of_a_read_also_of_a_failed_one() {
        let base = hash_of(vec![(user_read("a", "member"), false)]);
        assert_eq!(base, hash_of(vec![(user_read("a", "member"), true)]));
        for other in [user_read("b", "member"), user_read("a", "admin"), raw_read()] {
            assert_ne!(base, hash_of(vec![(other, false)]));
        }
    }

    #[test]
    fn a_replaced_key_keeps_its_ids_in_order_apart_from_its_rows() {
        let pair = |name: &str| ("demo/docs".to_string(), name.to_string());
        let first = replaced_list([pair("b")], &[pair("z"), pair("a")]);
        assert_eq!(reused_ids(first.clone()), Some(vec![pair("z"), pair("a")]));
        assert_eq!(Touched::parse(first.clone()).created, [pair("b")].into());
        assert_eq!(reused_ids(replaced_list(first, &[])), Some(Vec::new()));
        assert_eq!(reused_ids(vec![pair("b")]), None);
    }

    #[test]
    fn the_stored_list_keeps_creates_and_deletes_apart() {
        let pair = |name: &str| ("demo/docs".to_string(), name.to_string());
        let touched = Touched { created: [pair("c")].into(), deleted: [pair("d")].into() };
        let stored = touched.stored();
        assert!(!stored.contains(&pair("d")));
        assert_eq!(Touched::parse(stored), touched);
    }
}
