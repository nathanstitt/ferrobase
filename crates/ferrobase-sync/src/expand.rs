//! The live expansion of a subscription with `expand` (spec sections 6.4 and 6.5): what the server keeps for
//! it, the `expanded` list of its snapshot, and the step after each commit that keeps every node equal to a
//! fresh evaluation.
//!
//! The server keeps, for the root and for each node, a map from row id to a [`Member`]: the fingerprint of the
//! row as sent, the values of the forward link fields that the child nodes read, and in a back node the parent
//! that the member belongs to. From the members it keeps the keys of each forward node (with a count of the
//! parent members that name each key) and the children and the capped parents of each back node. It keeps no
//! row value. Each level holds at most `MAX_SNAPSHOT_ROWS` members: a level that passes it ends the
//! subscription with `too_many_rows`.
//!
//! After a commit, [`Expansion::follow`] updates the root from the subscription's own frames, then each node in
//! breadth-first order from the member changes of its parent level:
//! - a forward node counts the keys of its parent's members; a key that goes to 0 deletes its member, a key
//!   that comes from 0 is read with an id query (`Database::query_ids`), and a changed row of a held key is
//!   decided in memory with the read rule of its collection (a dependent collection: an id query);
//! - a back node deletes the members of a parent that leaves, reads the children of a parent that comes, and
//!   decides a changed child in memory (a dependent collection: an id query), except where the cap needs the
//!   order of the children: a parent that is capped, or that would pass the cap, is read again with the
//!   children query (`Database::query_children`), so that a parent that is not capped always holds every child
//!   that the user may read. A change after a capped parent's last member that cannot change its first children
//!   by id reads nothing (an insert; an update that keeps the parent and the readability; a delete of a child
//!   that the user could not read), and a delete of a readable child there runs one count query (`Database::has_child_after`) that decides the mark;
//! - a dependent node collection whose dependency changed, and every node when the root was read in full,
//!   is read again in full.
//!
//! Every row that enters a node passes its collection's read rule for the session's user and is projected
//! by its field read rules at the time of the read. The queries take a permit of `FEED_QUERY_PERMITS` each.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
};

use ferrobase_data::{
    Change, Collection, CollectionName, Commit, Database, ExpandPlan, Link, MAX_SNAPSHOT_ROWS, NodeRows, OldRow, QueryError, Row, RowId,
    RowRule, Schema, User, Value,
};
use tokio::sync::Semaphore;

use crate::{
    matching::{fingerprint, id_of, row_as_sent},
    protocol::{Event, ExpandedNode, ServerMessage},
    server::{Counters, Ended, blocking, end_with},
};

/// The values of the forward link fields of a row that the child nodes of its level read, in the order of
/// `ExpandPlan::link_fields`; `None` for a null.
type Links = Vec<Option<RowId>>;

/// One row that a level of the expansion holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Member {
    /// The `fingerprint` of the row as it was sent. The root's members keep 0: the subscription's own tracking
    /// decides the root's frames.
    pub(crate) fingerprint: u64,
    /// The values of the link fields that the child nodes read, in the order of `ExpandPlan::link_fields`.
    pub(crate) links: Links,
    /// In a back node: the parent that the member belongs to (the value of the node's relation field).
    pub(crate) parent: Option<RowId>,
}

/// The state of one node of an expansion.
#[derive(Debug, Default)]
pub(crate) struct NodeState {
    /// The rows of the node that the client holds.
    pub(crate) members: BTreeMap<RowId, Member>,
    /// A forward node: each link value of the parent's members, with the count of parent members that name it.
    pub(crate) keys: BTreeMap<RowId, usize>,
    /// A back node: the member ids of each parent that has members.
    pub(crate) children: BTreeMap<RowId, BTreeSet<RowId>>,
    /// A back node: the parents that have more readable children than the cap.
    pub(crate) capped: BTreeSet<RowId>,
    /// The snapshot left the node out (spec section 10.4; a dependent collection, or a node above a limit):
    /// the client holds no entry of it, so the node and every node under it are never followed.
    pub(crate) left_out: bool,
}

/// The expansion of one subscription: its plan, and the members of the root and of each node.
pub(crate) struct Expansion {
    /// The nodes, in breadth-first order.
    pub(crate) plan: ExpandPlan,
    /// The root rows that the client holds for the subscription.
    pub(crate) root: BTreeMap<RowId, Member>,
    /// One state for each node of the plan, in its order.
    pub(crate) nodes: Vec<NodeState>,
}

/// What the queries of a live expansion read with, and their bounds.
pub(crate) struct ExpandQuery<'a> {
    /// The database.
    pub(crate) database: &'a Arc<Database>,
    /// The session's user: every node row passes its rules for this user.
    pub(crate) user: &'a User,
    /// The hub's counters (`FeedCounts::expand_queries`).
    pub(crate) counters: &'a Counters,
    /// The permits of the change-feed queries (`FEED_QUERY_PERMITS`).
    pub(crate) permits: &'a Arc<Semaphore>,
    /// The most children of one parent in a back node (`Limits::back_relation_rows`).
    pub(crate) cap: usize,
}

impl ExpandQuery<'_> {
    /// Runs `work` on a blocking thread with a permit of the change-feed queries, as the feed of a dependent
    /// subscription does. A failure is `Ended` with the query's code (`storage` closes the connection).
    async fn run<T: Send + 'static>(
        &self,
        collection: &CollectionName,
        kind: &'static str,
        work: impl FnOnce(&Database, &User) -> Result<T, QueryError> + Send + 'static,
    ) -> Result<T, Ended> {
        let (database, user) = (self.database.clone(), self.user.clone());
        // The permit moves into the blocking task, so it is held exactly while the query runs.
        let Ok(permit) = self.permits.clone().acquire_owned().await else {
            return Err(end_with(collection, kind, "storage", "the change feed's permits are closed".to_string()));
        };
        self.counters.expand_queries.fetch_add(1, Ordering::Relaxed);
        if kind == "count" {
            self.counters.expand_count_queries.fetch_add(1, Ordering::Relaxed);
        }
        let result = blocking(move || {
            let _permit = permit;
            work(&database, &user)
        })
        .await;
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(failure)) => Err(end_with(collection, kind, failure.code(), failure.to_string())),
            Err(failure) => Err(end_with(collection, kind, "storage", failure.to_string())),
        }
    }
}

/// How the members of one level changed in one commit: for each id whose membership or links changed, its
/// links before (`None`: it was no member) and after (`None`: it is no member now).
type Changes = BTreeMap<RowId, (Option<Links>, Option<Links>)>;

/// Records that `id` went from `old` to `new`; a second record of the same id keeps the first `old`.
fn record(changes: &mut Changes, id: RowId, old: Option<Links>, new: Option<Links>) {
    changes.entry(id).or_insert((old, None)).1 = new;
}

/// The value of the relation field `field` of `row` as an id; `None` for a null.
fn link_id(row: &Row, field: &str) -> Option<RowId> {
    match row.get(field) {
        Some(Value::Text(id)) => Some(RowId::from(id.as_str())),
        _ => None,
    }
}

fn links_of(row: &Row, fields: &[String]) -> Links {
    fields.iter().map(|field| link_id(row, field)).collect()
}

/// The id of the row of a change: of the new row, else of the old one.
fn change_id(change: &Change) -> RowId {
    match (&change.new, &change.old) {
        (Some(row), _) | (None, OldRow::Row(row)) => id_of(row),
        (None, OldRow::Unreadable { id }) => id.clone(),
        (None, OldRow::Absent) => RowId::default(),
    }
}

/// The row as `user` gets it when the read rule of `collection` (a pure one) lets `user` read it; `None` when
/// it does not, or when the collection has no read rule. The same rule code as the in-memory feed of part 1b.
fn readable(collection: &Collection, user: &User, row: &Row) -> Option<Row> {
    let rule = collection.rules.read.as_ref().and_then(RowRule::pure)?;
    rule.eval(row, user).then(|| row_as_sent(collection, user, row))
}

/// The end of a subscription whose root or node would hold more than `MAX_SNAPSHOT_ROWS` members.
fn too_many_rows() -> Ended {
    let failure = QueryError::TooManyRows { limit: MAX_SNAPSHOT_ROWS };
    tracing::debug!(code = failure.code(), "an expanded subscription ends");
    Ended { code: failure.code(), message: failure.to_string() }
}

/// What one node's step reads: the node, its commit and the frame labels.
struct Step<'a> {
    sub: &'a str,
    seq: u64,
    path: &'a str,
    collection: &'a CollectionName,
    definition: &'a Collection,
    /// The link fields of this node's rows that its child nodes read.
    fields: Vec<String>,
    commit: &'a Commit,
    dependent: bool,
    /// Read the node in full: the root was read in full, or a dependency of the node's collection changed.
    refresh: bool,
}

impl Step<'_> {
    /// The changes of this commit to the node's collection.
    fn changes(&self) -> impl Iterator<Item = &Change> {
        self.commit.changes.iter().filter(|change| &change.collection == self.collection)
    }

    fn frame(&self, event: Event, row: Option<Row>, id: Option<RowId>) -> ServerMessage {
        ServerMessage::Change { sub: self.sub.to_string(), seq: self.seq, path: Some(self.path.to_string()), event, row, id }
    }
}

/// What the members of some ids must be after the commit: `None` for no member; else the row as sent, with its
/// parent in a back node.
type Target = BTreeMap<RowId, Option<(Row, Option<RowId>)>>;

/// Makes the members of each id of `target` what it says, pushes the frame of each difference to `out` in id
/// order (`insert`, `update` when the fingerprint changed, `delete`), and returns the member changes.
fn apply(state: &mut NodeState, step: &Step<'_>, target: Target, out: &mut Vec<ServerMessage>) -> Changes {
    let mut changes = Changes::new();
    for (id, next) in target {
        let left = match next {
            Some((row, parent)) => {
                let print = fingerprint(step.definition, &row);
                let event = match state.members.get(&id) {
                    None => Event::Insert,
                    Some(member) if member.fingerprint != print || member.parent != parent => Event::Update,
                    Some(_) => continue,
                };
                let links = links_of(&row, &step.fields);
                if let Some(parent) = &parent {
                    state.children.entry(parent.clone()).or_default().insert(id.clone());
                }
                let member = Member { fingerprint: print, links: links.clone(), parent: parent.clone() };
                let old = state.members.insert(id.clone(), member);
                out.push(step.frame(event, Some(row), None));
                record(&mut changes, id.clone(), old.as_ref().map(|old| old.links.clone()), Some(links));
                old.and_then(|old| old.parent).filter(|old| Some(old) != parent.as_ref())
            }
            None => {
                let Some(old) = state.members.remove(&id) else { continue };
                out.push(step.frame(Event::Delete, None, Some(id.clone())));
                record(&mut changes, id.clone(), Some(old.links), None);
                old.parent
            }
        };
        // The parent that the member left.
        if let Some(parent) = left
            && let Some(children) = state.children.get_mut(&parent)
        {
            children.remove(&id);
            if children.is_empty() {
                state.children.remove(&parent);
            }
        }
    }
    changes.retain(|_, (old, new)| old != new);
    changes
}

/// The position of the forward field `field` among `fields`, the link fields of its parent level.
///
/// # Errors
///
/// `QueryError::Internal` (code `storage`) when `fields` does not hold it: the plan names every forward field
/// of a node among its parent's link fields, so this is a fault of the server.
fn link_position(fields: &[&str], field: &str) -> Result<usize, QueryError> {
    fields
        .iter()
        .position(|name| *name == field)
        .ok_or_else(|| QueryError::Internal(format!("the forward field \"{field}\" is not a link field of its parent level")))
}

/// The key changes of a forward node from its parent's member changes: updates the counts and returns the
/// keys that came from 0 and the keys that went to 0. `index` is the node's field in the parent's links.
///
/// # Errors
///
/// `QueryError::Internal` (code `storage`) when a parent member named a key before the commit that the node
/// does not count: the counts and the members differ, a fault of the server's state.
fn count_keys(
    keys: &mut BTreeMap<RowId, usize>,
    parent_changes: &Changes,
    index: usize,
) -> Result<(BTreeSet<RowId>, BTreeSet<RowId>), QueryError> {
    let (mut added, mut removed) = (BTreeSet::new(), BTreeSet::new());
    let key = |links: &Option<Links>| links.as_ref().and_then(|links| links.get(index).cloned().flatten());
    for (old, new) in parent_changes.values() {
        let (before, after) = (key(old), key(new));
        if before == after {
            continue;
        }
        if let Some(before) = before {
            let Some(count) = keys.get_mut(&before) else {
                return Err(QueryError::Internal("a parent member named a key that its forward node does not count".to_string()));
            };
            *count -= 1;
            if *count == 0 {
                keys.remove(&before);
                if !added.remove(&before) {
                    removed.insert(before);
                }
            }
        }
        if let Some(after) = after {
            let count = keys.entry(after.clone()).or_insert(0);
            *count += 1;
            if *count == 1 && !removed.remove(&after) {
                added.insert(after);
            }
        }
    }
    Ok((added, removed))
}

/// The step of a forward node (spec section 6.5, step 2, forward). `index` is the node's field in the
/// parent's links.
async fn follow_forward(
    state: &mut NodeState,
    query: &ExpandQuery<'_>,
    step: &Step<'_>,
    parent_changes: &Changes,
    index: usize,
    out: &mut Vec<ServerMessage>,
) -> Result<Changes, Ended> {
    let (added, removed) = count_keys(&mut state.keys, parent_changes, index)
        .map_err(|failure| end_with(step.collection, "expand", failure.code(), failure.to_string()))?;
    let mut target: Target = removed.into_iter().map(|key| (key, None)).collect();
    let ask: BTreeSet<RowId> = if step.refresh {
        state.keys.keys().cloned().collect()
    } else {
        let mut ask = added;
        for change in step.changes() {
            let id = change_id(change);
            if !state.keys.contains_key(&id) || ask.contains(&id) {
                continue;
            }
            if step.dependent {
                ask.insert(id);
            } else {
                let row = change.new.as_ref().and_then(|row| readable(step.definition, query.user, row));
                target.insert(id, row.map(|row| (row, None)));
            }
        }
        ask
    };
    if !ask.is_empty() {
        let (collection, ids): (CollectionName, Vec<RowId>) = (step.collection.clone(), ask.iter().cloned().collect());
        let snapshot = query.run(step.collection, "ids", move |database, user| database.query_ids(user, &collection, None, &ids)).await?;
        target.extend(ask.into_iter().map(|id| (id, None)));
        target.extend(snapshot.rows.into_iter().map(|row| (id_of(&row), Some((row, None)))));
    }
    Ok(apply(state, step, target, out))
}

/// A changed child of a back node that can touch one of its parents.
struct Moved {
    /// The parent that the child is a member of.
    member_parent: Option<RowId>,
    /// The parents that the commit's old and new row name (the old one when it is known).
    named: Vec<RowId>,
    /// The row as sent when the user may read it now.
    row: Option<Row>,
    /// The new place of the child: its row and its parent, when the row is readable and names a parent.
    place: Option<(Row, RowId)>,
    /// The commit inserted the child: its first change of the commit had no old row.
    inserted: bool,
    /// The row before the commit, when it is known (`OldRow::Row`): its parent, and whether the user could read
    /// it (`None` for a dependent collection, whose readability the in-memory check cannot decide).
    old: Option<(Option<RowId>, Option<bool>)>,
    /// The commit's last change of the child: its new parent (`None` when the commit deleted the child).
    new: Option<Option<RowId>>,
}

/// Where a changed child that is no member stands against a capped parent, when its change cannot change the
/// parent's first children by id (so it needs no children query).
enum Beyond {
    /// An update after the parent's last member that keeps the parent and the readability, or a delete of a child
    /// there that the user could not read (it never counted): nothing changes.
    Unchanged,
    /// A delete of a readable child after the parent's last member: the members stay; the parent stays capped
    /// exactly when a readable child after the last member is left (one count query).
    Delete(RowId),
}

/// Whether the change of `entry` (child `id`, no member) lies beyond the window of a capped parent, in a
/// collection that is not dependent: after the parent's last member, with the same parent before and after (an
/// update) or a known old row (a delete), and the same readability (an update).
fn beyond_window(state: &NodeState, id: &RowId, entry: &Moved, new_readable: bool) -> Option<Beyond> {
    if entry.inserted || entry.member_parent.is_some() {
        return None;
    }
    let (Some(parent), Some(old_readable)) = entry.old.clone()? else { return None };
    if !entry.named.iter().all(|named| *named == parent) || !state.capped.contains(&parent) {
        return None;
    }
    if !state.children.get(&parent).and_then(BTreeSet::last).is_some_and(|last| id > last) {
        return None;
    }
    match &entry.new {
        Some(Some(new_parent)) if *new_parent == parent && old_readable == new_readable => Some(Beyond::Unchanged),
        None if old_readable => Some(Beyond::Delete(parent)),
        None => Some(Beyond::Unchanged),
        _ => None,
    }
}

/// The step of a back node (spec section 6.5, step 2, back). `parents` are the parent level's members after
/// this commit.
async fn follow_back(
    state: &mut NodeState,
    query: &ExpandQuery<'_>,
    step: &Step<'_>,
    parents: &BTreeMap<RowId, Member>,
    parent_changes: &Changes,
    field: &str,
    out: &mut Vec<ServerMessage>,
) -> Result<Changes, Ended> {
    let mut target = Target::new();
    let mut requery = BTreeSet::new();
    // The capped parents that lost a readable child after their last member: each needs a count query.
    let mut counted: BTreeSet<RowId> = BTreeSet::new();
    for (parent, (old, new)) in parent_changes {
        match (old, new) {
            (Some(_), None) => {
                // The parent left: its members leave, and its capped mark with it (no `cap` frame).
                target.extend(state.children.get(parent).into_iter().flatten().map(|child| (child.clone(), None)));
                state.capped.remove(parent);
            }
            (None, Some(_)) => {
                requery.insert(parent.clone());
            }
            _ => {}
        }
    }
    if step.refresh {
        requery = parents.keys().cloned().collect();
        for children in state.children.values() {
            target.extend(children.iter().map(|child| (child.clone(), None)));
        }
    } else {
        let mut moved: BTreeMap<RowId, Moved> = BTreeMap::new();
        for change in step.changes() {
            let id = change_id(change);
            let member_parent = state.members.get(&id).and_then(|member| member.parent.clone());
            let mut named: Vec<RowId> = change.new.as_ref().and_then(|row| link_id(row, field)).into_iter().collect();
            match &change.old {
                OldRow::Row(row) => named.extend(link_id(row, field)),
                OldRow::Absent => {}
                // The old parent is unknown: a capped parent may have lost a readable child after its cap.
                OldRow::Unreadable { .. } if member_parent.is_none() => requery.extend(state.capped.iter().cloned()),
                OldRow::Unreadable { .. } => {}
            }
            if !member_parent.iter().chain(&named).any(|parent| parents.contains_key(parent)) {
                continue;
            }
            let row = if step.dependent { None } else { change.new.as_ref().and_then(|row| readable(step.definition, query.user, row)) };
            let new = change.new.as_ref().map(|row| link_id(row, field));
            // A row that the commit changed twice: the parents of both changes count, and the last row.
            match moved.get_mut(&id) {
                Some(entry) => {
                    entry.named.extend(named);
                    entry.row = row;
                    entry.new = new;
                }
                None => {
                    let inserted = matches!(change.old, OldRow::Absent);
                    let old = match &change.old {
                        OldRow::Row(old) => {
                            let old_readable = (!step.dependent).then(|| readable(step.definition, query.user, old).is_some());
                            Some((link_id(old, field), old_readable))
                        }
                        OldRow::Absent | OldRow::Unreadable { .. } => None,
                    };
                    moved.insert(id, Moved { member_parent, named, row, place: None, inserted, old, new });
                }
            }
        }
        if step.dependent && !moved.is_empty() {
            let (collection, ids): (CollectionName, Vec<RowId>) = (step.collection.clone(), moved.keys().cloned().collect());
            let snapshot =
                query.run(step.collection, "ids", move |database, user| database.query_ids(user, &collection, None, &ids)).await?;
            for row in snapshot.rows {
                if let Some(entry) = moved.get_mut(&id_of(&row)) {
                    entry.row = Some(row);
                }
            }
        }
        for (id, entry) in &mut moved {
            let beyond = if step.dependent { None } else { beyond_window(state, id, entry, entry.row.is_some()) };
            entry.place = entry
                .row
                .take()
                .and_then(|row| link_id(&row, field).filter(|parent| parents.contains_key(parent)).map(|parent| (row, parent)));
            // A new child of a capped parent whose id sorts after the parent's last member is not among the first
            // children by id, and the parent stays capped: it changes nothing, so it needs no children query.
            if let Some((_, parent)) = &entry.place
                && entry.inserted
                && entry.member_parent.is_none()
                && entry.named.iter().all(|named| named == parent)
                && state.capped.contains(parent)
                && state.children.get(parent).and_then(BTreeSet::last).is_some_and(|last| id > last)
            {
                entry.named.clear();
                entry.place = None;
            }
            // A change after the last member of a capped parent that keeps the parent and the readability, or a
            // delete of a child there, leaves the first children by id as they are.
            if let Some(beyond) = beyond {
                entry.named.clear();
                entry.place = None;
                if let Beyond::Delete(parent) = beyond {
                    counted.insert(parent);
                }
            }
        }
        let mut counts: BTreeMap<&RowId, isize> = BTreeMap::new();
        for Moved { member_parent, named, place, .. } in moved.values() {
            let new_parent = place.as_ref().map(|(_, parent)| parent);
            // A capped parent that a child touched is read again, except when the child stays a readable
            // member of it: the first children by id are then the same.
            for parent in member_parent.iter().chain(named) {
                if state.capped.contains(parent) && !(member_parent.as_ref() == Some(parent) && new_parent == Some(parent)) {
                    requery.insert(parent.clone());
                }
            }
            if member_parent.as_ref() != new_parent {
                if let Some(parent) = member_parent {
                    *counts.entry(parent).or_default() -= 1;
                }
                if let Some(parent) = new_parent {
                    *counts.entry(parent).or_default() += 1;
                }
            }
        }
        // A parent that is not capped holds every readable child: one that would pass the cap is read again.
        for (parent, delta) in counts {
            let held = state.children.get(parent).map_or(0, BTreeSet::len);
            if delta > 0 && held.saturating_add(delta.unsigned_abs()) > query.cap {
                requery.insert(parent.clone());
            }
        }
        for parent in &requery {
            target.extend(state.children.get(parent).into_iter().flatten().map(|child| (child.clone(), None)));
        }
        for (id, Moved { place, .. }) in moved {
            match place {
                Some((row, parent)) if !requery.contains(&parent) => {
                    target.insert(id, Some((row, Some(parent))));
                }
                _ => {
                    target.entry(id).or_insert(None);
                }
            }
        }
    }
    let mut caps = Vec::new();
    // A parent that the children query reads again needs no count query.
    counted.retain(|parent| !requery.contains(parent));
    for parent in counted {
        let Some(last) = state.children.get(&parent).and_then(BTreeSet::last).cloned() else { continue };
        let (collection, field_name, id) = (step.collection.clone(), field.to_string(), parent.clone());
        let left = query
            .run(step.collection, "count", move |database, user| database.has_child_after(user, &collection, &field_name, &id, &last))
            .await?;
        if !left {
            state.capped.remove(&parent);
            caps.push(ServerMessage::Cap { sub: step.sub.to_string(), seq: step.seq, path: step.path.to_string(), parent, capped: false });
        }
    }
    if !requery.is_empty() {
        let (collection, field_name, ids, cap) =
            (step.collection.clone(), field.to_string(), requery.iter().cloned().collect::<Vec<_>>(), query.cap);
        let children = query
            .run(step.collection, "children", move |database, user| database.query_children(user, &collection, &field_name, &ids, cap))
            .await?;
        for row in children.rows {
            let parent = link_id(&row, field);
            target.insert(id_of(&row), Some((row, parent)));
        }
        let capped: BTreeSet<RowId> = children.capped.into_iter().collect();
        for parent in requery {
            let now = capped.contains(&parent);
            if now != state.capped.contains(&parent) {
                if now {
                    state.capped.insert(parent.clone());
                } else {
                    state.capped.remove(&parent);
                }
                caps.push(ServerMessage::Cap {
                    sub: step.sub.to_string(),
                    seq: step.seq,
                    path: step.path.to_string(),
                    parent,
                    capped: now,
                });
            }
        }
    }
    let changes = apply(state, step, target, out);
    out.extend(caps);
    Ok(changes)
}

impl Expansion {
    /// The expansion of a subscription whose snapshot gave `root_rows` and `nodes` (one entry for each node
    /// of `plan` that is not left out, in its order): the members, keys, children and capped parents of spec
    /// section 6.5. A node with no entry is marked `left_out`.
    pub(crate) fn from_snapshot(schema: &Schema, plan: ExpandPlan, root_rows: &[Row], nodes: &[NodeRows]) -> Expansion {
        let fields = |parent: Option<usize>| -> Vec<String> { plan.link_fields(parent).into_iter().map(str::to_string).collect() };
        let root_fields = fields(None);
        let root: BTreeMap<RowId, Member> =
            root_rows.iter().map(|row| (id_of(row), Member { fingerprint: 0, links: links_of(row, &root_fields), parent: None })).collect();
        let mut states: Vec<NodeState> = Vec::with_capacity(plan.nodes().len());
        for (index, node) in plan.nodes().iter().enumerate() {
            let mut state = NodeState::default();
            let Some(rows) = nodes.iter().find(|rows| rows.node == index) else {
                state.left_out = true;
                states.push(state);
                continue;
            };
            let parent_members = match node.parent {
                None => &root,
                Some(parent) => states.get(parent).map_or(&root, |state| &state.members),
            };
            let back_field = match &node.link {
                Link::Forward { field } => {
                    let position = plan.link_fields(node.parent).iter().position(|name| name == field);
                    for member in parent_members.values() {
                        if let Some(key) = position.and_then(|position| member.links.get(position).cloned().flatten()) {
                            *state.keys.entry(key).or_default() += 1;
                        }
                    }
                    None
                }
                Link::Back { field } => Some(field.as_str()),
            };
            let node_fields = fields(Some(index));
            let definition = schema.collections.get(&node.collection);
            for row in &rows.rows {
                let id = id_of(row);
                let parent = back_field.and_then(|field| link_id(row, field));
                if let Some(parent) = &parent {
                    state.children.entry(parent.clone()).or_default().insert(id.clone());
                }
                // The snapshot read the collection, so the schema has it; without it, the fingerprint 0 makes the
                // next read of the row an update.
                let print = definition.map_or(0, |definition| fingerprint(definition, row));
                state.members.insert(id, Member { fingerprint: print, links: links_of(row, &node_fields), parent });
            }
            state.capped = rows.capped.iter().cloned().collect();
            states.push(state);
        }
        Expansion { plan, root, nodes: states }
    }

    /// The `expanded` list of the snapshot: one entry for each node that is not left out, in the plan's
    /// (breadth-first) order, with the node's rows from `nodes`. A back node has its capped parents (an empty
    /// list when none); a forward node has no `capped`.
    pub(crate) fn snapshot_nodes(&self, nodes: Vec<NodeRows>) -> Vec<ExpandedNode> {
        nodes
            .into_iter()
            .filter_map(|NodeRows { node, rows, capped }| {
                let node = self.plan.nodes().get(node)?;
                Some(ExpandedNode {
                    path: node.path.clone(),
                    collection: node.collection.to_string(),
                    rows,
                    capped: match node.link {
                        Link::Forward { .. } => None,
                        Link::Back { .. } => Some(capped),
                    },
                })
            })
            .collect()
    }

    /// The rows that the expansion holds: the root's and every node's members. They count against
    /// `MAX_CONNECTION_ROWS`.
    pub(crate) fn rows(&self) -> usize {
        self.nodes.iter().map(|node| node.members.len()).fold(self.root.len(), usize::saturating_add)
    }

    /// Step 1 of spec section 6.5: the subscription's own frames of this commit change the root's members.
    fn follow_root(&mut self, own: &[ServerMessage]) -> Changes {
        let fields: Vec<String> = self.plan.link_fields(None).into_iter().map(str::to_string).collect();
        let mut changes = Changes::new();
        for frame in own {
            let ServerMessage::Change { event, row, id, .. } = frame else { continue };
            match (event, row, id) {
                (Event::Insert | Event::Update, Some(row), _) => {
                    let (id, links) = (id_of(row), links_of(row, &fields));
                    let old = self.root.insert(id.clone(), Member { fingerprint: 0, links: links.clone(), parent: None });
                    record(&mut changes, id, old.map(|old| old.links), Some(links));
                }
                (Event::Delete, _, Some(id)) => {
                    if let Some(old) = self.root.remove(id) {
                        record(&mut changes, id.clone(), Some(old.links), None);
                    }
                }
                _ => {}
            }
        }
        changes.retain(|_, (old, new)| old != new);
        changes
    }

    /// Spec section 6.5, steps 1 to 3, for commit `commit`: `own` holds the subscription's own frames of this
    /// commit; `full` is true when the root's `synced_seq` moved past the commit (the root was read in full),
    /// and every node is then read in full. Pushes the node frames to `out` deepest node first (with `path`,
    /// and in each node its `cap` frames after its `change` frames); the caller pushes `own` after them.
    ///
    /// # Errors
    ///
    /// `Ended` when a query fails (`storage` closes the connection), or when the root or a node would hold more
    /// than `MAX_SNAPSHOT_ROWS` members (`too_many_rows`). The state is then not consistent: the caller ends
    /// the subscription and drops it.
    pub(crate) async fn follow(
        &mut self,
        query: ExpandQuery<'_>,
        sub: &str,
        commit: &Commit,
        own: &[ServerMessage],
        full: bool,
        out: &mut Vec<ServerMessage>,
    ) -> Result<(), Ended> {
        let schema = query.database.schema();
        let root_changes = self.follow_root(own);
        let Expansion { plan, root, nodes } = self;
        if root.len() > MAX_SNAPSHOT_ROWS {
            return Err(too_many_rows());
        }
        let touched: BTreeSet<&CollectionName> = commit.changes.iter().map(|change| &change.collection).collect();
        // The collections whose read rule reads a collection that the commit changed.
        let affected: BTreeSet<CollectionName> = if plan.nodes().iter().any(|node| schema.is_dependent(&node.collection)) {
            touched.iter().flat_map(|collection| schema.dependents_of(collection)).collect()
        } else {
            BTreeSet::new()
        };
        let mut level_changes: Vec<Changes> = Vec::with_capacity(nodes.len());
        let mut frames: Vec<Vec<ServerMessage>> = Vec::with_capacity(nodes.len());
        for (index, node) in plan.nodes().iter().enumerate() {
            let Some(definition) = schema.collections.get(&node.collection) else {
                let message = format!("unknown collection \"{}\"", node.collection);
                return Err(end_with(&node.collection, "expand", "unknown_collection", message));
            };
            let dependent = schema.is_dependent(&node.collection);
            let step = Step {
                sub,
                seq: commit.seq,
                path: &node.path,
                collection: &node.collection,
                definition,
                fields: plan.link_fields(Some(index)).into_iter().map(str::to_string).collect(),
                commit,
                dependent,
                refresh: full || (dependent && affected.contains(&node.collection)),
            };
            let (before, rest) = nodes.split_at_mut(index);
            let (parents, parent_changes) = match node.parent {
                None => (&*root, &root_changes),
                Some(parent) => match (before.get(parent), level_changes.get(parent)) {
                    (Some(state), Some(changes)) => (&state.members, changes),
                    // `ExpandPlan` puts every parent before its children.
                    _ => {
                        return Err(end_with(
                            &node.collection,
                            "expand",
                            "storage",
                            "a node of the plan comes before its parent".to_string(),
                        ));
                    }
                },
            };
            let Some(state) = rest.first_mut() else { break };
            if state.left_out {
                // The client holds no entry of the node: nothing to follow, and no change reaches the nodes under it.
                level_changes.push(Changes::new());
                frames.push(Vec::new());
                continue;
            }
            let mut node_frames = Vec::new();
            let changes = match &node.link {
                Link::Forward { field } => {
                    let position = link_position(&plan.link_fields(node.parent), field)
                        .map_err(|failure| end_with(&node.collection, "expand", failure.code(), failure.to_string()))?;
                    follow_forward(state, &query, &step, parent_changes, position, &mut node_frames).await?
                }
                Link::Back { field } => follow_back(state, &query, &step, parents, parent_changes, field, &mut node_frames).await?,
            };
            if state.members.len() > MAX_SNAPSHOT_ROWS {
                return Err(too_many_rows());
            }
            level_changes.push(changes);
            frames.push(node_frames);
        }
        let sent: usize = frames.iter().map(Vec::len).sum();
        tracing::debug!(nodes = frames.len(), frames = sent, seq = commit.seq, full, "an expansion followed a commit");
        out.extend(frames.into_iter().rev().flatten());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ferrobase_data::test_id;

    use super::*;

    /// The id of a short name: `test_id` of it.
    fn id(name: &str) -> RowId {
        RowId::from(test_id(name).as_str())
    }

    /// The name that `test_id` made `id` of.
    fn name_of(id: &str) -> String {
        let bytes: Vec<u8> =
            (1..id.len() - 1).step_by(2).map(|at| u8::from_str_radix(&id[at..at + 2], 16).unwrap()).take_while(|byte| *byte != 0).collect();
        String::from_utf8(bytes).unwrap()
    }

    /// `notes/notes` (`author` to `notes/authors`) and `notes/comments` (`note` to `notes/notes`, indexed).
    fn schema() -> Schema {
        let json = r#"{"formatVersion":3,"collections":{
            "authors":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
            "notes":{"fields":{"author":{"type":"relation","target":"authors","onDelete":"setNull","required":false}},"indexes":[],
                     "rules":{"read":{},"create":null,"update":null,"delete":null}},
            "comments":{"fields":{"note":{"type":"relation","target":"notes","onDelete":"cascade","required":false},
                                  "author":{"type":"relation","target":"authors","onDelete":"setNull","required":false}},
                        "indexes":[{"fields":["note"],"unique":false}],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;
        Schema::from_compiled(&ferrobase_data::PackageName::parse("notes").unwrap(), json).unwrap()
    }

    fn name(short: &str) -> CollectionName {
        CollectionName::parse(&format!("notes/{short}")).unwrap()
    }

    /// A row of the cells; the value of `id` and of each link field (`author`, `note`) is the `test_id` of its name.
    fn row(cells: &[(&str, Option<&str>)]) -> Row {
        let cell = |key: &str, value: &str| if matches!(key, "id" | "author" | "note") { test_id(value) } else { value.to_string() };
        let mut row: Row =
            cells.iter().map(|(key, value)| (key.to_string(), value.map_or(Value::Null, |value| Value::Text(cell(key, value))))).collect();
        row.insert("_version".into(), Value::Int(1));
        row
    }

    fn plan(paths: &[&str]) -> ExpandPlan {
        let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
        schema().expand_plan(&name("notes"), &paths).unwrap()
    }

    fn ids(set: impl IntoIterator<Item = RowId>) -> Vec<String> {
        set.into_iter().map(|id| name_of(id.as_str())).collect()
    }

    fn links(values: &[Option<&str>]) -> Option<Links> {
        Some(values.iter().map(|value| value.map(id)).collect())
    }

    #[test]
    fn a_key_leaves_with_its_last_parent_and_a_key_that_leaves_and_comes_back_in_one_commit_is_neither() {
        let mut keys: BTreeMap<RowId, usize> = [(id("a"), 2), (id("b"), 1)].into();
        // One of the two parents of `a` leaves; `b`'s only parent moves to `c`.
        let changes: Changes = [(id("n1"), (links(&[Some("a")]), None)), (id("n2"), (links(&[Some("b")]), links(&[Some("c")])))].into();
        let (added, removed) = count_keys(&mut keys, &changes, 0).unwrap();
        assert_eq!((ids(added), ids(removed)), (vec!["c".to_string()], vec!["b".to_string()]));
        assert_eq!(keys, [(id("a"), 1), (id("c"), 1)].into());
        // `a` goes to 0 by one parent and back to 1 by another: it stays held, so it is neither.
        let changes: Changes = [(id("n1"), (links(&[Some("a")]), links(&[None]))), (id("n3"), (None, links(&[Some("a")])))].into();
        let (added, removed) = count_keys(&mut keys, &changes, 0).unwrap();
        assert!(added.is_empty() && removed.is_empty(), "{added:?} {removed:?}");
        // A key that comes and goes in one commit is neither too.
        let changes: Changes = [(id("n4"), (None, links(&[Some("d")]))), (id("n5"), (links(&[Some("c")]), links(&[Some("c")])))].into();
        let (added, _) = count_keys(&mut keys, &changes, 0).unwrap();
        assert_eq!(ids(added), ["d"]);
        let changes: Changes = [(id("n4"), (links(&[Some("d")]), None))].into();
        let (added, removed) = count_keys(&mut keys, &changes, 0).unwrap();
        assert_eq!((ids(added), ids(removed)), (vec![], vec!["d".to_string()]));
    }

    /// A key that a parent member names before the commit but that the node does not count is a fault of the
    /// server's state: `storage`, never a silent skip.
    #[test]
    fn a_key_that_the_node_does_not_count_is_an_internal_error() {
        let mut keys: BTreeMap<RowId, usize> = [(id("a"), 1)].into();
        let changes: Changes = [(id("n1"), (links(&[Some("b")]), links(&[Some("a")])))].into();
        let failure = count_keys(&mut keys, &changes, 0).unwrap_err();
        assert!(matches!(failure, QueryError::Internal(_)), "{failure:?}");
        assert_eq!(failure.code(), "storage");
    }

    /// A forward field that is not among the link fields of its parent level is a fault of the plan: `storage`,
    /// never a position that reads no link.
    #[test]
    fn a_forward_field_that_its_parent_does_not_keep_is_an_internal_error() {
        assert_eq!(link_position(&["author", "label"], "label").unwrap(), 1);
        let failure = link_position(&["author"], "label").unwrap_err();
        assert!(matches!(failure, QueryError::Internal(_)), "{failure:?}");
        assert_eq!(failure.code(), "storage");
    }

    #[test]
    fn the_snapshot_gives_the_counted_keys_the_children_and_the_capped_parents() {
        let schema = schema();
        let plan = plan(&["author", "comments_via_note", "comments_via_note.author"]);
        let root = [
            row(&[("id", Some("n1")), ("author", Some("a"))]),
            row(&[("id", Some("n2")), ("author", Some("a"))]),
            row(&[("id", Some("n3")), ("author", None)]),
        ];
        let comment = |id: &str, note: &str, author: Option<&str>| row(&[("id", Some(id)), ("note", Some(note)), ("author", author)]);
        let nodes = [
            NodeRows { node: 0, rows: vec![row(&[("id", Some("a")), ("name", None)])], capped: vec![] },
            NodeRows {
                node: 1,
                rows: vec![comment("c1", "n1", Some("b")), comment("c2", "n1", Some("b")), comment("c3", "n2", None)],
                capped: vec![id("n1")],
            },
            NodeRows { node: 2, rows: vec![row(&[("id", Some("b")), ("name", None)])], capped: vec![] },
        ];
        let expansion = Expansion::from_snapshot(&schema, plan, &root, &nodes);
        assert_eq!(expansion.root[&id("n1")].links, vec![Some(id("a"))]);
        assert_eq!(expansion.nodes[0].keys, [(id("a"), 2)].into(), "two parents name a; the null of n3 is no key");
        assert_eq!(expansion.nodes[1].children[&id("n1")], [id("c1"), id("c2")].into());
        assert_eq!(expansion.nodes[1].members[&id("c3")].parent, Some(id("n2")));
        assert_eq!(expansion.nodes[1].capped, [id("n1")].into());
        assert_eq!(expansion.nodes[2].keys, [(id("b"), 2)].into());
        assert_eq!(expansion.rows(), 3 + 1 + 3 + 1);
        let print = fingerprint(&schema.collections[&name("authors")], &nodes[0].rows[0]);
        assert_eq!(expansion.nodes[0].members[&id("a")].fingerprint, print);
    }

    #[test]
    fn the_root_follows_its_own_frames_and_records_only_changes_of_membership_or_links() {
        let schema = schema();
        let mut expansion = Expansion::from_snapshot(
            &schema,
            plan(&["author"]),
            &[row(&[("id", Some("n1")), ("author", Some("a"))])],
            &[NodeRows { node: 0, rows: vec![], capped: vec![] }],
        );
        let change = |event, row: Option<Row>, key: Option<&str>| ServerMessage::Change {
            sub: "s".into(),
            seq: 2,
            path: None,
            event,
            row,
            id: key.map(id),
        };
        let own = [
            change(Event::Update, Some(row(&[("id", Some("n1")), ("author", Some("a"))])), None),
            change(Event::Insert, Some(row(&[("id", Some("n2")), ("author", Some("b"))])), None),
            change(Event::Delete, None, Some("n1")),
            change(Event::Delete, None, Some("unknown")),
        ];
        let changes = expansion.follow_root(&own);
        assert_eq!(changes, [(id("n1"), (links(&[Some("a")]), None)), (id("n2"), (None, links(&[Some("b")])))].into());
        assert_eq!(ids(expansion.root.keys().cloned()), ["n2"]);
    }

    #[test]
    fn apply_sends_an_insert_an_update_by_fingerprint_a_delete_and_moves_a_child_between_parents() {
        let schema = schema();
        let commit = Commit { seq: 7, changes: vec![] };
        let collection = name("comments");
        let step = Step {
            sub: "s",
            seq: 7,
            path: "comments_via_note",
            collection: &collection,
            definition: &schema.collections[&collection],
            fields: vec!["author".into()],
            commit: &commit,
            dependent: false,
            refresh: false,
        };
        let comment = |id: &str, note: &str, author: &str| row(&[("id", Some(id)), ("note", Some(note)), ("author", Some(author))]);
        let mut state = NodeState::default();
        let mut out = Vec::new();
        let place = |row: Row, parent: &str| Some((row, Some(id(parent))));
        let target: Target = [(id("c1"), place(comment("c1", "n1", "a"), "n1")), (id("c2"), place(comment("c2", "n1", "b"), "n1"))].into();
        let changes = apply(&mut state, &step, target, &mut out);
        assert_eq!(changes.len(), 2);
        assert_eq!(state.children[&id("n1")].len(), 2);
        // The same row: no frame and no change. c1 moves to n2 (an update); c2 is gone (a delete).
        out.clear();
        let target: Target = [(id("c1"), place(comment("c1", "n2", "a"), "n2")), (id("c2"), None), (id("c9"), None)].into();
        let changes = apply(&mut state, &step, target, &mut out);
        let events: Vec<(Event, Option<&RowId>)> = out
            .iter()
            .map(|frame| match frame {
                ServerMessage::Change { event, id, path: Some(path), seq: 7, .. } if path == "comments_via_note" => (*event, id.as_ref()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(events, [(Event::Update, None), (Event::Delete, Some(&id("c2")))]);
        assert_eq!(changes, [(id("c2"), (links(&[Some("b")]), None))].into(), "c1's links did not change");
        assert_eq!(state.children, [(id("n2"), [id("c1")].into())].into(), "n1 has no member left");
        out.clear();
        let unchanged: Target = [(id("c1"), place(comment("c1", "n2", "a"), "n2"))].into();
        assert!(apply(&mut state, &step, unchanged, &mut out).is_empty());
        assert!(out.is_empty());
    }

    /// The memory of one expansion with 3 nodes of `MAX_SNAPSHOT_ROWS` members each (spec section 6.5): it
    /// keeps an id, a fingerprint, the link values and the parent of each member, and no row value. The
    /// estimate counts the map entries and the bytes of their keys and values (the B-tree's own overhead,
    /// about a third more, is not in it).
    #[test]
    fn three_nodes_of_max_snapshot_rows_keep_ids_and_links_only() {
        let schema = schema();
        let plan = plan(&["author", "comments_via_note", "comments_via_note.author"]);
        let count = MAX_SNAPSHOT_ROWS;
        let key = |prefix: &str, index: usize| format!("{prefix}{index:05}");
        let root: Vec<Row> = (0..count).map(|index| row(&[("id", Some(&key("n", index))), ("author", Some(&key("a", index)))])).collect();
        let authors = NodeRows {
            node: 0,
            rows: (0..count).map(|index| row(&[("id", Some(&key("a", index))), ("name", Some("x"))])).collect(),
            capped: vec![],
        };
        let comments = NodeRows {
            node: 1,
            rows: (0..count)
                .map(|index| row(&[("id", Some(&key("c", index))), ("note", Some(&key("n", index))), ("author", Some(&key("a", index)))]))
                .collect(),
            capped: vec![],
        };
        let expansion = Expansion::from_snapshot(&schema, plan, &root, &[authors.clone(), comments, NodeRows { node: 2, ..authors }]);
        let entries: usize = expansion.root.len()
            + expansion
                .nodes
                .iter()
                .map(|node| {
                    node.members.len() + node.keys.len() + node.children.len() + node.children.values().map(BTreeSet::len).sum::<usize>()
                })
                .sum::<usize>();
        assert_eq!(entries, 4 * count + 2 * count + 2 * count, "members of 4 levels, 2 forward key maps, children of one back node");
        let text = |id: &RowId| std::mem::size_of::<RowId>() + id.as_str().len();
        let member = |(id, member): (&RowId, &Member)| {
            text(id)
                + std::mem::size_of::<Member>()
                + member
                    .links
                    .iter()
                    .map(|link| std::mem::size_of::<Option<RowId>>() + link.as_ref().map_or(0, |link| link.as_str().len()))
                    .sum::<usize>()
                + member.parent.as_ref().map_or(0, |parent| parent.as_str().len())
        };
        let bytes: usize = expansion.root.iter().map(member).sum::<usize>()
            + expansion
                .nodes
                .iter()
                .map(|node| {
                    node.members.iter().map(member).sum::<usize>()
                        + node.keys.keys().map(|key| text(key) + std::mem::size_of::<usize>()).sum::<usize>()
                        + node
                            .children
                            .iter()
                            .map(|(parent, children)| text(parent) + children.iter().map(text).sum::<usize>())
                            .sum::<usize>()
                })
                .sum::<usize>();
        println!("expansion of 3 nodes of {count} members: {entries} map entries, about {bytes} bytes of keys and values");
        assert!(bytes < 16 * 1_048_576, "{bytes}");
    }
}
