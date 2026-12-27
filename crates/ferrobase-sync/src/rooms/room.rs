//! One room: the Yjs document of one `_yjs_documents` row in memory, the connections that opened it, its batches, and
//! its state in the life cycle of spec 2d section 11.1.
//!
//! A room has three locks. The work lock ([`Room::work`]) holds the batches and the committed state, and orders each
//! change of the document: an apply, a rebuild, the bookkeeping of a commit and the join of a connection. Only code on a
//! blocking thread takes it (the applies are CPU work). The awareness lock ([`Room::awareness`]) holds the awareness
//! states (spec 12.5). The inner lock ([`Room::lock`]) holds the state, the connections and the counts, for short reads.
//! The order is: the work lock, then the lock of the table of the rooms, then the inner lock; and the work lock, then
//! the awareness lock, then the inner lock. The lock of the table and the awareness lock are never held together.
//!
//! A room lock may be held while `RoomConn::send` calls the closer of a connection, which takes the hub's
//! `connections` lock (and only that lock). So no code calls into the rooms while it holds `connections`: that would
//! close a cycle (awareness → send → closer → `connections` against `connections` → leave → awareness).
//!
//! Ruling 50: the frames of a room to its connections (the updates and acks of the commits, the errors of the refused
//! batches, the role changes and the awareness relays) go through [`Room::deliver`]. From a commit that needs an access
//! recheck of the room ([`Room::mark`]) to the end of that recheck ([`Room::release`]), they wait in the hold of the
//! room; at the end they go, in order, to each connection that is still in the room with the same join. So a connection
//! that lost the read right gets no content of a change after the commit that removed it. The hold lock comes after the
//! work lock and the awareness lock, and before the inner lock; it is never held with the lock of the table. A `closed`
//! does not wait: the connection that it closes left the room, and gets none of the held frames.
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use ferrobase_data::yjs::{DocTarget, DocumentId};
use ferrobase_yjs::{Awareness, DocError, MAX_BOUND_IDS, Relayed, YDoc};
use tokio::sync::watch;

use super::{OpenRefusal, RoomConn, RoomFrame, batch::Work};
use crate::{
    limits::MAX_FRAME_BYTES,
    yjs_wire::{FrameKind, HEADER_BYTES, YjsFrame, decode_frame, encode_frame, ulid_bytes},
};

/// The state of a room (spec 11.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomState {
    /// The first open reads the checkpoint and the log, and builds the document.
    Loading,
    /// The document is in memory, and a connection has it open or an open of it runs.
    Open,
    /// No connection has the document open since `since` (the hub's clock, from the Unix epoch). After
    /// `yjs.parkAfterMs` the room parks.
    Idle {
        /// The time of the last leave.
        since: Duration,
    },
    /// The room leaves the hub, writes a checkpoint when its log has rows, and frees its memory.
    Parking,
    /// The load failed, or the document is poisoned. Each open that waited gets `storage`; the next open makes a new
    /// room and loads again.
    Broken,
}

/// The document of an open room, as its last load (or rebuild) made it.
pub(crate) struct Opened {
    /// The document, with the server client id of the last load.
    pub(crate) doc: YDoc,
    /// `server_client_id(Database::database_id())`, read in the last load (rulings 9 and 46).
    pub(crate) server_id: u64,
    /// The row field that holds the document.
    pub(crate) target: DocTarget,
}

/// A connection in a room, with what the room keeps for it.
pub(crate) struct Member {
    /// The connection.
    pub(crate) conn: RoomConn,
    /// The number of the join (`Rooms::joins`): a recheck changes only the member of the join that it checked.
    pub(crate) joined: u64,
    /// True when the connection may not write this document (its update rule, its token's scopes, or `sticky`).
    pub(crate) read_only: bool,
    /// True once the store refused an update of the connection with the lasting `not_allowed` (ruling 48): the
    /// connection stays read-only for this document until it opens it again, whatever a recheck finds.
    pub(crate) sticky: bool,
    /// True once the connection got its `read_only` error for this document.
    pub(crate) warned: bool,
    /// True until the first update after the `state_reply`: only that update may be larger than `yjs.maxUpdateBytes`,
    /// through chunks (spec 12.4).
    pub(crate) first_diff: bool,
    /// The document sequence of the `state_reply` of the join: the reply holds each commit up to it, so the update of
    /// such a commit does not go to this member again. A join can copy the store after the store has a batch whose
    /// bookkeeping waits for the join's lock.
    pub(crate) replied: u64,
}

/// What the inner lock of a room holds.
pub(crate) struct Inner {
    pub(crate) state: RoomState,
    /// The document, once the load has made it.
    pub(crate) opened: Option<Arc<Opened>>,
    /// Why the load failed, for a room in `Broken`: `UnknownDocument` or `Storage`.
    pub(crate) failure: Option<OpenRefusal>,
    /// The connections that have the document open, by connection id.
    pub(crate) conns: HashMap<u64, Member>,
    /// The opens that run now: a room with one is not idle, and is never parked.
    pub(crate) openers: usize,
    /// The number of the last use of the room ([`super::Rooms`] counts the uses): the least recently used idle room parks
    /// first.
    pub(crate) last_use: u64,
    /// The task that parks the room after `yjs.parkAfterMs` of idle time; aborted when the room is used again.
    pub(crate) park: Option<tokio::task::AbortHandle>,
    /// The batches of the room that are not committed or refused yet (a copy of the count of the work lock): a room
    /// with one does not park.
    pub(crate) uncommitted: usize,
    /// The sequences of the store notices that came while the room was in `Loading`: its load can have read the store
    /// before those commits, so the writer takes the notice again when the load ends. Empty for a reload.
    pub(crate) missed: Option<Vec<u64>>,
}

/// The frames of a room that wait for the end of its access recheck (ruling 50).
#[derive(Default)]
struct Hold {
    /// The highest access epoch of a commit that needs a recheck of the room.
    wanted: u64,
    /// The highest access epoch whose recheck of the room has ended.
    checked: u64,
    /// The rechecks of joins of the room that have not ended. They count apart from the commit epochs: the shared epoch
    /// moves only with commits, so a join in one room never makes a join in another room recheck it.
    joins: usize,
    /// The joins (the connection and the number of its join) whose awareness snapshot is due. The snapshot is built
    /// when the frames go, so it is current and does not count against the bound of the held frames.
    snapshots: Vec<(RoomConn, u64)>,
    /// The frames that wait, in order: the connection, the number of its join, the frame.
    frames: Vec<(RoomConn, u64, RoomFrame)>,
    /// The count of the frames that wait for each connection, bounded by its queue.
    counts: HashMap<u64, usize>,
}

/// True for an `awareness` frame.
fn is_awareness(frame: &Bytes) -> bool {
    decode_frame(frame).is_ok_and(|decoded| decoded.kind == FrameKind::Awareness)
}

impl Hold {
    /// True while a recheck of a commit or of a join of the room has not ended: the frames wait.
    fn due(&self) -> bool {
        self.checked < self.wanted || self.joins > 0
    }
}

/// One room. Its inner lock is taken after the lock of the table of the rooms, never before it.
pub struct Room {
    document: DocumentId,
    inner: Mutex<Inner>,
    /// The batches and the committed state, and the order of the changes of the document.
    work: Mutex<Work>,
    /// True once the load has ended (with a document or with a failure). The opens that did not load wait for it.
    loaded: watch::Sender<bool>,
    /// The awareness states of the room (spec 12.5). Its lock is taken after the work lock and before the inner lock;
    /// each relay and each leave sends under it, so that each connection gets the awareness updates in one order, and
    /// a join that takes the snapshot under it gets each later update and none that the snapshot holds.
    awareness: Mutex<Awareness>,
    /// The frames that wait for the end of the access recheck of the room (ruling 50).
    hold: Mutex<Hold>,
    /// The (client id, sender principal) pairs whose dropped awareness entry was logged (ruling 52): a leaf lock, taken
    /// only under the awareness lock.
    awareness_warned: Mutex<HashSet<(u64, String)>>,
}

/// The mark of the line of ruling 55 in the warned set: `u64::MAX`, the server's local id, which no client uses.
const OVER_CAP_MARK: u64 = u64::MAX;

/// The mark of the line of ruling 57 in the warned set: past 2^53, so no JavaScript client uses it.
const HELD_MARK: u64 = u64::MAX - 1;

/// The mark of the line of the room cap (ruling 59) in the warned set: past 2^53, as [`HELD_MARK`].
const ROOM_FULL_MARK: u64 = u64::MAX - 2;

/// The kind of a principal of `RoomConn::principal`, for the log: `user`, `share` or `connection`. Only the kind: the
/// rest of a principal names a user or a share row.
fn principal_kind(principal: &str) -> &'static str {
    match principal.split_once(':').map(|(kind, _)| kind) {
        Some("user") => "user",
        Some("share") => "share",
        _ => "connection",
    }
}

impl Room {
    /// A new room in `Loading`, with one opener.
    pub(crate) fn loading(document: DocumentId, last_use: u64) -> Room {
        let inner = Inner {
            state: RoomState::Loading,
            opened: None,
            failure: None,
            conns: HashMap::new(),
            openers: 1,
            last_use,
            park: None,
            uncommitted: 0,
            missed: None,
        };
        Room {
            document,
            inner: Mutex::new(inner),
            work: Mutex::new(Work::default()),
            loaded: watch::Sender::new(false),
            awareness: Mutex::new(Awareness::new()),
            hold: Mutex::new(Hold::default()),
            awareness_warned: Mutex::new(HashSet::new()),
        }
    }

    /// The hold lock of the room: after the work lock and the awareness lock, before the inner lock.
    fn hold(&self) -> MutexGuard<'_, Hold> {
        self.hold.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A commit at the access epoch `epoch` needs a recheck of the room: its frames wait from now until the recheck of
    /// that epoch ends (ruling 50).
    pub(crate) fn mark(&self, epoch: u64) {
        let mut hold = self.hold();
        hold.wanted = hold.wanted.max(epoch);
    }

    /// A join needs a recheck of the room: its frames wait from now until that recheck ends ([`Room::release_join`]).
    /// The end of the recheck of a commit does not end this hold.
    pub(crate) fn mark_join(&self) {
        let mut hold = self.hold();
        hold.joins = hold.joins.saturating_add(1);
    }

    /// Sends `frame` to the connection `conn` of the join `joined`, or keeps it in the hold while a recheck of the room
    /// is due (ruling 50). A connection whose held frames fill its queue is closed with `fell_behind` (ruling 44).
    pub(crate) fn deliver(&self, conn: &RoomConn, joined: u64, frame: Bytes) {
        let mut hold = self.hold();
        // The send under the hold lock: a frame never passes the held frames of a release that runs.
        if !hold.due() {
            conn.send(frame);
            return;
        }
        let count = hold.counts.entry(conn.id).or_insert(0);
        if *count >= conn.out.max_capacity() {
            conn.fell_behind();
            return;
        }
        *count = count.saturating_add(1);
        let Some(frame) = conn.count(frame) else { return };
        hold.frames.push((conn.clone(), joined, frame));
    }

    /// The recheck of the access epoch `epoch` has ended. When no later recheck is due, the held frames go, in order, to
    /// each connection that is still in the room with the same join; a connection that the recheck closed gets none.
    pub(crate) fn release(&self, epoch: u64) {
        // The awareness lock first (the lock order): a due snapshot is built under it, and no relay passes it.
        let awareness = self.awareness();
        let mut hold = self.hold();
        hold.checked = hold.checked.max(epoch);
        self.send_held(&awareness, hold);
    }

    /// The recheck of a join ([`Room::mark_join`]) has ended; the held frames go as for [`Room::release`].
    pub(crate) fn release_join(&self) {
        let awareness = self.awareness();
        let mut hold = self.hold();
        hold.joins = hold.joins.saturating_sub(1);
        self.send_held(&awareness, hold);
    }

    /// When no recheck is due, sends the held frames, in order, to each connection that is still in the room with the
    /// same join. A join whose snapshot is due gets the current snapshot first, and not its held awareness frames: the
    /// snapshot has their entries.
    fn send_held(&self, awareness: &Awareness, mut hold: MutexGuard<'_, Hold>) {
        if hold.due() {
            return;
        }
        hold.counts.clear();
        let frames = std::mem::take(&mut hold.frames);
        let snapshots = std::mem::take(&mut hold.snapshots);
        if frames.is_empty() && snapshots.is_empty() {
            return;
        }
        let joins: HashMap<u64, u64> = self.lock().conns.values().map(|member| (member.conn.id, member.joined)).collect();
        let current = |conn: &RoomConn, joined: u64| joins.get(&conn.id) == Some(&joined);
        let snapshots: Vec<(RoomConn, u64)> = snapshots.into_iter().filter(|(conn, joined)| current(conn, *joined)).collect();
        if !snapshots.is_empty() {
            let parts: Vec<Bytes> = awareness
                .snapshot_parts(MAX_FRAME_BYTES - HEADER_BYTES)
                .into_iter()
                .filter_map(|part| self.awareness_frame(part))
                .collect();
            for (conn, _) in &snapshots {
                for frame in &parts {
                    conn.send(frame.clone());
                }
            }
        }
        let has_snapshot = |conn: &RoomConn| snapshots.iter().any(|(held, _)| held.id == conn.id);
        for (conn, joined, frame) in frames {
            if !current(&conn, joined) || (has_snapshot(&conn) && is_awareness(frame.bytes())) {
                continue;
            }
            conn.queue(frame);
        }
        drop(hold);
    }

    /// The awareness lock of the room: after the work lock, before the inner lock.
    pub(crate) fn awareness(&self) -> MutexGuard<'_, Awareness> {
        self.awareness.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `awareness` frame of the room with `update`, or None when the id of the room is not a ULID (the open checks
    /// the id, so it does not occur).
    fn awareness_frame(&self, update: Vec<u8>) -> Option<Bytes> {
        let document = ulid_bytes(&self.document)?;
        Some(encode_frame(&YjsFrame { kind: FrameKind::Awareness, document, seq: 0, payload: Bytes::from(update) }).into())
    }

    /// The awareness snapshot of the join `joined` of `conn` is due when the held frames go (ruling 50): it goes only to
    /// a connection that the recheck keeps, built then. The caller holds the awareness lock and has marked the room.
    pub(crate) fn snapshot_due(&self, conn: &RoomConn, joined: u64) {
        self.hold().snapshots.push((conn.clone(), joined));
    }

    /// The connections of the room other than `conn_id`, with the numbers of their joins.
    fn others(&self, conn_id: u64) -> Vec<(RoomConn, u64)> {
        let inner = self.lock();
        inner.conns.values().filter(|member| member.conn.id != conn_id).map(|member| (member.conn.clone(), member.joined)).collect()
    }

    /// The connections of the room, with the numbers of their joins.
    pub(crate) fn members(&self) -> Vec<(RoomConn, u64)> {
        self.lock().conns.values().map(|member| (member.conn.clone(), member.joined)).collect()
    }

    /// The members whose `state_reply` does not hold the commit of the document sequence `seq`: the ones that its update
    /// goes to.
    pub(crate) fn members_before(&self, seq: u64) -> Vec<(RoomConn, u64)> {
        let members = self.lock();
        members.conns.values().filter(|member| member.replied < seq).map(|member| (member.conn.clone(), member.joined)).collect()
    }

    /// An awareness update of the connection `from` (spec 12.5): the room takes the entries that `from` may change and
    /// sends them to each other connection. A connection that is not in the room changes nothing. A read-only connection
    /// sends awareness too.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not an awareness update; nothing changes.
    pub(crate) fn relay_awareness(&self, from: u64, update: &[u8], share_total: usize) -> Result<(), DocError> {
        let mut awareness = self.awareness();
        let Some((principal, share)) = self.lock().conns.get(&from).map(|member| (member.conn.principal(), member.conn.share.is_some()))
        else {
            return Ok(());
        };
        // Ruling 52: an id that another principal used in this room is dropped with no error. Ruling 57: the cap of a
        // share counts for each of its connections; ruling 59: a share binds at most `share_total` ids in all, which the
        // caller clamps to a quarter of the room cap (ruling 60).
        let Relayed { update: sent, foreign, over_cap, room_full, held_by_other } =
            awareness.apply_as(from, &principal, share.then_some(share_total), update)?;
        if !foreign.is_empty() {
            self.warn_foreign(&principal, &foreign);
        }
        if over_cap {
            self.warn_once(&principal, OVER_CAP_MARK, "an awareness client id over the cap of its principal: the entry is dropped");
        }
        if held_by_other {
            self.warn_once(&principal, HELD_MARK, "an awareness client id of another live connection: the entry is dropped");
        }
        if room_full {
            self.warn_once(&principal, ROOM_FULL_MARK, "an awareness client id over the cap of the room: the entry is dropped");
        }
        if sent.is_empty() {
            return Ok(());
        }
        let Some(frame) = self.awareness_frame(sent) else { return Ok(()) };
        for (conn, joined) in self.others(from) {
            self.deliver(&conn, joined, frame.clone());
        }
        Ok(())
    }

    /// Logs at warn level, once for each (client id, sender principal) of the room, an awareness entry that `sender` sent
    /// for a client id that another principal holds (ruling 52). The line names the room and the kinds of the two
    /// principals (`user` or `share`), never a user id, a share row or a token. The caller holds the awareness lock; the
    /// set of the lines is a leaf lock after it, bounded by [`MAX_BOUND_IDS`] (past it, nothing more is logged).
    fn warn_foreign(&self, sender: &str, foreign: &[(u64, String)]) {
        let mut warned = self.awareness_warned.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, bound) in foreign {
            if warned.len() >= MAX_BOUND_IDS || !warned.insert((*id, sender.to_string())) {
                continue;
            }
            // No parent span: the span of a connection names its user (review M7).
            tracing::warn!(
                parent: None,
                room = %self.document.as_str(),
                bound = principal_kind(bound),
                sender = principal_kind(sender),
                "an awareness client id of another principal: the entry is dropped"
            );
        }
    }

    /// Logs `message` at warn level, once for each principal of the room and `mark`, with the room and the kind of the
    /// principal only: a drop at the cap of ruling 55 ([`OVER_CAP_MARK`]), of an id that another live connection holds
    /// (ruling 57, [`HELD_MARK`]), or at the room cap (ruling 59, [`ROOM_FULL_MARK`]). The set of the lines is the leaf lock of [`Room::warn_foreign`]; a mark is a
    /// client id that no client uses.
    fn warn_once(&self, sender: &str, mark: u64, message: &'static str) {
        let mut warned = self.awareness_warned.lock().unwrap_or_else(PoisonError::into_inner);
        if warned.len() >= MAX_BOUND_IDS || !warned.insert((mark, sender.to_string())) {
            return;
        }
        tracing::warn!(parent: None, room = %self.document.as_str(), sender = principal_kind(sender), "{message}");
    }

    /// The synthetic leave of the connection `conn_id`, which left the room (spec 12.5): each other connection gets one
    /// awareness update that sets each id of `conn_id` to null with the clock + 1, and the room forgets those ids.
    pub(crate) fn leave_awareness(&self, conn_id: u64) {
        let mut awareness = self.awareness();
        let Some(leave) = awareness.leave(conn_id) else { return };
        let Some(frame) = self.awareness_frame(leave) else { return };
        for (conn, joined) in self.others(conn_id) {
            self.deliver(&conn, joined, frame.clone());
        }
    }

    /// The id of the document.
    #[must_use]
    pub fn document(&self) -> &DocumentId {
        &self.document
    }

    /// The inner lock of the room.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The work lock of the room. Taken only on a blocking thread, before the lock of the table and the inner lock.
    pub(crate) fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state now.
    #[must_use]
    pub fn state(&self) -> RoomState {
        self.lock().state
    }

    /// The server client id of the room: `server_client_id(Database::database_id())` as its last load read it (ruling 9).
    /// A rebuild and a reload read the id again (ruling 46); a room that has not loaded has none.
    #[must_use]
    pub fn server_id(&self) -> Option<u64> {
        self.lock().opened.as_ref().map(|opened| opened.server_id)
    }

    /// The connections that have the document open now.
    #[must_use]
    pub fn connections(&self) -> usize {
        self.lock().conns.len()
    }

    /// The awareness entries that the room holds now (spec 12.5). A test and diagnostic reading.
    #[must_use]
    pub fn awareness_entries(&self) -> usize {
        self.awareness().len()
    }

    /// The awareness client ids that are bound to the principal `principal` (`user:<id>` or `share:<collection>/<id>`),
    /// live or idle. A test and diagnostic reading.
    #[must_use]
    pub fn awareness_bound_of(&self, principal: &str) -> usize {
        self.awareness().bound_of(principal)
    }

    /// The opens of the room that run now. A test and diagnostic reading.
    #[must_use]
    pub fn openers(&self) -> usize {
        self.lock().openers
    }

    /// The batches of the room that are not committed or refused yet. A test and diagnostic reading.
    #[must_use]
    pub fn uncommitted(&self) -> usize {
        self.lock().uncommitted
    }

    /// The full state of the document in memory, with the updates of the batches that are not committed yet (a test and
    /// diagnostic reading). `None` when the room has no document or the encode fails.
    #[must_use]
    pub fn encode_state(&self) -> Option<Vec<u8>> {
        let opened = self.lock().opened.clone()?;
        opened.doc.encode_state().ok()
    }

    /// Ends the load: the room is `Open` with `opened`, or `Broken` with `failure` (also a loaded room whose document is
    /// poisoned: its document goes). Each waiting open goes on. It gives the notice that came during the load.
    pub(crate) fn end_load(&self, outcome: Result<Opened, OpenRefusal>) -> Option<Vec<u64>> {
        let missed = {
            let mut inner = self.lock();
            match outcome {
                Ok(opened) => {
                    inner.opened = Some(Arc::new(opened));
                    inner.state = RoomState::Open;
                }
                Err(failure) => {
                    inner.opened = None;
                    inner.failure = Some(failure);
                    inner.state = RoomState::Broken;
                }
            }
            inner.missed.take()
        };
        self.loaded.send_replace(true);
        missed
    }

    /// Keeps the store notice of `appended` when the room still loads; false when it does not.
    pub(crate) fn keep_notice(&self, appended: &[u64]) -> bool {
        let mut inner = self.lock();
        if !matches!(inner.state, RoomState::Loading) {
            return false;
        }
        inner.missed.get_or_insert_default().extend_from_slice(appended);
        true
    }

    /// Puts the document of a rebuild in place of the one in memory; the state does not change.
    pub(crate) fn replace(&self, opened: Opened) {
        self.lock().opened = Some(Arc::new(opened));
    }

    /// Waits until the load has ended.
    pub(crate) async fn wait_loaded(&self) {
        let mut loaded = self.loaded.subscribe();
        // The sender lives as long as the room, which the caller holds: the wait ends only with the load.
        let _ = loaded.wait_for(|done| *done).await;
    }

    /// The document of the room, or why the load failed.
    pub(crate) fn opened(&self) -> Result<Arc<Opened>, OpenRefusal> {
        let inner = self.lock();
        match (&inner.opened, inner.failure) {
            (Some(opened), _) => Ok(opened.clone()),
            (None, Some(failure)) => Err(failure),
            (None, None) => Err(OpenRefusal::Storage),
        }
    }
}
