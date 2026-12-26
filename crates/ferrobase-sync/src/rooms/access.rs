//! The access recompute of the rooms (spec 2d section 14.1; plan 2d-3 Task 12; ruling 48).
//!
//! - [`Rooms::on_commit`] runs on the writer thread of the database after each commit. It counts the commit in the
//!   access epoch, finds the rooms that the commit affects, marks them so that their frames wait for their recheck
//!   (ruling 50, [`Room::mark`]), and queues them for the recheck task. It never waits for a recheck, an apply or a join.
//!   A room is affected when its row collection is in the commit, or is in `Schema::dependents_of` or
//!   `Schema::update_dependents_of` of a collection of the commit.
//! - The recheck task takes the queued entries in order, one at a time; the rooms of one entry are checked at the same
//!   time, at most `PARALLEL_RECHECKS`. Each check runs on a blocking thread, never on the writer thread and never in
//!   the task of a connection. At its end the held frames of the room go to the connections that are still in it.
//! - For each connection of the room: a document whose row is gone closes with `closed` `unknown_document` and the room
//!   parks; a lost read right closes it with `closed` `not_allowed`; a change between read-only and edit sends a new
//!   `state_reply` with the new flag, the committed state vector and an empty diff (ruling 47). A check that fails, or
//!   panics, closes the document with its code (`storage` for a panic: fail closed). Each close goes through
//!   [`Rooms::leave`], so the others get the synthetic leave of its awareness ids.
//! - An open reads the access epoch before it reads the rules. When a commit came before its join, the join reads the
//!   row and the rules again under the work lock, and queues a recheck of the room when one more came during that read.
//! - Ruling 48: after a lasting `not_allowed` on an update, the connection is read-only for the document until it opens
//!   the document again: it gets the read-only `state_reply`, then a binary `error` `refused_read_only` (seq 0).
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Weak, atomic::Ordering},
};

use bytes::Bytes;
use ferrobase_data::{CollectionName, Commit, Database, yjs::DocTarget};
use futures_util::StreamExt as _;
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
fn role_frame(document: [u8; 16], work: &Work, read_only: bool) -> Bytes {
    let payload = state_reply_payload(read_only, &work.committed_vector(), &EMPTY_DIFF);
    encode_frame(&YjsFrame { kind: FrameKind::StateReply, document, seq: work.seq, payload: Bytes::from(payload) }).into()
}

/// One entry of the queue of the recheck task.
pub(crate) enum Recheck {
    /// Commits that wait for the task: their highest sequence and access epoch, and the rooms that they marked.
    Commit { seq: u64, epoch: u64, rooms: Vec<Arc<Room>> },
    /// A room whose join read the rules before a commit that the recheck task did not check it for, marked with
    /// [`Room::mark_join`].
    Room { room: Arc<Room> },
}

/// The rooms of one entry that are checked at the same time, at most: a slow room (a large join encode that holds its
/// work lock) does not keep the `closed` of the others back.
const PARALLEL_RECHECKS: usize = 4;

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
    /// The commit `commit` (spec 14.1): marks the rooms that it affects, so that their frames wait for their recheck
    /// (ruling 50), and queues them for the recheck task. It runs on the writer thread of the database: it reads the
    /// schema and the table of the rooms, and never waits for a recheck, an apply or a join.
    pub fn on_commit(&self, commit: &Commit) {
        let epoch = self.access_epoch.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        let rooms = self.affected_rooms(commit);
        for room in &rooms {
            room.mark(epoch);
        }
        let mut queue = locked(&self.rechecks);
        // With no affected room and nothing queued there is nothing to check: an open that runs now reads the epoch.
        if queue.is_empty() && rooms.is_empty() {
            drop(queue);
            self.rechecked_through.fetch_max(commit.seq, Ordering::SeqCst);
            self.notify_changed();
            return;
        }
        // Commits that wait for the task merge into one entry: the queue stays small, and each check reads the rules
        // and the rows as they are when it runs.
        if let Some(Recheck::Commit { seq, epoch: queued_epoch, rooms: queued }) = queue.back_mut() {
            *seq = (*seq).max(commit.seq);
            *queued_epoch = (*queued_epoch).max(epoch);
            for room in rooms {
                if !queued.iter().any(|held| Arc::ptr_eq(held, &room)) {
                    queued.push(room);
                }
            }
        } else {
            queue.push_back(Recheck::Commit { seq: commit.seq, epoch, rooms });
        }
        drop(queue);
        self.recheck_wake.notify_one();
    }

    /// The access epoch: the count of the commits that `on_commit` saw.
    pub(crate) fn access_epoch(&self) -> u64 {
        self.access_epoch.load(Ordering::SeqCst)
    }

    /// Marks `room` for the recheck of a join and queues that recheck: its frames wait for it (ruling 50). The mark is
    /// the room's own, so the end of the recheck of an earlier commit (which may have run before the member entered the
    /// room) does not end the hold, and the shared access epoch does not move: a join in another room does not read the
    /// rules again or queue a recheck because of it.
    pub(crate) fn queue_room_recheck(&self, room: &Arc<Room>) {
        room.mark_join();
        locked(&self.rechecks).push_back(Recheck::Room { room: room.clone() });
        self.recheck_wake.notify_one();
    }

    /// The highest commit sequence whose recheck has ended. A test and diagnostic reading.
    #[must_use]
    pub fn rechecked_through(&self) -> u64 {
        self.rechecked_through.load(Ordering::SeqCst)
    }

    /// One entry of the queue.
    async fn recheck(self: &Arc<Self>, entry: Recheck) {
        #[cfg(feature = "test-support")]
        {
            let gate = locked(&self.hooks.held_recheck).take();
            if let Some(gate) = gate {
                gate.wait().await;
            }
        }
        let (rooms, epoch, seq) = match entry {
            Recheck::Commit { seq, epoch, rooms } => (rooms, Some(epoch), Some(seq)),
            Recheck::Room { room } => (vec![room], None, None),
        };
        futures_util::stream::iter(rooms).for_each_concurrent(PARALLEL_RECHECKS, |room| self.clone().recheck_one(room, epoch)).await;
        if let Some(seq) = seq {
            self.rechecked_through.fetch_max(seq, Ordering::SeqCst);
        }
        self.notify_changed();
    }

    /// The recheck of `room` for the access epoch `epoch` of a commit (`None`: for a join), on a blocking thread; then
    /// its held frames go (ruling 50). A recheck that panics closes each connection of the room with `storage` (fail
    /// closed).
    async fn recheck_one(self: Arc<Self>, room: Arc<Room>, epoch: Option<u64>) {
        let (rooms, checked) = (self.clone(), room.clone());
        if blocking(move || rooms.recheck_room(&checked)).await.is_err() {
            tracing::error!(code = "storage", "the access recheck of a room failed; each connection of the room is closed");
            for (conn, joined) in room.members() {
                self.close_member(&room, joined, &conn, OpenRefusal::Storage);
            }
        }
        match epoch {
            Some(epoch) => room.release(epoch),
            None => room.release_join(),
        }
    }

    /// The loaded rooms whose row collection is in a change of `commit`, or that read one of its collections in their
    /// read rule or their update rule. With no database (it cannot occur once a room exists) each room is affected: its
    /// recheck closes each connection (fail closed).
    fn affected_rooms(&self, commit: &Commit) -> Vec<Arc<Room>> {
        let rooms: Vec<Arc<Room>> = super::lock_table(&self.table).rooms.values().cloned().collect();
        if rooms.is_empty() {
            return rooms;
        }
        let Ok(database) = self.database() else {
            tracing::error!(code = "storage", "the access recheck has no database; each room is checked");
            return rooms;
        };
        let schema = database.schema();
        let collections: BTreeSet<CollectionName> = commit.changes.iter().map(|change| change.collection.clone()).collect();
        let mut affected = collections.clone();
        for collection in &collections {
            affected.extend(schema.dependents_of(collection));
            affected.extend(schema.update_dependents_of(collection));
        }
        // A room with a share connection whose share collection changed: the share row can be gone (spec 14.5; Review
        // Focus 5). A share connection of the read role never appends, so the store's check of its row never runs for it.
        // The members are scanned only when a ready share connection holds a changed collection (review M8): each share
        // connection holds its collection from its `hello` on, before it can join a room.
        let any_share = self.share_collections.any_of(&collections);
        let shares_changed = |room: &Arc<Room>| {
            any_share
                && room.members().iter().any(|(conn, _)| conn.share.as_ref().is_some_and(|claims| collections.contains(&claims.share.0)))
        };
        rooms
            .into_iter()
            .filter(|room| room.opened().is_ok_and(|opened| affected.contains(&opened.target.collection)) || shares_changed(room))
            .collect()
    }

    /// The recheck of each connection of `room`, on a blocking thread. A check that fails closes the connection with its
    /// code (fail closed).
    fn recheck_room(&self, room: &Arc<Room>) {
        let members = room.members();
        if members.is_empty() {
            return;
        }
        #[cfg(feature = "test-support")]
        let fault = self.take_recheck_fault();
        #[cfg(feature = "test-support")]
        let (fail_target, fail_rights) = match fault {
            Some(RecheckFault::Panic) => panic!("a test fault of the access recheck"),
            _ => (fault == Some(RecheckFault::Target), fault == Some(RecheckFault::Rights)),
        };
        #[cfg(not(feature = "test-support"))]
        let (fail_target, fail_rights) = (false, false);
        let read = self.database().and_then(|database| {
            let target = if fail_target {
                Err(OpenRefusal::Storage)
            } else {
                database.yjs_target(room.document()).map_err(|failure| store_refusal(&failure))
            };
            target.map(|target| (database, target))
        });
        let (database, target) = match read {
            Ok(read) => read,
            Err(refusal) => {
                // The row is gone (`unknown_document`), or a read failed: each connection is closed (fail closed), and
                // opens again.
                for (conn, joined) in &members {
                    self.close_member(room, *joined, conn, refusal);
                }
                if refusal == OpenRefusal::UnknownDocument {
                    self.drop_gone(room);
                }
                return;
            }
        };
        let mut roles = Vec::new();
        for (conn, joined) in members {
            let rights = if fail_rights { Err(OpenRefusal::Storage) } else { self.checked_rights(&database, &conn, &target) };
            match rights {
                Ok((true, writable)) => roles.push((conn.id, joined, writable && conn.may_write)),
                Ok((false, _)) => self.close_member(room, joined, &conn, OpenRefusal::NotAllowed),
                Err(refusal) => self.close_member(room, joined, &conn, refusal),
            }
        }
        self.apply_roles(room, &roles);
    }

    /// The read right and the edit right of `conn` on the row of `target`, counted as rule checks. A share connection
    /// (spec 14.5) has both rights of its credential's role on its own document while its share row exists, and none
    /// after the delete of the row (Review Focus 5); a connection with no user and no share may not read.
    pub(crate) fn checked_rights(&self, database: &Database, conn: &RoomConn, target: &DocTarget) -> Result<(bool, bool), OpenRefusal> {
        let rights = super::open::conn_rights(database, conn, target);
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
                frames.push((member.conn.clone(), member.joined, role_frame(document, &work, read_only)));
            }
        }
        for (conn, joined, frame) in frames {
            room.deliver(&conn, joined, frame);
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

    /// Ruling 48: the connection `conn_id` got a lasting `not_allowed` on an update of its join `joined` of `room`; it is
    /// read-only for the document until it opens it again. It gets the read-only `state_reply` (committed state vector,
    /// empty diff), then `error` `refused_read_only` with seq 0, once. Called under the work lock, after the `not_allowed`
    /// frames. A connection that opened the document again since that update is left as it is.
    pub(crate) fn refuse_for_good(&self, room: &Room, work: &Work, conn_id: u64, joined: u64) {
        let Some(document) = ulid_bytes(room.document()) else { return };
        let conn = {
            let mut inner = room.lock();
            let Some(member) = inner.conns.get_mut(&conn_id).filter(|member| member.joined == joined) else { return };
            if member.sticky {
                return;
            }
            member.sticky = true;
            member.read_only = true;
            member.warned = false;
            member.conn.clone()
        };
        tracing::debug!(code = REFUSED_READ_ONLY, "a connection is read-only until it opens the document again");
        room.deliver(&conn, joined, role_frame(document, work, true));
        room.deliver(&conn, joined, socket::coded(FrameKind::Error, document, 0, REFUSED_READ_ONLY, message_of(REFUSED_READ_ONLY)));
    }

    /// Counts the rule checks of a recheck (a test reading).
    pub(crate) fn count_checks(&self, checks: usize) {
        #[cfg(feature = "test-support")]
        self.hooks.checks.fetch_add(checks, Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        let _ = checks;
    }
}

/// A failure that a test makes in the next recheck of a room (`Rooms::fail_next_recheck`).
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecheckFault {
    /// The read of the row of the document fails with `storage`.
    Target,
    /// The rule check of each connection fails with `storage`.
    Rights,
    /// The recheck panics.
    Panic,
}

#[cfg(feature = "test-support")]
impl Rooms {
    /// The rule checks of the rechecks so far: one for each read rule and one for each update rule that a recheck (or the
    /// check of a join after a commit) ran.
    #[must_use]
    pub fn rechecks(&self) -> usize {
        self.hooks.checks.load(Ordering::SeqCst)
    }

    /// The next entry of the recheck task waits at the gate that this gives, before it checks a room (a test hook).
    pub fn hold_next_recheck(&self) -> super::LoadGate {
        let gate = super::LoadGate::new();
        *locked(&self.hooks.held_recheck) = Some(gate.clone());
        gate
    }

    /// The next recheck of a room with a connection fails with `fault` (a test hook).
    pub fn fail_next_recheck(&self, fault: RecheckFault) {
        *locked(&self.hooks.recheck_fault) = Some(fault);
    }

    /// The fault of `fail_next_recheck`, once.
    fn take_recheck_fault(&self) -> Option<RecheckFault> {
        locked(&self.hooks.recheck_fault).take()
    }
}

/// The queue of the recheck task, in the order of the commits.
pub(crate) type Queue = std::sync::Mutex<VecDeque<Recheck>>;
