//! The access recompute of the rooms (spec 2d section 14.1; plan 2d-3 Task 12; ruling 48).
//!
//! - [`Rooms::on_commit`] runs on the writer thread of the database after each commit. It never waits: it queues the
//!   collections of the commit for the recheck task, and counts the commit in the access epoch.
//! - The recheck task takes the queued commits in order, one at a time. A room is checked when its row collection is in
//!   the commit, or is in `Schema::dependents_of` or `Schema::update_dependents_of` of a collection of the commit. Each
//!   check runs on a blocking thread, never on the writer thread and never in the task of a connection.
//! - For each connection of the room: a document whose row is gone closes with `closed` `unknown_document` and the room
//!   parks; a lost read right closes it with `closed` `not_allowed`; a change between read-only and edit sends a new
//!   `state_reply` with the new flag, the committed state vector and an empty diff (ruling 47). A check that fails
//!   closes the document with its code (fail closed). Each close goes through [`Rooms::leave`], so the others get the
//!   synthetic leave of its awareness ids.
//! - An open reads the access epoch before it reads the rules. When a commit came before its join, the join reads the
//!   rules again under the work lock, and queues a recheck of the room when one more came during that read.
//! - Ruling 48: after a lasting `not_allowed` on an update, the connection is read-only for the document until it opens
//!   the document again: it gets the read-only `state_reply`, then a binary `error` `refused_read_only` (seq 0).
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Weak, atomic::Ordering},
};

use bytes::Bytes;
use ferrobase_data::{
    CollectionName, Commit, Database,
    yjs::{DocTarget, DocumentId},
};
use tokio::sync::Notify;

use super::{
    OpenRefusal, RoomConn, RoomState, Rooms,
    batch::{Work, message_of},
    compact::store_refusal,
    locked,
    room::{Inner, Room},
    socket,
};
use crate::{
    server::blocking,
    yjs_wire::{FrameKind, YjsFrame, encode_frame, state_reply_payload, ulid_bytes},
};

/// The code of ruling 48 (spec 24): the store refused an update of the connection with the lasting `not_allowed`, and
/// the connection is read-only for the document until the client opens it again. It comes as a binary `error` with seq
/// 0, after the read-only `state_reply`.
pub(crate) const REFUSED_READ_ONLY: &str = "refused_read_only";

/// The diff of a `state_reply` of a role change: an empty v1 update (no struct, no delete).
const EMPTY_DIFF: [u8; 2] = [0, 0];

/// The `state_reply` of a role change of `document`: the flag, the committed state vector of `work` and an empty diff,
/// with the committed sequence (ruling 47).
fn role_frame(document: [u8; 16], work: &Work, read_only: bool) -> Vec<u8> {
    let payload = state_reply_payload(read_only, &work.committed_vector(), &EMPTY_DIFF);
    encode_frame(&YjsFrame { kind: FrameKind::StateReply, document, seq: work.seq, payload: Bytes::from(payload) })
}

/// One entry of the queue of the recheck task.
pub(crate) enum Recheck {
    /// A commit: its sequence and the collections of its changes.
    Commit { seq: u64, collections: BTreeSet<CollectionName> },
    /// A room whose join read the rules before a commit that the recheck task did not check it for.
    Room(DocumentId),
}

/// The recheck task: the queued entries in order, until the rooms go.
pub(crate) async fn run(rooms: Weak<Rooms>, wake: Arc<Notify>) {
    loop {
        let Some(held) = rooms.upgrade() else { return };
        let next = locked(&held.rechecks).pop_front();
        match next {
            Some(entry) => held.recheck(entry).await,
            None => {
                drop(held);
                wake.notified().await;
            }
        }
    }
}

impl Rooms {
    /// The commit `commit` (spec 14.1): queues its collections for the recheck task. It runs on the writer thread of the
    /// database, so it only queues and never waits.
    pub fn on_commit(&self, commit: &Commit) {
        self.access_epoch.fetch_add(1, Ordering::SeqCst);
        let collections = commit.changes.iter().map(|change| change.collection.clone());
        let mut queue = locked(&self.rechecks);
        // With no room and nothing queued there is nothing to check: an open that runs now reads the epoch.
        if queue.is_empty() && self.count() == 0 {
            drop(queue);
            self.rechecked_through.fetch_max(commit.seq, Ordering::SeqCst);
            self.notify_changed();
            return;
        }
        // Commits that wait for the task merge into one entry: the queue stays small, and each check reads the rules
        // and the rows as they are when it runs.
        if let Some(Recheck::Commit { seq, collections: queued }) = queue.back_mut() {
            *seq = (*seq).max(commit.seq);
            queued.extend(collections);
        } else {
            queue.push_back(Recheck::Commit { seq: commit.seq, collections: collections.collect() });
        }
        drop(queue);
        self.recheck_wake.notify_one();
    }

    /// The access epoch: the count of the commits that `on_commit` saw.
    pub(crate) fn access_epoch(&self) -> u64 {
        self.access_epoch.load(Ordering::SeqCst)
    }

    /// Queues a recheck of the room of `document`.
    pub(crate) fn queue_room_recheck(&self, document: DocumentId) {
        locked(&self.rechecks).push_back(Recheck::Room(document));
        self.recheck_wake.notify_one();
    }

    /// The highest commit sequence whose recheck has ended. A test and diagnostic reading.
    #[must_use]
    pub fn rechecked_through(&self) -> u64 {
        self.rechecked_through.load(Ordering::SeqCst)
    }

    /// One entry of the queue.
    async fn recheck(self: &Arc<Self>, entry: Recheck) {
        let (rooms, seq) = match entry {
            Recheck::Commit { seq, collections } => (self.affected_rooms(&collections), Some(seq)),
            Recheck::Room(document) => (self.room(&document).into_iter().collect(), None),
        };
        for room in rooms {
            let held = self.clone();
            if blocking(move || held.recheck_room(&room)).await.is_err() {
                tracing::error!(code = "server_error", "the access recheck of a room failed");
            }
        }
        if let Some(seq) = seq {
            self.rechecked_through.fetch_max(seq, Ordering::SeqCst);
        }
        self.notify_changed();
    }

    /// The loaded rooms whose row collection is in `collections`, or reads one of them in its read rule or its update
    /// rule.
    fn affected_rooms(&self, collections: &BTreeSet<CollectionName>) -> Vec<Arc<Room>> {
        let Ok(database) = self.database() else { return Vec::new() };
        let schema = database.schema();
        let mut affected = collections.clone();
        for collection in collections {
            affected.extend(schema.dependents_of(collection));
            affected.extend(schema.update_dependents_of(collection));
        }
        let rooms: Vec<Arc<Room>> = super::lock_table(&self.table).rooms.values().cloned().collect();
        rooms.into_iter().filter(|room| room.opened().is_ok_and(|opened| affected.contains(&opened.target.collection))).collect()
    }

    /// The recheck of each connection of `room`, on a blocking thread.
    fn recheck_room(&self, room: &Arc<Room>) {
        let (Ok(database), Ok(_)) = (self.database(), room.opened()) else { return };
        let members: Vec<(u64, RoomConn)> = room.lock().conns.values().map(|member| (member.joined, member.conn.clone())).collect();
        if members.is_empty() {
            return;
        }
        let target = match database.yjs_target(room.document()) {
            Ok(target) => target,
            Err(failure) => {
                // The row is gone (`unknown_document`), or the read failed: each connection is closed (fail closed), and
                // opens again.
                let refusal = store_refusal(&failure);
                for (joined, conn) in &members {
                    self.close_member(room, *joined, conn, refusal);
                }
                if refusal == OpenRefusal::UnknownDocument {
                    self.drop_gone(room);
                }
                return;
            }
        };
        let mut roles = Vec::new();
        for (joined, conn) in members {
            match self.checked_rights(&database, &conn, &target) {
                Ok((true, writable)) => roles.push((conn.id, joined, writable && conn.may_write)),
                Ok((false, _)) => self.close_member(room, joined, &conn, OpenRefusal::NotAllowed),
                Err(refusal) => self.close_member(room, joined, &conn, refusal),
            }
        }
        self.apply_roles(room, &roles);
    }

    /// The read right and the edit right of `conn` on the row of `target`, counted as rule checks. A connection with no
    /// user (a share connection, Task 13) may not read.
    pub(crate) fn checked_rights(&self, database: &Database, conn: &RoomConn, target: &DocTarget) -> Result<(bool, bool), OpenRefusal> {
        let Some(user) = conn.user.as_ref() else { return Ok((false, false)) };
        let rights = super::open::rights(database, user, target);
        self.count_checks(if matches!(rights, Ok((true, _))) { 2 } else { 1 });
        rights
    }

    /// The connection `conn` of the join `joined` leaves `room` (through [`Rooms::leave`], so the others get its
    /// awareness leave) and gets `closed` with `refusal`. A connection that left, or opened the document again, is left
    /// as it is.
    fn close_member(&self, room: &Room, joined: u64, conn: &RoomConn, refusal: OpenRefusal) {
        if !self.leave_member(conn.id, room.document(), Some(joined)) {
            return;
        }
        tracing::debug!(code = refusal.code(), "a recheck closed a document for a connection");
        let Some(document) = ulid_bytes(room.document()) else { return };
        conn.send(socket::coded(FrameKind::Close, document, 0, refusal.code(), refusal.message()));
    }

    /// The new roles of the connections of `room` (`(connection, join, may edit)`): each member whose read-only flag
    /// changes gets a new `state_reply` with the flag, the committed state vector and an empty diff (ruling 47). The
    /// frames go under the work lock, so that they keep their order with the acks and broadcasts of the commits. A sticky
    /// member (ruling 48) stays read-only.
    fn apply_roles(&self, room: &Room, roles: &[(u64, u64, bool)]) {
        let changes = |inner: &Inner| {
            roles.iter().any(|(id, joined, writable)| {
                inner.conns.get(id).is_some_and(|member| member.joined == *joined && member.read_only != (member.sticky || !writable))
            })
        };
        // The work lock only when a role changes: a recheck that changes nothing never waits for an apply or a join.
        if !changes(&room.lock()) {
            return;
        }
        let Some(document) = ulid_bytes(room.document()) else { return };
        let work = room.work();
        let mut frames = Vec::new();
        {
            let mut inner = room.lock();
            for (id, joined, writable) in roles {
                let Some(member) = inner.conns.get_mut(id).filter(|member| member.joined == *joined) else { continue };
                let read_only = member.sticky || !writable;
                if member.read_only == read_only {
                    continue;
                }
                member.read_only = read_only;
                // A new `state_reply`: the first drop after it sends `read_only` again, and the first update after it
                // may be the client's large diff through chunks (spec 12.4).
                member.warned = false;
                member.first_diff = true;
                frames.push((member.conn.clone(), role_frame(document, &work, read_only)));
            }
        }
        for (conn, frame) in frames {
            conn.send(frame);
        }
        drop(work);
    }

    /// A room whose row is gone, with no connection and no open in progress, parks at once: it leaves the table and its
    /// memory goes with the last reference. It writes no checkpoint, as the store deleted the document with its row. A
    /// room with an open in progress parks later, as an idle room does.
    fn drop_gone(&self, room: &Arc<Room>) {
        let mut table = super::lock_table(&self.table);
        if !table.rooms.get(room.document()).is_some_and(|held| Arc::ptr_eq(held, room)) {
            return;
        }
        let mut inner = room.lock();
        if !inner.conns.is_empty() || inner.openers > 0 {
            return;
        }
        inner.state = RoomState::Parking;
        if let Some(park) = inner.park.take() {
            park.abort();
        }
        drop(inner);
        table.rooms.remove(room.document());
        drop(table);
        self.notify_changed();
    }

    /// Ruling 48: the connection `conn_id` got a lasting `not_allowed` on an update of `room`; it is read-only for the
    /// document until it opens it again. It gets the read-only `state_reply` (committed state vector, empty diff), then
    /// `error` `refused_read_only` with seq 0, once. Called under the work lock, after the `not_allowed` frames.
    pub(crate) fn refuse_for_good(&self, room: &Room, work: &Work, conn_id: u64) {
        let Some(document) = ulid_bytes(room.document()) else { return };
        let conn = {
            let mut inner = room.lock();
            let Some(member) = inner.conns.get_mut(&conn_id) else { return };
            if member.sticky {
                return;
            }
            member.sticky = true;
            member.read_only = true;
            member.warned = false;
            member.conn.clone()
        };
        tracing::debug!(code = REFUSED_READ_ONLY, "a connection is read-only until it opens the document again");
        conn.send(role_frame(document, work, true));
        conn.send(socket::coded(FrameKind::Error, document, 0, REFUSED_READ_ONLY, message_of(REFUSED_READ_ONLY)));
    }

    /// Counts the rule checks of a recheck (a test reading).
    pub(crate) fn count_checks(&self, checks: usize) {
        #[cfg(feature = "test-support")]
        self.hooks.checks.fetch_add(checks, Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        let _ = checks;
    }
}

#[cfg(feature = "test-support")]
impl Rooms {
    /// The rule checks of the rechecks so far: one for each read rule and one for each update rule that a recheck (or the
    /// check of a join after a commit) ran.
    #[must_use]
    pub fn rechecks(&self) -> usize {
        self.hooks.checks.load(Ordering::SeqCst)
    }
}

/// The queue of the recheck task, in the order of the commits.
pub(crate) type Queue = std::sync::Mutex<VecDeque<Recheck>>;
