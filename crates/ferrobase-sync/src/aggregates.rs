//! Live aggregates of a connection (spec section 8.5): what the connection keeps for each, when one is
//! dirty and due, the start of its re-run (a future of the connection's loop of its own, which does not make
//! the connection busy), and the `aggChange` of its answer. The serve loop that calls these is in `server.rs`.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
};

use ferrobase_data::{AggregateQuery, AggregateSnapshot, CollectionName, Expr, Group, Scalar};
use sha2::{Digest, Sha256};
use tracing::{Span, field::Empty};

use crate::{
    protocol::{Limit, ServerMessage},
    server::{AggResult, Connection, Counters, Ended, RERUN_COUNTS, end_with, error, permitted_query, query_limit, with_limit},
};

/// The key of a group: the values of the group fields. A group field is never a real or json, so the key
/// holds null, bool, int and text; `Ord` puts them in that order, and a real by `total_cmp` (it never
/// occurs), so that a key is a key of a map.
#[derive(Debug, Clone)]
pub(crate) struct GroupKey(pub(crate) Vec<Scalar>);

impl GroupKey {
    fn rank(value: &Scalar) -> u8 {
        match value {
            Scalar::Null => 0,
            Scalar::Bool(_) => 1,
            Scalar::Int(_) => 2,
            Scalar::Real(_) => 3,
            Scalar::Text(_) => 4,
        }
    }

    fn compare(left: &Scalar, right: &Scalar) -> std::cmp::Ordering {
        match (left, right) {
            (Scalar::Bool(left), Scalar::Bool(right)) => left.cmp(right),
            (Scalar::Int(left), Scalar::Int(right)) => left.cmp(right),
            (Scalar::Real(left), Scalar::Real(right)) => left.total_cmp(right),
            (Scalar::Text(left), Scalar::Text(right)) => left.as_bytes().cmp(right.as_bytes()),
            _ => Self::rank(left).cmp(&Self::rank(right)),
        }
    }
}

impl PartialEq for GroupKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for GroupKey {}

impl PartialOrd for GroupKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for GroupKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .iter()
            .zip(&other.0)
            .map(|(left, right)| Self::compare(left, right))
            .find(|order| order.is_ne())
            .unwrap_or_else(|| self.0.len().cmp(&other.0.len()))
    }
}

/// A live aggregate of a connection: what it asked for and what the client holds, so that the next query
/// can send the difference (the groups are the client's collection: key to values).
pub(crate) struct LiveAggregate {
    collection: CollectionName,
    /// The client's filter as it came; `Database::query_aggregate` masks it itself.
    filter: Option<Expr>,
    /// The request that the data layer accepted.
    query: AggregateQuery,
    /// The groups that the client holds: the key of each, with a fingerprint of its values (`fingerprint`), not
    /// the values: a value can be a long text. At most `ferrobase_data::MAX_GROUPS` keys, which the answer that
    /// carried them bounded to `ferrobase_data::MAX_AGGREGATE_BYTES` in all.
    groups: BTreeMap<GroupKey, u128>,
    /// The `seq` of the read transaction that gave `groups`. A commit at or below it needs no new query.
    synced_seq: u64,
    /// The highest commit that the connection handled and that can change the aggregate (its collection or a
    /// dependency of its read rule). A re-run whose read is below it leaves the aggregate dirty.
    last_relevant: u64,
    /// The number of this aggregate on its connection: unique, so that a re-run's answer never reaches a later
    /// aggregate that took the same id.
    generation: u64,
    /// A commit above `synced_seq` changed the collection or a dependency of its read rule: the next turn of
    /// the loop after `last_run + Limits::aggregate_interval` queries the aggregate again. Set and cleared
    /// only through `mark_dirty` and `clear_dirty`, which keep the hub's count of dirty aggregates.
    dirty: bool,
    /// When the last query of the aggregate (the snapshot, or a later run) ended.
    last_run: tokio::time::Instant,
    /// The hub's counters: the count of dirty aggregates.
    counters: Arc<Counters>,
}

impl LiveAggregate {
    /// The collection that the aggregate reads.
    pub(crate) fn collection(&self) -> &CollectionName {
        &self.collection
    }

    /// A live aggregate after its snapshot: the groups that the client got, at `seq`, and not dirty.
    pub(crate) fn new(
        collection: CollectionName,
        filter: Option<Expr>,
        query: AggregateQuery,
        groups: &[Group],
        seq: u64,
        generation: u64,
        counters: Arc<Counters>,
    ) -> LiveAggregate {
        let live = LiveAggregate {
            collection,
            filter,
            query,
            groups: fingerprints(groups),
            synced_seq: seq,
            last_relevant: 0,
            generation,
            dirty: false,
            last_run: tokio::time::Instant::now(),
            counters,
        };
        // Sizes and names only: the filter, the group keys and the values are the client's and the rows' data.
        tracing::debug!(
            collection = %live.collection,
            group_fields = live.query.group_by.len(),
            measures = live.query.measures.len(),
            filtered = live.filter.is_some(),
            groups = live.groups.len(),
            synced_seq = live.synced_seq,
            "an aggregate is live"
        );
        live
    }

    /// Marks the aggregate dirty when commit `seq` can change it: the commit is above `synced_seq` (its last
    /// query did not read it) and it changed the aggregate's collection (`touched`) or a dependency of its
    /// read rule (`affected`: the collections whose read rule reads a touched collection). No query runs here.
    pub(crate) fn follow_commit(&mut self, seq: u64, touched: &BTreeSet<&CollectionName>, affected: &BTreeSet<CollectionName>) {
        if !touched.contains(&self.collection) && !affected.contains(&self.collection) {
            return;
        }
        self.last_relevant = self.last_relevant.max(seq);
        if seq > self.synced_seq {
            self.mark_dirty();
        }
    }

    fn mark_dirty(&mut self) {
        if !self.dirty {
            self.dirty = true;
            self.counters.aggregate_dirty();
        }
    }

    fn clear_dirty(&mut self) {
        if self.dirty {
            self.dirty = false;
            self.counters.aggregate_settled();
        }
    }

    /// When the aggregate is due to run again: `None` when it is not dirty, or when the time is past the
    /// clock's range (it never runs then).
    fn due(&self, interval: std::time::Duration) -> Option<tokio::time::Instant> {
        if self.dirty { self.last_run.checked_add(interval) } else { None }
    }
}

impl Drop for LiveAggregate {
    /// An aggregate that ends dirty (`unsub`, an error, the end of the connection) leaves the count.
    fn drop(&mut self) {
        self.clear_dirty();
    }
}

/// A fingerprint of the values of a group: the first 16 bytes of SHA-256 over their JSON (the measures in name
/// order). Two different values have the same fingerprint with a chance of about 2^-128, so the diff of a re-run
/// compares fingerprints and keeps no value.
fn fingerprint(values: &BTreeMap<String, Scalar>) -> u128 {
    struct HashWriter(Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut hash = HashWriter(Sha256::new());
    // A map of scalars always serializes; an error would only make two values look equal to the same digest.
    let _ = serde_json::to_writer(&mut hash, values);
    let digest = hash.0.finalize();
    let mut first = [0_u8; 16];
    first.copy_from_slice(&digest[..16]);
    u128::from_be_bytes(first)
}

/// The key and the fingerprint of the values of each group.
fn fingerprints(groups: &[Group]) -> BTreeMap<GroupKey, u128> {
    groups.iter().map(|group| (GroupKey(group.key.clone()), fingerprint(&group.values))).collect()
}

/// The re-run of a dirty live aggregate, in flight: the aggregate's id and number, and the query, which waits
/// for a permit of `AGGREGATE_QUERY_PERMITS` and then runs on a blocking thread. Dropping it drops the wait (or,
/// for a query that runs, its permit when the query ends).
pub(crate) struct Rerun {
    id: String,
    generation: u64,
    span: Span,
    work: std::pin::Pin<Box<dyn std::future::Future<Output = AggResult> + Send>>,
}

/// Ends when the re-run in flight has its result; pending for ever when there is none.
pub(crate) async fn rerun_result(rerun: &mut Option<Rerun>) -> AggResult {
    match rerun {
        Some(rerun) => rerun.work.as_mut().await,
        None => std::future::pending().await,
    }
}

impl Connection {
    /// The time at which the first dirty aggregate is due to run again, or `None` when no aggregate is dirty.
    pub(crate) fn next_aggregate_run(&self) -> Option<tokio::time::Instant> {
        let interval = self.hub.limits.aggregate_interval;
        self.session.as_ref()?.aggregates.values().filter_map(|aggregate| aggregate.due(interval)).min()
    }

    /// Starts the re-run of the dirty aggregate that is due first (spec section 8.5) as the connection's re-run
    /// in flight (`Connection::rerun`): it waits for a permit of `AGGREGATE_QUERY_PERMITS` and runs on a blocking
    /// thread while the task loop handles commits and client frames as they come. The task loop calls it only
    /// when no re-run is in flight, so a connection has at most one.
    pub(crate) fn start_rerun(&mut self) {
        let now = tokio::time::Instant::now();
        let interval = self.hub.limits.aggregate_interval;
        let Some(session) = self.session.as_ref() else {
            // No session holds no aggregate, so the timer never fires for one.
            tracing::error!("an aggregate re-run is due on a connection with no session");
            return;
        };
        let Some(database) = self.hub.database.get().cloned() else {
            // A session exists only after `hello` found the database: this does not occur. The connection
            // closes, so that the timer does not fire again at once for the same aggregate.
            tracing::error!("an aggregate re-run is due on a hub with no database; the connection closes");
            self.closing = true;
            return;
        };
        let Some((due, id, aggregate)) = session
            .aggregates
            .iter()
            .filter_map(|(id, aggregate)| aggregate.due(interval).map(|due| (due, id, aggregate)))
            .min_by_key(|(due, ..)| *due)
        else {
            tracing::debug!("the timer fired, but no aggregate is dirty");
            return;
        };
        if due > now {
            // The timer fired before the time of the earliest dirty aggregate (tokio's timer does not do
            // this). The aggregate is skipped now; the loop's timer waits for `due` again, which is in the
            // future, so the timer does not fire again at once for it.
            tracing::warn!(id = %id, "an aggregate re-run is not due yet; it waits for its time");
            return;
        }
        let (id, generation) = (id.clone(), aggregate.generation);
        let span = tracing::debug_span!("aggregate", id = %id, collection = %aggregate.collection, seq = Empty, code = Empty);
        let (user, collection, filter, query) =
            (session.user.clone(), aggregate.collection.clone(), aggregate.filter.clone(), aggregate.query.clone());
        let counters = self.hub.counters.clone();
        let work = permitted_query(&self.hub.counters, &self.hub.aggregate_permits, RERUN_COUNTS, span.clone(), move || {
            counters.aggregate_queries.fetch_add(1, Ordering::Relaxed);
            database.query_aggregate(&user, &collection, filter.as_ref(), &query)
        });
        self.rerun = Some(Rerun { id, generation, span, work });
    }

    /// Drops the re-run in flight when its aggregate has ended (an `unsub`, an error, or a new aggregate that
    /// took the id): its answer would be for no live aggregate, and dropping it frees its wait for a permit.
    pub(crate) fn drop_stale_rerun(&mut self) {
        let Some(rerun) = &self.rerun else { return };
        let live = self
            .session
            .as_ref()
            .and_then(|session| session.aggregates.get(&rerun.id))
            .is_some_and(|aggregate| aggregate.generation == rerun.generation);
        if !live {
            tracing::debug!(id = %rerun.id, "the aggregate of a re-run in flight ended; the re-run is dropped");
            self.rerun = None;
        }
    }

    /// Answers a re-run: keeps the new groups and gives the `aggChange` of the difference from the groups
    /// that the client holds, or nothing when no group changed. The frame's `seq` is the number of the
    /// query's read transaction, which becomes the aggregate's `synced_seq`. The frame goes out as a send of its
    /// own, between two turns of the loop, so never between a commit's `change` frames and its `commit` frame.
    /// An answer for an aggregate that ended, or for an earlier aggregate of the same id, is dropped.
    ///
    /// The dirty mark is cleared only when no commit that the connection handled and that can change the
    /// aggregate is above the query's number (`LiveAggregate::last_relevant`): such a commit came while the
    /// re-run was in flight, after its read. A commit that the connection handles later and that is above the
    /// query's number makes the aggregate dirty again, so no commit is lost.
    ///
    /// A storage failure (also closed permits or a failed task) sets `closing` and gives no frame, as a
    /// change-feed query does. Any other failure (`too_many_groups`, `aggregate_overflow`) ends the
    /// aggregate: it is removed, and an `error` frame with its id tells the client that its groups are stale.
    pub(crate) fn finish_rerun(&mut self, rerun: Rerun, result: AggResult) -> Vec<ServerMessage> {
        let Rerun { id, generation, span, .. } = rerun;
        let _entered = span.enter();
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let Some(aggregate) = session.aggregates.get_mut(&id).filter(|aggregate| aggregate.generation == generation) else {
            tracing::debug!("the answer of a re-run whose aggregate ended is dropped");
            return Vec::new();
        };
        let (code, message, limit) = match result {
            Some(Ok(Ok(snapshot))) => return apply_rerun(aggregate, id, snapshot),
            None => ("storage", "the permits of the aggregate re-runs are closed".to_string(), None),
            Some(Err(failure)) => ("storage", failure.to_string(), None),
            Some(Ok(Err(failure))) => (failure.code(), failure.to_string(), query_limit(&failure, Limit::Subscription)),
        };
        let Ended { code, message, limit } = end_with(&aggregate.collection, "aggregate", code, message, limit);
        Span::current().record("code", code);
        if code == "storage" {
            self.closing = true;
            return Vec::new();
        }
        session.remove(&id);
        vec![with_limit(error(code, message, Some(id)), limit)]
    }
}

/// Keeps the groups of a re-run's query and gives the `aggChange` of the difference from the groups that
/// the client held, or nothing when no group changed; see `Connection::finish_rerun`.
fn apply_rerun(aggregate: &mut LiveAggregate, id: String, snapshot: AggregateSnapshot) -> Vec<ServerMessage> {
    let AggregateSnapshot { groups, seq } = snapshot;
    Span::current().record("seq", seq);
    let fresh = fingerprints(&groups);
    let deletes: Vec<Vec<Scalar>> = aggregate.groups.keys().filter(|key| !fresh.contains_key(*key)).map(|key| key.0.clone()).collect();
    // The upserts carry the fresh values of the re-run's result; the fingerprints only say which changed.
    let upserts: Vec<Group> = groups
        .into_iter()
        .filter(|group| {
            let key = GroupKey(group.key.clone());
            aggregate.groups.get(&key) != fresh.get(&key)
        })
        .collect();
    // Sizes and numbers only: the keys and the values are the rows' data.
    tracing::debug!(groups = fresh.len(), upserts = upserts.len(), deletes = deletes.len(), seq, "an aggregate ran");
    aggregate.groups = fresh;
    aggregate.synced_seq = aggregate.synced_seq.max(seq);
    aggregate.last_run = tokio::time::Instant::now();
    if aggregate.last_relevant <= seq {
        aggregate.clear_dirty();
    }
    if upserts.is_empty() && deletes.is_empty() {
        return Vec::new();
    }
    vec![ServerMessage::AggChange { agg: id, seq, upserts, deletes }]
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use ferrobase_data::{AggregateQuery, CollectionName, Group, Scalar};

    use super::{LiveAggregate, fingerprint};

    fn group(key: &str, last: &str) -> Group {
        Group { key: vec![Scalar::Text(key.into())], values: BTreeMap::from([("last".to_string(), Scalar::Text(last.into()))]) }
    }

    /// A live aggregate keeps the keys and 16 bytes for each group, not the values: after an answer whose values
    /// hold 2 MB of text, what it keeps is the size of its keys.
    #[test]
    fn a_live_aggregate_keeps_keys_and_fingerprints_not_values() {
        let long = "x".repeat(1_000_000);
        let groups = vec![group("a", &long), group("b", &long)];
        let live = LiveAggregate::new(
            CollectionName::parse("notes/items").unwrap(),
            None,
            AggregateQuery { group_by: vec!["title".into()], measures: Vec::new() },
            &groups,
            1,
            1,
            Arc::default(),
        );
        let kept: usize = live
            .groups
            .keys()
            .map(|key| key.0.iter().map(|value| if let Scalar::Text(text) = value { text.len() } else { 8 }).sum::<usize>())
            .sum();
        assert_eq!((live.groups.len(), kept), (2, 2));
        assert_eq!(std::mem::size_of_val(live.groups.values().next().unwrap()), 16);
    }

    #[test]
    fn the_fingerprint_tells_values_apart() {
        let values = |text: &str| BTreeMap::from([("last".to_string(), Scalar::Text(text.into()))]);
        assert_eq!(fingerprint(&values("a")), fingerprint(&values("a")));
        assert_ne!(fingerprint(&values("a")), fingerprint(&values("b")));
        let int = BTreeMap::from([("n".to_string(), Scalar::Int(1))]);
        let real = BTreeMap::from([("n".to_string(), Scalar::Real(1.0))]);
        assert_ne!(fingerprint(&int), fingerprint(&real), "an int and a real of the same number differ on the wire");
    }
}
