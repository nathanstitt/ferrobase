//! The open of a room for a connection (spec 2d section 12.3 steps 2 to 4): the document's row, the read rule, the
//! count of the connection, then the load of the room and the `state_reply`. The checks come before the load: a refused
//! open makes no room and reads no document.
use std::sync::Arc;

use ferrobase_data::{
    CheckOperation, Database, Row, Value, WriteError,
    yjs::{DocTarget, DocumentId, StoreError},
};
use ferrobase_yjs::{ReadLimits, YDoc, server_client_id};

use super::{Idler, OpenRefusal, RoomConn, Rooms, room::Opened};
use crate::{server::blocking, yjs_wire::state_reply_payload};

/// The refusal of a failure of the store: a stop round of the WAL ceiling is `server_busy` (try again), another failure
/// `storage`.
fn store_refusal(failure: &StoreError) -> OpenRefusal {
    match failure {
        StoreError::UnknownDocument(_) => OpenRefusal::UnknownDocument,
        StoreError::Busy => OpenRefusal::ServerBusy,
        _ => OpenRefusal::Storage,
    }
}

/// Reads the document of `document` from the store and builds it, with the server client id of the database id now
/// (ruling 9) and the read limits of the hub (ruling 25). It runs on a blocking thread: the replay is CPU work.
fn load(database: &Database, document: &DocumentId, limits: ReadLimits) -> Result<Opened, OpenRefusal> {
    let loaded = database.yjs_load(document).map_err(|failure| store_refusal(&failure))?;
    let server_id = server_client_id(database.database_id().map_err(|_| OpenRefusal::Storage)?);
    let log: Vec<Vec<u8>> = loaded.log.into_iter().map(|(_, update)| update).collect();
    let doc = YDoc::load_with_limits(server_id, limits, loaded.checkpoint.as_deref(), &log).map_err(|_| OpenRefusal::Storage)?;
    Ok(Opened { doc, seq: loaded.seq, server_id })
}

/// The answers of the read rule and of the update rule of the row of `target` for a user.
fn rights(database: &Database, user: &ferrobase_data::User, target: &DocTarget) -> Result<(bool, bool), OpenRefusal> {
    let refusal = |failure: WriteError| match failure {
        WriteError::Busy => OpenRefusal::ServerBusy,
        _ => OpenRefusal::Storage,
    };
    let record: Row = [("id".to_string(), Value::Text(target.record.as_str().to_string()))].into_iter().collect();
    let collection = &target.collection;
    let read = database.check(user, CheckOperation::Read, collection, &record, None).map_err(refusal)?;
    if !read {
        return Ok((false, false));
    }
    let update = database.check(user, CheckOperation::Update, collection, &record, None).map_err(refusal)?;
    Ok((true, update))
}

/// An open in progress: the room counts it as an opener until its drop, also when the open is dropped at an await (its
/// connection ended).
struct Opener<'a> {
    rooms: &'a Rooms,
    room: &'a Arc<super::Room>,
}

impl Drop for Opener<'_> {
    fn drop(&mut self) {
        self.rooms.end_open(self.room);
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
    /// small read), the user, the read rule of the row (Task 12 adds the recompute), the count of the connection; only
    /// then the load of the room when the hub holds none, and the connection joins the room. It gives the `seq` and the
    /// payload of the `state_reply`: the flags (bit 0 when the update rule refuses the user or the connection may not
    /// write), the server's state vector, and the diff of the full state against `client_sv` (spec 11.4). `client_seq` is
    /// the client's last sequence; an answer from the log is not built yet, so the diff is always from the full state.
    ///
    /// # Errors
    /// The [`OpenRefusal`] of the first check that fails, in the order above.
    pub async fn open(
        &self,
        conn: &RoomConn,
        document: &DocumentId,
        client_sv: &[u8],
        client_seq: u64,
    ) -> Result<(u64, Vec<u8>), OpenRefusal> {
        // The log answer of spec 11.4 (a `seq` at or above the checkpoint) is not built: the full-state diff is always
        // correct.
        let _ = client_seq;
        let database = self.database()?;
        let target = {
            let (database, document) = (database.clone(), document.clone());
            blocking(move || database.yjs_target(&document))
                .await
                .map_err(|_| OpenRefusal::Storage)?
                .map_err(|failure| store_refusal(&failure))?
        };
        // Share connections are Task 13: a connection with no user opens nothing until then.
        let user = conn.user.clone().ok_or(OpenRefusal::NotAllowed)?;
        let (readable, writable) = {
            let database = database.clone();
            blocking(move || rights(&database, &user, &target)).await.unwrap_or(Err(OpenRefusal::Storage))?
        };
        if !readable {
            return Err(OpenRefusal::NotAllowed);
        }
        let mut reserved = Reserved { rooms: self, conn_id: conn.id, document, new: self.reserve(conn.id, document)? };
        let (room, loads) = self.enter(document)?;
        let _opener = Opener { rooms: self, room: &room };
        if loads {
            self.load_room(database, &room).await;
        } else {
            room.wait_loaded().await;
        }
        let opened = match room.opened() {
            Ok(opened) => opened,
            Err(refusal) => {
                self.drop_broken(&room);
                return Err(refusal);
            }
        };
        let read_only = !(writable && conn.may_write);
        let client_sv = client_sv.to_vec();
        let encoded = opened.clone();
        #[cfg(feature = "test-support")]
        let poisoned = self.take_poisoned_encode();
        #[cfg(not(feature = "test-support"))]
        let poisoned = false;
        // The encode of a large document is CPU work: on a blocking thread, with no lock of the room held.
        let reply = blocking(move || {
            if poisoned {
                return Err(ferrobase_yjs::DocError::Poisoned);
            }
            let state_vector = encoded.doc.state_vector()?;
            let diff = encoded.doc.encode_diff(&client_sv)?;
            Ok(state_reply_payload(read_only, &state_vector, &diff))
        })
        .await
        .unwrap_or(Err(ferrobase_yjs::DocError::Poisoned));
        let payload = match reply {
            Ok(payload) => payload,
            Err(ferrobase_yjs::DocError::InvalidUpdate) => return Err(OpenRefusal::InvalidStateVector),
            Err(_) => {
                // A poisoned document is never used again (ruling 27): the next open makes a new room and loads again.
                self.break_room(&room);
                return Err(OpenRefusal::Storage);
            }
        };
        room.lock().conns.insert(conn.id, conn.clone());
        // The connection is in the room: the count stays with it until it leaves.
        reserved.new = false;
        Ok((opened.seq, payload))
    }

    /// The load of a new room, in a task of its own: an open that goes away (its connection ended) does not stop it, so
    /// the opens that wait for it always go on. When all the opens went away during the load, the loaded room is idle.
    async fn load_room(&self, database: Arc<Database>, room: &Arc<super::Room>) {
        let document = room.document().clone();
        let limits = self.limits().read_limits.clone();
        #[cfg(feature = "test-support")]
        let (fails, gate) = (self.take_failing_load(), self.take_held_load());
        #[cfg(not(feature = "test-support"))]
        let fails = false;
        let (loader, idler): (_, Idler) = (room.clone(), self.idler());
        let task = ferrobase_spawn::spawn(async move {
            #[cfg(feature = "test-support")]
            if let Some(gate) = gate {
                gate.wait().await;
            }
            let outcome = if fails {
                Err(OpenRefusal::Storage)
            } else {
                blocking(move || load(&database, &document, limits)).await.unwrap_or(Err(OpenRefusal::Storage))
            };
            loader.end_load(outcome);
            idler.idle_if_unused(&loader);
        });
        // The task ends the load also when this wait is dropped; a panic of the task leaves the room in `Loading`, so the
        // room is ended here too.
        if task.await.is_err() {
            room.end_load(Err(OpenRefusal::Storage));
        }
    }
}
