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
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use ferrobase_data::yjs::{DocTarget, DocumentId};
use ferrobase_yjs::{Awareness, DocError, YDoc};
use tokio::sync::watch;

use super::{OpenRefusal, RoomConn, batch::Work};
use crate::yjs_wire::{FrameKind, YjsFrame, encode_frame, ulid_bytes};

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
        };
        Room {
            document,
            inner: Mutex::new(inner),
            work: Mutex::new(Work::default()),
            loaded: watch::Sender::new(false),
            awareness: Mutex::new(Awareness::new()),
        }
    }

    /// The awareness lock of the room: after the work lock, before the inner lock.
    pub(crate) fn awareness(&self) -> MutexGuard<'_, Awareness> {
        self.awareness.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `awareness` frame of the room with `update`, or None when the id of the room is not a ULID (the open checks
    /// the id, so it does not occur).
    fn awareness_frame(&self, update: Vec<u8>) -> Option<Vec<u8>> {
        let document = ulid_bytes(&self.document)?;
        Some(encode_frame(&YjsFrame { kind: FrameKind::Awareness, document, seq: 0, payload: Bytes::from(update) }))
    }

    /// The connections of the room other than `conn_id`.
    fn others(&self, conn_id: u64) -> Vec<RoomConn> {
        self.lock().conns.values().filter(|member| member.conn.id != conn_id).map(|member| member.conn.clone()).collect()
    }

    /// An awareness update of the connection `from` (spec 12.5): the room takes the entries that `from` may change and
    /// sends them to each other connection. A connection that is not in the room changes nothing. A read-only connection
    /// sends awareness too.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not an awareness update; nothing changes.
    pub(crate) fn relay_awareness(&self, from: u64, update: &[u8]) -> Result<(), DocError> {
        let mut awareness = self.awareness();
        if !self.lock().conns.contains_key(&from) {
            return Ok(());
        }
        let sent = awareness.apply_from(from, update)?;
        if sent.is_empty() {
            return Ok(());
        }
        let Some(frame) = self.awareness_frame(sent) else { return Ok(()) };
        for conn in self.others(from) {
            conn.send(frame.clone());
        }
        Ok(())
    }

    /// The synthetic leave of the connection `conn_id`, which left the room (spec 12.5): each other connection gets one
    /// awareness update that sets each id of `conn_id` to null with the clock + 1, and the room forgets those ids.
    pub(crate) fn leave_awareness(&self, conn_id: u64) {
        let mut awareness = self.awareness();
        let Some(leave) = awareness.leave(conn_id) else { return };
        let Some(frame) = self.awareness_frame(leave) else { return };
        for conn in self.others(conn_id) {
            conn.send(frame.clone());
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
    /// poisoned: its document goes). Each waiting open goes on.
    pub(crate) fn end_load(&self, outcome: Result<Opened, OpenRefusal>) {
        {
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
        }
        self.loaded.send_replace(true);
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
