//! Live aggregates of a connection (spec section 8.5): what the connection keeps for each, when one is
//! dirty and due, the start of its re-run as the connection's pending query, and the `aggChange` of its
//! answer. The serve loop that calls these is in `server.rs`.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
};

use ferrobase_data::{AggregateQuery, AggregateSnapshot, CollectionName, Expr, Group, Scalar};
use tracing::{Span, field::Empty};

use crate::{
    protocol::ServerMessage,
    server::{AggResult, Connection, Counters, Ended, PendingQuery, RERUN_COUNTS, end_with, error, permitted_query},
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
    /// The groups that the client holds: the key of each, with its values by measure name. At most
    /// `ferrobase_data::MAX_GROUPS`, which the query enforces.
    groups: BTreeMap<GroupKey, BTreeMap<String, Scalar>>,
    /// The `seq` of the read transaction that gave `groups`. A commit at or below it needs no new query.
    synced_seq: u64,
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
    /// A live aggregate after its snapshot: the groups that the client got, at `seq`, and not dirty.
    pub(crate) fn new(
        collection: CollectionName,
        filter: Option<Expr>,
        query: AggregateQuery,
        groups: &[Group],
        seq: u64,
        counters: Arc<Counters>,
    ) -> LiveAggregate {
        let live = LiveAggregate {
            collection,
            filter,
            query,
            groups: groups.iter().map(|group| (GroupKey(group.key.clone()), group.values.clone())).collect(),
            synced_seq: seq,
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
        if seq > self.synced_seq && (touched.contains(&self.collection) || affected.contains(&self.collection)) {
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

/// The re-run of a dirty live aggregate, with what `Connection::finish_rerun` needs: the aggregate's id.
pub(crate) struct PendingRerun {
    id: String,
    span: Span,
    pub(crate) work: std::pin::Pin<Box<dyn std::future::Future<Output = AggResult> + Send>>,
}

impl Connection {
    /// The time at which the first dirty aggregate is due to run again, or `None` when no aggregate is dirty.
    pub(crate) fn next_aggregate_run(&self) -> Option<tokio::time::Instant> {
        let interval = self.hub.limits.aggregate_interval;
        self.session.as_ref()?.aggregates.values().filter_map(|aggregate| aggregate.due(interval)).min()
    }

    /// Starts the re-run of the dirty aggregate that is due first (spec section 8.5) as the connection's
    /// pending query: it waits for a permit of `AGGREGATE_QUERY_PERMITS` and runs on a blocking thread while the
    /// task loop keeps reading (a `ping` is answered; commits and other frames wait in the queues). The task
    /// loop calls it only when the connection is not busy, so one query of the connection is pending at a time.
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
        let id = id.clone();
        let span = tracing::debug_span!("aggregate", id = %id, collection = %aggregate.collection, seq = Empty, code = Empty);
        let (user, collection, filter, query) =
            (session.user.clone(), aggregate.collection.clone(), aggregate.filter.clone(), aggregate.query.clone());
        let counters = self.hub.counters.clone();
        let work = permitted_query(&self.hub.counters, &self.hub.aggregate_permits, RERUN_COUNTS, span.clone(), move || {
            counters.aggregate_queries.fetch_add(1, Ordering::Relaxed);
            database.query_aggregate(&user, &collection, filter.as_ref(), &query)
        });
        self.pending = Some(PendingQuery::Rerun(Box::new(PendingRerun { id, span, work })));
    }

    /// Answers a re-run: keeps the new groups and gives the `aggChange` of the difference from the groups
    /// that the client holds, or nothing when no group changed. The frame's `seq` is the number of the
    /// query's read transaction, which becomes the aggregate's `synced_seq`. The frame goes out as the answer
    /// of the pending query, before the commits that waited in the queue meanwhile, and so never between a
    /// commit's `change` frames and its `commit` frame.
    ///
    /// The dirty mark is cleared only when the query read every commit that the connection has handled
    /// (`last_commit`). The commits that waited in the queue are handled after the answer: one above the
    /// query's number that can change the aggregate makes it dirty again, so no commit is lost.
    ///
    /// A storage failure (also closed permits or a failed task) sets `closing` and gives no frame, as a
    /// change-feed query does. Any other failure (`too_many_groups`, `aggregate_overflow`) ends the
    /// aggregate: it is removed, and an `error` frame with its id tells the client that its groups are stale.
    pub(crate) fn finish_rerun(&mut self, pending: PendingRerun, result: AggResult) -> Vec<ServerMessage> {
        let PendingRerun { id, span, .. } = pending;
        let _entered = span.enter();
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let last_commit = session.last_commit;
        // The aggregate cannot end while its re-run is pending (an `unsub` waits in the queue).
        let Some(aggregate) = session.aggregates.get_mut(&id) else { return Vec::new() };
        let (code, message) = match result {
            Some(Ok(Ok(snapshot))) => return apply_rerun(aggregate, id, snapshot, last_commit),
            None => ("storage", "the permits of the aggregate re-runs are closed".to_string()),
            Some(Err(failure)) => ("storage", failure.to_string()),
            Some(Ok(Err(failure))) => (failure.code(), failure.to_string()),
        };
        let Ended { code, message } = end_with(&aggregate.collection, "aggregate", code, message);
        Span::current().record("code", code);
        if code == "storage" {
            self.closing = true;
            return Vec::new();
        }
        session.remove(&id);
        vec![error(code, message, Some(id))]
    }
}

/// Keeps the groups of a re-run's query and gives the `aggChange` of the difference from the groups that
/// the client held, or nothing when no group changed; see `Connection::finish_rerun`.
fn apply_rerun(aggregate: &mut LiveAggregate, id: String, snapshot: AggregateSnapshot, last_commit: u64) -> Vec<ServerMessage> {
    let AggregateSnapshot { groups, seq } = snapshot;
    Span::current().record("seq", seq);
    let fresh: BTreeMap<GroupKey, BTreeMap<String, Scalar>> =
        groups.iter().map(|group| (GroupKey(group.key.clone()), group.values.clone())).collect();
    let deletes: Vec<Vec<Scalar>> = aggregate.groups.keys().filter(|key| !fresh.contains_key(*key)).map(|key| key.0.clone()).collect();
    let upserts: Vec<Group> =
        groups.into_iter().filter(|group| aggregate.groups.get(&GroupKey(group.key.clone())) != Some(&group.values)).collect();
    // Sizes and numbers only: the keys and the values are the rows' data.
    tracing::debug!(groups = fresh.len(), upserts = upserts.len(), deletes = deletes.len(), seq, "an aggregate ran");
    aggregate.groups = fresh;
    aggregate.synced_seq = aggregate.synced_seq.max(seq);
    aggregate.last_run = tokio::time::Instant::now();
    if seq >= last_commit {
        aggregate.clear_dirty();
    }
    if upserts.is_empty() && deletes.is_empty() {
        return Vec::new();
    }
    vec![ServerMessage::AggChange { agg: id, seq, upserts, deletes }]
}
