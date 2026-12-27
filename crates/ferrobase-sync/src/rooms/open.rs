//! The open of a room for a connection (spec 2d section 12.3 steps 2 to 4): the document's row, the read rule, the
//! count of the connection, then the load of the room and the `state_reply`. The checks come before the load: a refused
//! open makes no room and reads no document.
//!
//! The join of the connection runs under the work lock of the room, which also orders the bookkeeping of each commit
//! (Task 9 review M2, N1): the `seq` of the reply and the state that it encodes agree with the updates that the room
//! broadcasts after it, so no update is lost between the `state_reply` and the first broadcast. The reply holds the
//! committed state only (ruling 47): a joiner gets the edits of the batches in progress with the broadcast of their
//! commit. A room that broke or parks takes no join.
use std::sync::Arc;

use ferrobase_data::{
    CheckOperation, Database, Row, Value, WriteError,
    yjs::{DocTarget, DocumentId},
};

use super::{
    Joined, OpenRefusal, Reply, RoomConn, RoomState, Rooms, ServerAppendError,
    compact::{len_of, load_document, store_refusal},
    room::{Member, Opened, Room},
};
use crate::{
    limits::MAX_FRAME_BYTES,
    server::blocking,
    yjs_wire::{HEADER_BYTES, state_reply_payload},
};

/// The answers of the read rule and of the update rule of the row of `target` for a user.
pub(crate) fn rights(database: &Database, user: &ferrobase_data::User, target: &DocTarget) -> Result<(bool, bool), OpenRefusal> {
    let refusal = |failure: WriteError| match failure {
        WriteError::Busy => OpenRefusal::ServerBusy,
        _ => OpenRefusal::Storage,
    };
    let collection = &target.collection;
    let read = database.check(user, CheckOperation::Read, collection, &record_of(target), None).map_err(refusal)?;
    if !read {
        return Ok((false, false));
    }
    let update = may_update(database, user, target).map_err(refusal)?;
    Ok((true, update))
}

/// The read right and the edit right of the connection `conn` on the document of `target`: the row rules for a user;
/// the claims and the share row for a share connection (spec 14.5); none for a connection with neither.
pub(crate) fn conn_rights(database: &Database, conn: &RoomConn, target: &DocTarget) -> Result<(bool, bool), OpenRefusal> {
    match (&conn.user, &conn.share) {
        (Some(user), _) => rights(database, user, target),
        (None, Some(claims)) => super::share::share_rights(database, claims, target),
        (None, None) => Ok((false, false)),
    }
}

/// The row of `target` as a rule check reads it: its id.
fn record_of(target: &DocTarget) -> Row {
    [("id".to_string(), Value::Text(target.record.as_str().to_string()))].into_iter().collect()
}

/// The answer of the update rule of the row of `target` for `user` now.
pub(crate) fn may_update(database: &Database, user: &ferrobase_data::User, target: &DocTarget) -> Result<bool, WriteError> {
    database.check(user, CheckOperation::Update, &target.collection, &record_of(target), None)
}

/// An open in progress (or a call of server code): the room counts it as an opener until its drop, also when the open
/// is dropped at an await (its connection ended).
pub(crate) struct Opener<'a> {
    rooms: &'a Rooms,
    room: Arc<Room>,
}

impl<'a> Opener<'a> {
    /// The opener of `room`, which [`Rooms::enter`] counted.
    pub(crate) fn new(rooms: &'a Rooms, room: Arc<Room>) -> Opener<'a> {
        Opener { rooms, room }
    }
}

impl Drop for Opener<'_> {
    fn drop(&mut self) {
        self.rooms.end_open(&self.room);
    }
}

/// The count of an open document of a connection, taken back on drop unless the open joined the room: each refusal
/// after [`Rooms::reserve`], and an open that is dropped at an await, give the place back.
struct Reserved<'a> {
    rooms: &'a Rooms,
    conn_id: u64,
    document: &'a DocumentId,
    /// False when the connection had the document open already: the place is not this open's to give back.
    new: bool,
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        if self.new {
            self.rooms.unreserve(self.conn_id, self.document);
        }
    }
}

impl Rooms {
    /// Opens the room of `document` for `conn` (spec 12.3 steps 2 to 4), in this order: the row of the document (one
    /// small read), the user, the read rule of the row (checked again after commits, `access`), the count of the connection; only
    /// then the load of the room when the hub holds none, and the connection joins the room. It gives the `seq` and the
    /// payload of the `state_reply`: the flags (bit 0 when the update rule refuses the user or the connection may not
    /// write), the server's state vector, and the diff of the full state against `client_sv` (spec 11.4); and the awareness
    /// snapshot of the room at the join (spec 12.5). `client_seq` is the client's last sequence; an answer from the log is
    /// not built yet, so the diff is always from the full state.
    ///
    /// # Errors
    /// The [`OpenRefusal`] of the first check that fails, in the order above.
    pub async fn open(&self, conn: &RoomConn, document: &DocumentId, client_sv: &[u8], client_seq: u64) -> Result<Joined, OpenRefusal> {
        // The log answer of spec 11.4 (a `seq` at or above the checkpoint) is not built: the full-state diff is always
        // correct.
        let _ = client_seq;
        // Read before the rules: the join reads them again when a commit came after this (spec 14.1).
        let epoch = self.access_epoch();
        let database = self.database()?;
        let target = {
            let (database, document) = (database.clone(), document.clone());
            blocking(move || database.yjs_target(&document)).await.map_err(|_| OpenRefusal::Storage)?.map_err(|failure| {
                match store_refusal(&failure) {
                    // A share connection opens one document (spec 14.5): any other id is `not_allowed`, also one that no
                    // document has, so that it learns nothing of other ids.
                    OpenRefusal::UnknownDocument if conn.share.is_some() => OpenRefusal::NotAllowed,
                    refusal => refusal,
                }
            })?
        };
        let (readable, writable) = {
            let (database, joiner) = (database.clone(), conn.clone());
            blocking(move || conn_rights(&database, &joiner, &target)).await.unwrap_or(Err(OpenRefusal::Storage))?
        };
        if !readable {
            return Err(OpenRefusal::NotAllowed);
        }
        let mut reserved = Reserved { rooms: self, conn_id: conn.id, document, new: self.reserve(conn.id, document)? };
        let (room, loads) = self.enter(document)?;
        let _opener = Opener::new(self, room.clone());
        if loads {
            self.load_room(database, &room).await;
        } else {
            room.wait_loaded().await;
        }
        if let Err(refusal) = room.opened() {
            self.drop_broken(&room);
            return Err(refusal);
        }
        let read_only = !(writable && conn.may_write);
        let Some(rooms) = self.this().upgrade() else { return Err(OpenRefusal::Storage) };
        let (joined, joiner, client_sv) = (room.clone(), conn.clone(), client_sv.to_vec());
        // The encode of a large document is CPU work: on a blocking thread, under the work lock of the room.
        let reply =
            blocking(move || rooms.join(&joined, joiner, read_only, &client_sv, epoch)).await.unwrap_or(Err(OpenRefusal::Storage))?;
        // The connection is in the room: the count stays with it until it leaves.
        reserved.new = false;
        Ok(reply)
    }

    /// The join of `conn` to `room` under its work lock: the `seq` of the committed state, the encode of the reply (of the
    /// committed state only, ruling 47), and the connection in the room, in one critical section that each commit's
    /// bookkeeping also takes.
    ///
    /// `epoch` is the access epoch that the open read before it read the rules (spec 14.1): when a commit came after it,
    /// the join reads the rules again here, as the recheck of that commit can have run before the connection was in the
    /// room. When one more commit comes during this read, the room is queued for a recheck.
    fn join(&self, room: &Arc<Room>, conn: RoomConn, read_only: bool, client_sv: &[u8], epoch: u64) -> Result<Joined, OpenRefusal> {
        let mut work = room.work();
        #[cfg(feature = "test-support")]
        self.hold_join();
        if matches!(room.state(), RoomState::Broken | RoomState::Parking | RoomState::Loading) {
            return Err(OpenRefusal::Storage);
        }
        let seen = self.access_epoch();
        let read_only = if seen == epoch {
            read_only
        } else {
            // A commit came after the open read the row and the rules: both are read again. A row that went is
            // `unknown_document`.
            let database = self.database()?;
            let target = database.yjs_target(room.document()).map_err(|failure| store_refusal(&failure))?;
            match self.checked_rights(&database, &conn, &target)? {
                (false, _) => return Err(OpenRefusal::NotAllowed),
                (true, writable) => !(writable && conn.may_write),
            }
        };
        // The reply can come from the store: the room must hold all that the reply holds, or it refuses a delete of it.
        self.reload_if_behind(room, &mut work).map_err(|failure| match failure {
            ServerAppendError::Gone => OpenRefusal::UnknownDocument,
            _ => OpenRefusal::Storage,
        })?;
        let opened = room.opened()?;
        // Ruling 47: no connection gets content before its commit. With no batch in progress the room's document is the
        // committed state; else the reply is built on a copy of the committed state from the store, with the room's
        // server id and the apply weight of its parts, and the joiner gets the edits in progress with their commit's
        // broadcast.
        let copy = if work.count() == 0 {
            None
        } else {
            let database = self.database()?;
            #[cfg(feature = "test-support")]
            self.hold_join_copy();
            Some(load_document(&database, room.document(), &self.limits().read_limits, Some(opened.server_id), Some(self.apply_budget()))?)
        };
        // A transaction append can commit between the reload above and the load of the copy.
        if copy.as_ref().is_some_and(|load| load.seq > work.seq) {
            self.rebuild(room, &mut work);
            let _ = room.opened()?;
        }
        let (doc, seq) = match &copy {
            Some(load) => (&load.doc, load.seq),
            None => (&opened.doc, work.seq),
        };
        #[cfg(feature = "test-support")]
        let poisoned = self.take_poisoned_encode();
        #[cfg(not(feature = "test-support"))]
        let poisoned = false;
        let reply = if poisoned {
            Err(ferrobase_yjs::DocError::Poisoned)
        } else {
            doc.state_vector().and_then(|state_vector| {
                let diff = doc.encode_diff(client_sv)?;
                Ok(state_reply_payload(read_only, &state_vector, &diff))
            })
        };
        let payload = match reply {
            Ok(payload) => payload,
            Err(ferrobase_yjs::DocError::InvalidUpdate) => return Err(OpenRefusal::InvalidStateVector),
            // The copy failed, not the room's document.
            Err(_) if copy.is_some() => return Err(OpenRefusal::Storage),
            Err(_) => {
                // A poisoned document is never used again (ruling 27): the next open makes a new room and loads again.
                self.break_room(room);
                return Err(OpenRefusal::Storage);
            }
        };
        drop(copy);
        // Ruling 84: a reply that goes in chunks counts from here, so that no payload that does not fit is kept.
        let len = len_of(&payload);
        let reply = if payload.len() <= self.limits().chunk_bytes {
            Reply::Whole(payload.into())
        } else {
            conn.transfers.charge(len).map_or(Reply::Waits(len), |charge| Reply::Chunked(payload.into(), charge))
        };
        // The snapshot and the entry in the room under the awareness lock (spec 12.5): each awareness update of the room
        // is in the snapshot or goes to the new connection after it, never both and never neither.
        #[cfg(feature = "test-support")]
        self.hold_join_insert();
        let awareness = room.awareness();
        let joined = self.next_join();
        room.lock().conns.insert(
            conn.id,
            Member { conn: conn.clone(), joined, read_only, sticky: false, warned: false, first_diff: true, replied: seq },
        );
        // Ruling 50: the mark comes before the awareness lock goes, so that no awareness relay reaches the new member
        // before the hold of its recheck starts. The hold lock comes after the awareness lock in the lock order. The
        // snapshot is then due when the recheck ends, built then: a joiner that the recheck closes gets none.
        let snapshot = if self.access_epoch() == seen {
            awareness.snapshot_parts(MAX_FRAME_BYTES - HEADER_BYTES)
        } else {
            self.queue_room_recheck(room);
            room.snapshot_due(&conn, joined);
            Vec::new()
        };
        drop(awareness);
        #[cfg(feature = "test-support")]
        self.hold_join_end();
        drop(work);
        Ok(Joined { seq, reply, awareness: snapshot })
    }

    /// The load of a new room, in a task of its own: an open that goes away (its connection ended) does not stop it, so
    /// the opens that wait for it always go on. When all the opens went away during the load, the loaded room is idle.
    pub(crate) async fn load_room(&self, database: Arc<Database>, room: &Arc<Room>) {
        let document = room.document().clone();
        let limits = self.limits().read_limits.clone();
        #[cfg(feature = "test-support")]
        let (fails, gate) = (self.take_failing_load(), self.take_held_load());
        #[cfg(feature = "test-support")]
        let read_gate = self.take_held_loaded();
        #[cfg(not(feature = "test-support"))]
        let fails = false;
        let (loader, rooms) = (room.clone(), self.this());
        let task = ferrobase_spawn::spawn(async move {
            #[cfg(feature = "test-support")]
            if let Some(gate) = gate {
                gate.wait().await;
            }
            let (held, counter) = (loader.clone(), rooms.clone());
            let outcome = if fails {
                Err(OpenRefusal::Storage)
            } else {
                blocking(move || {
                    if let Some(rooms) = counter.upgrade() {
                        rooms.count_load();
                    }
                    let load = load_document(&database, &document, &limits, None, None)?;
                    held.work().take_load(&load);
                    // Ruling 63: a document that opens with an old text is written now.
                    if load.seq > load.text_seq
                        && let Some(rooms) = counter.upgrade()
                    {
                        rooms.queue_stale_text(&document);
                    }
                    Ok(Opened { doc: load.doc, server_id: load.server_id, target: load.target })
                })
                .await
                .unwrap_or(Err(OpenRefusal::Storage))
            };
            #[cfg(feature = "test-support")]
            if let Some(gate) = read_gate {
                gate.wait().await;
            }
            let missed = loader.end_load(outcome);
            if let Some(rooms) = rooms.upgrade() {
                if let Some(appended) = missed {
                    rooms.notice_again(loader.document(), &appended);
                }
                rooms.idle_if_unused(&loader);
            }
        });
        // The task ends the load also when this wait is dropped; a panic of the task leaves the room in `Loading`, so the
        // room is ended here too.
        if task.await.is_err() {
            room.end_load(Err(OpenRefusal::Storage));
        }
    }
}
