//! The Yjs rooms of a hub (spec 2d sections 11 and 12.3; plan 2d-3 Task 9): one room for each open document, with the
//! connections that opened it. The table of the rooms is a field of the [`crate::server::Hub`] (ruling 24): no `static`
//! and no cache of the process.
//!
//! - [`Rooms::open`] is the open of a `state_request` (spec 12.3 steps 2 to 4): the room loads, the read rule and the
//!   count of the connection are checked, and the connection joins the room with its `state_reply`.
//! - [`Rooms::leave`] is a `close`, and [`Rooms::leave_all`] the end of a connection. After the last leave a room is
//!   idle, and parks after `yjs.parkAfterMs` on the hub's clock. At `yjs.maxOpenDocuments` an open parks the idle room
//!   that was used least recently; with no idle room the open is `server_busy`.
//! - The binary frames of one connection are in [`socket`].
mod open;
mod room;
pub(crate) mod socket;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak},
    time::Duration,
};

use ferrobase_data::{Clock, Database, SystemClock, User, yjs::DocumentId};
use tokio::sync::mpsc;

pub use room::{Room, RoomState};

use crate::{chunks::ReassemblyBudget, limits::YjsLimits};

/// Why an open is refused. Each is a binary `closed` frame with its code (spec 12.2, 24).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenRefusal {
    /// No `_yjs_documents` row has the id.
    UnknownDocument,
    /// The read rule of the row refuses the user, or the connection may not read.
    NotAllowed,
    /// The connection has `yjs.maxDocumentsPerConnection` documents open.
    TooManyDocuments,
    /// The hub holds `yjs.maxOpenDocuments` rooms and none is idle.
    ServerBusy,
    /// The load or a check failed in the store.
    Storage,
    /// The state vector of the `state_request` does not decode.
    InvalidStateVector,
}

impl OpenRefusal {
    /// The code of the `closed` frame.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            OpenRefusal::UnknownDocument => "unknown_document",
            OpenRefusal::NotAllowed => "not_allowed",
            OpenRefusal::TooManyDocuments => "too_many_documents",
            OpenRefusal::ServerBusy => "server_busy",
            OpenRefusal::Storage => "storage",
            OpenRefusal::InvalidStateVector => "invalid_message",
        }
    }

    /// The message of the `closed` frame. It names no document content.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            OpenRefusal::UnknownDocument => "no document has this id",
            OpenRefusal::NotAllowed => "the connection may not read this document",
            OpenRefusal::TooManyDocuments => "the connection has the most documents open that the server allows",
            OpenRefusal::ServerBusy => "the server holds the most documents that it allows; try again later",
            OpenRefusal::Storage => "the server could not read the document; try again",
            OpenRefusal::InvalidStateVector => "the state vector of the state request does not decode",
        }
    }
}

/// A connection as a room knows it.
#[derive(Debug, Clone)]
pub struct RoomConn {
    /// The id of the connection in the hub.
    pub id: u64,
    /// The user of the connection. `None` (a share connection, Task 13) is refused until Task 13.
    pub user: Option<User>,
    /// False when the scopes of the connection's API token have no `write`: the role is read-only whatever the rule
    /// says.
    pub may_write: bool,
    /// The binary frames that the room sends to the connection (Task 10: the updates of the room).
    pub out: mpsc::Sender<Vec<u8>>,
}

/// The rooms of one hub.
pub(crate) struct Table {
    pub(crate) rooms: HashMap<DocumentId, Arc<Room>>,
    /// The documents that each connection has open (`yjs.maxDocumentsPerConnection`).
    pub(crate) open_by: HashMap<u64, HashSet<DocumentId>>,
    /// The number of the next use of a room (the order of the least recently used).
    pub(crate) next_use: u64,
}

/// The rooms of a hub, its Yjs limits, its database and clock, and the reassembly budget of its connections.
pub struct Rooms {
    table: Arc<Mutex<Table>>,
    limits: YjsLimits,
    database: OnceLock<Arc<Database>>,
    clock: RwLock<Arc<dyn Clock>>,
    budget: Arc<ReassemblyBudget>,
    /// The loads that fail before they read (a test hook: `fail_next_loads`).
    #[cfg(feature = "test-support")]
    failing_loads: std::sync::atomic::AtomicUsize,
    /// The gate that the next load waits at before it reads (a test hook: `hold_next_load`).
    #[cfg(feature = "test-support")]
    held_load: Mutex<Option<LoadGate>>,
    /// The next encode of a `state_reply` acts as on a poisoned document (a test hook: `poison_next_encode`).
    #[cfg(feature = "test-support")]
    poisoned_encode: std::sync::atomic::AtomicBool,
    /// Woken at each change of the state of a room, for `until`.
    #[cfg(feature = "test-support")]
    changed: Arc<tokio::sync::Notify>,
}

/// The lock of a table; a lock that a panic poisoned is taken as it is (nothing in it is left half done).
fn lock_table(table: &Mutex<Table>) -> MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The time of `clock` as a length from the Unix epoch (a time before the epoch is 0).
fn time_of(clock: &dyn Clock) -> Duration {
    Duration::from_millis(u64::try_from(clock.now_ms()).unwrap_or(0))
}

impl Rooms {
    /// The rooms of a hub with `limits`, no database yet and the clock of the system.
    #[must_use]
    pub fn new(limits: YjsLimits) -> Rooms {
        Rooms {
            table: Arc::new(Mutex::new(Table { rooms: HashMap::new(), open_by: HashMap::new(), next_use: 0 })),
            budget: Arc::new(ReassemblyBudget::new(limits.reassembly_bytes)),
            limits,
            database: OnceLock::new(),
            clock: RwLock::new(Arc::new(SystemClock)),
            #[cfg(feature = "test-support")]
            failing_loads: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "test-support")]
            held_load: Mutex::new(None),
            #[cfg(feature = "test-support")]
            poisoned_encode: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            changed: Arc::default(),
        }
    }

    /// The database of the rooms; set once, by `Hub::attach`.
    pub(crate) fn attach_database(&self, database: Arc<Database>) {
        // The hub takes one database and asserts it; a second call cannot come.
        let _ = self.database.set(database);
    }

    /// The clock of the park time and of the transfer times; set by `Hub::attach_clock`.
    pub(crate) fn attach_clock(&self, clock: Arc<dyn Clock>) {
        *self.clock.write().unwrap_or_else(PoisonError::into_inner) = clock;
    }

    /// The clock of the rooms.
    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        self.clock.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The time of the clock of the rooms.
    pub(crate) fn now(&self) -> Duration {
        time_of(self.clock().as_ref())
    }

    /// The Yjs limits.
    pub(crate) fn limits(&self) -> &YjsLimits {
        &self.limits
    }

    /// The reassembly budget of the hub (`yjs.reassemblyBytes`), which the transfers of all connections share.
    pub(crate) fn budget(&self) -> &Arc<ReassemblyBudget> {
        &self.budget
    }

    /// The bytes that the inbound transfers of all connections hold now. A test and diagnostic reading.
    #[must_use]
    pub fn reassembly_used(&self) -> u64 {
        self.budget.used()
    }

    /// The room of `document`, when the hub holds one.
    #[must_use]
    pub fn room(&self, document: &DocumentId) -> Option<Arc<Room>> {
        lock_table(&self.table).rooms.get(document).cloned()
    }

    /// The state of the room of `document`, or `None` when the hub holds no room for it (never opened, or parked).
    #[must_use]
    pub fn state(&self, document: &DocumentId) -> Option<RoomState> {
        self.room(document).map(|room| room.state())
    }

    /// The server client id of the room of `document` (`Room::server_id`), or `None` when no loaded room holds it.
    #[must_use]
    pub fn server_id(&self, document: &DocumentId) -> Option<u64> {
        self.room(document).and_then(|room| room.server_id())
    }

    /// The rooms that the hub holds now.
    #[must_use]
    pub fn count(&self) -> usize {
        lock_table(&self.table).rooms.len()
    }

    /// The connection `conn_id` leaves the room of `document` (a `close`). After the last leave the room is idle.
    pub fn leave(&self, conn_id: u64, document: &DocumentId) {
        let mut table = lock_table(&self.table);
        if let Some(open) = table.open_by.get_mut(&conn_id) {
            open.remove(document);
            if open.is_empty() {
                table.open_by.remove(&conn_id);
            }
        }
        let Some(room) = table.rooms.get(document).cloned() else { return };
        let used = self.next_use(&mut table);
        let mut inner = room.lock();
        inner.conns.remove(&conn_id);
        inner.last_use = used;
        drop(inner);
        self.idle_if_unused(&room);
    }

    /// The connection `conn_id` leaves each room that it has open: the end of the connection.
    pub fn leave_all(&self, conn_id: u64) {
        let documents = lock_table(&self.table).open_by.remove(&conn_id).unwrap_or_default();
        for document in documents {
            self.leave(conn_id, &document);
        }
    }

    /// The number of a use of a room.
    fn next_use(&self, table: &mut Table) -> u64 {
        table.next_use = table.next_use.saturating_add(1);
        table.next_use
    }

    /// Takes the room of `document` for an open: the room that the hub holds (`false`), or a new room in `Loading` that
    /// the caller loads (`true`). The room counts the open as an opener until [`Rooms::end_open`].
    ///
    /// At `yjs.maxOpenDocuments` rooms, the idle room that was used least recently parks; with no idle room the open is
    /// [`OpenRefusal::ServerBusy`].
    pub(crate) fn enter(&self, document: &DocumentId) -> Result<(Arc<Room>, bool), OpenRefusal> {
        let mut table = lock_table(&self.table);
        let used = self.next_use(&mut table);
        // A room whose load failed is never used again: this open makes a new room and loads again (its waiters drop the
        // old one too, `drop_broken`).
        if table.rooms.get(document).is_some_and(|room| room.state() == RoomState::Broken) {
            table.rooms.remove(document);
        }
        if let Some(room) = table.rooms.get(document).cloned() {
            let mut inner = room.lock();
            inner.openers = inner.openers.saturating_add(1);
            inner.last_use = used;
            if let Some(park) = inner.park.take() {
                park.abort();
            }
            if matches!(inner.state, RoomState::Idle { .. }) {
                inner.state = RoomState::Open;
            }
            drop(inner);
            self.notify_changed();
            return Ok((room, false));
        }
        if table.rooms.len() >= self.limits.max_open_documents {
            let lru = table
                .rooms
                .iter()
                .filter_map(|(id, room)| {
                    let inner = room.lock();
                    matches!(inner.state, RoomState::Idle { .. }).then(|| (inner.last_use, id.clone()))
                })
                .min();
            let Some((_, parked)) = lru else { return Err(OpenRefusal::ServerBusy) };
            if let Some(room) = table.rooms.remove(&parked) {
                park(&room);
            }
        }
        let room = Arc::new(Room::loading(document.clone(), used));
        table.rooms.insert(document.clone(), room.clone());
        drop(table);
        self.notify_changed();
        Ok((room, true))
    }

    /// The end of an open of `room`: it no longer counts as an opener.
    pub(crate) fn end_open(&self, room: &Arc<Room>) {
        {
            let mut inner = room.lock();
            inner.openers = inner.openers.saturating_sub(1);
        }
        self.idle_if_unused(room);
        self.notify_changed();
    }

    /// A room whose load failed leaves the table, so that the next open makes a new room and loads again.
    pub(crate) fn drop_broken(&self, room: &Arc<Room>) {
        let mut table = lock_table(&self.table);
        if table.rooms.get(room.document()).is_some_and(|held| Arc::ptr_eq(held, room)) {
            table.rooms.remove(room.document());
        }
        drop(table);
        self.notify_changed();
    }

    /// A room whose document is poisoned (ruling 27) is never used again: it is `Broken` and leaves the table, and each
    /// connection in it gets `closed` `storage` and no longer counts the document among its open documents (spec 11.1).
    /// The next open makes a new room and loads again.
    pub(crate) fn break_room(&self, room: &Arc<Room>) {
        room.end_load(Err(OpenRefusal::Storage));
        let conns: Vec<RoomConn> = room.lock().conns.drain().map(|(_, conn)| conn).collect();
        for conn in &conns {
            self.unreserve(conn.id, room.document());
        }
        self.drop_broken(room);
        let Some(document) = crate::yjs_wire::ulid_bytes(room.document()) else { return };
        let refusal = OpenRefusal::Storage;
        let closed = socket::coded(crate::yjs_wire::FrameKind::Close, document, 0, refusal.code(), refusal.message());
        for conn in conns {
            // A full queue of the connection loses this frame (the queue holds `commitBuffer` frames, and a client that
            // reads none of them is a slow client); the room no longer holds the connection either way.
            let _ = conn.out.try_send(closed.clone());
        }
    }

    /// Counts `document` among the open documents of `conn_id`: `true` when it is new, `false` when the connection had it
    /// open already.
    ///
    /// # Errors
    /// [`OpenRefusal::TooManyDocuments`] when the connection has `yjs.maxDocumentsPerConnection` documents open.
    pub(crate) fn reserve(&self, conn_id: u64, document: &DocumentId) -> Result<bool, OpenRefusal> {
        let mut table = lock_table(&self.table);
        let open = table.open_by.entry(conn_id).or_default();
        if open.contains(document) {
            return Ok(false);
        }
        if open.len() >= self.limits.max_documents_per_connection {
            if open.is_empty() {
                table.open_by.remove(&conn_id);
            }
            return Err(OpenRefusal::TooManyDocuments);
        }
        open.insert(document.clone());
        Ok(true)
    }

    /// Takes back a [`Rooms::reserve`] of an open that failed after it.
    pub(crate) fn unreserve(&self, conn_id: u64, document: &DocumentId) {
        let mut table = lock_table(&self.table);
        if let Some(open) = table.open_by.get_mut(&conn_id) {
            open.remove(document);
            if open.is_empty() {
                table.open_by.remove(&conn_id);
            }
        }
    }

    /// A loaded room with no connection and no open in progress becomes idle, and its park task starts.
    fn idle_if_unused(&self, room: &Arc<Room>) {
        self.idler().idle_if_unused(room);
    }

    /// What a task needs to make a room idle without the rooms: the load task, whose opens can all go away while it
    /// runs.
    pub(crate) fn idler(&self) -> Idler {
        Idler {
            table: Arc::downgrade(&self.table),
            clock: self.clock(),
            park_after: self.limits.park_after,
            #[cfg(feature = "test-support")]
            changed: self.changed.clone(),
        }
    }

    /// Wakes the waits of `until`.
    fn notify_changed(&self) {
        #[cfg(feature = "test-support")]
        self.changed.notify_waiters();
    }

    /// The database, or `Storage` before `Hub::attach`.
    pub(crate) fn database(&self) -> Result<Arc<Database>, OpenRefusal> {
        self.database.get().cloned().ok_or(OpenRefusal::Storage)
    }

    /// The next `count` loads fail before they read the store, as a failure of the store does (a test hook).
    #[cfg(feature = "test-support")]
    pub fn fail_next_loads(&self, count: usize) {
        self.failing_loads.store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// True once for each load that `fail_next_loads` asked to fail.
    #[cfg(feature = "test-support")]
    pub(crate) fn take_failing_load(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.failing_loads.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok()
    }

    /// The next load waits at the gate that this gives, before it reads the store, until [`LoadGate::release`] (a test
    /// hook: an event, not a time).
    #[cfg(feature = "test-support")]
    pub fn hold_next_load(&self) -> LoadGate {
        let gate = LoadGate(Arc::new(tokio::sync::Semaphore::new(0)));
        *self.held_load.lock().unwrap_or_else(PoisonError::into_inner) = Some(gate.clone());
        gate
    }

    /// The next encode of a `state_reply` fails as the encode of a poisoned document does (a test hook: an engine panic
    /// cannot be made from a test).
    #[cfg(feature = "test-support")]
    pub fn poison_next_encode(&self) {
        self.poisoned_encode.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// True once after `poison_next_encode`.
    #[cfg(feature = "test-support")]
    pub(crate) fn take_poisoned_encode(&self) -> bool {
        self.poisoned_encode.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// The gate of `hold_next_load`, once.
    #[cfg(feature = "test-support")]
    pub(crate) fn take_held_load(&self) -> Option<LoadGate> {
        self.held_load.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Waits until `done` is true for the rooms. It is checked again at each change of the state of a room: an event,
    /// not a time.
    ///
    /// # Panics
    ///
    /// When `done` is not true within `HANG_GUARD`, with `what` in the message: a guard against a hang.
    #[cfg(feature = "test-support")]
    pub async fn until(&self, what: &str, done: impl Fn(&Rooms) -> bool) {
        let wait = async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                // Registered before the check: a change between the check and the wait is not lost.
                changed.as_mut().enable();
                if done(self) {
                    return;
                }
                changed.await;
            }
        };
        if tokio::time::timeout(crate::test_support::HANG_GUARD, wait).await.is_err() {
            panic!("`{what}` did not happen within the hang guard");
        }
    }
}

/// A gate that a load waits at (a test hook of [`Rooms::hold_next_load`]).
#[cfg(feature = "test-support")]
#[derive(Clone, Debug)]
pub struct LoadGate(Arc<tokio::sync::Semaphore>);

#[cfg(feature = "test-support")]
impl LoadGate {
    /// Lets the load go on.
    pub fn release(&self) {
        self.0.add_permits(1);
    }

    /// Waits until the gate is released.
    pub(crate) async fn wait(&self) {
        // The semaphore is never closed: an error cannot come, and the wait ends with the release.
        let _ = self.0.acquire().await;
    }
}

/// The parts of [`Rooms`] that make a room idle and start its park task.
pub(crate) struct Idler {
    table: Weak<Mutex<Table>>,
    clock: Arc<dyn Clock>,
    park_after: Duration,
    #[cfg(feature = "test-support")]
    changed: Arc<tokio::sync::Notify>,
}

impl Idler {
    /// A loaded room with no connection and no open in progress becomes idle, and its park task starts.
    pub(crate) fn idle_if_unused(&self, room: &Arc<Room>) {
        let since = time_of(self.clock.as_ref());
        let mut inner = room.lock();
        if inner.state != RoomState::Open || !inner.conns.is_empty() || inner.openers > 0 {
            return;
        }
        inner.state = RoomState::Idle { since };
        if let Some(park) = inner.park.take() {
            park.abort();
        }
        let at_ms = since.saturating_add(self.park_after);
        let at_ms = i64::try_from(at_ms.as_millis()).unwrap_or(i64::MAX);
        let wait = self.clock.sleep_until(at_ms);
        let (table, weak) = (self.table.clone(), Arc::downgrade(room));
        #[cfg(feature = "test-support")]
        let changed = self.changed.clone();
        let task = ferrobase_spawn::spawn(async move {
            wait.await;
            park_if_idle(&table, &weak, since);
            #[cfg(feature = "test-support")]
            changed.notify_waiters();
        });
        inner.park = Some(task.abort_handle());
        drop(inner);
        #[cfg(feature = "test-support")]
        self.changed.notify_waiters();
    }
}

/// Parks `room`: its state is `Parking` and its park task stops; the caller took it out of the table. Task 10 writes
/// the checkpoint first.
fn park(room: &Room) {
    let mut inner = room.lock();
    inner.state = RoomState::Parking;
    if let Some(park) = inner.park.take() {
        park.abort();
    }
}

/// The end of the park time of a room that went idle at `since`: the room parks when it is still in the table and idle
/// since that time (a room that was used again has another state or another time).
fn park_if_idle(table: &Weak<Mutex<Table>>, room: &Weak<Room>, since: Duration) {
    let (Some(table), Some(room)) = (table.upgrade(), room.upgrade()) else { return };
    let mut table = lock_table(&table);
    if !table.rooms.get(room.document()).is_some_and(|held| Arc::ptr_eq(held, &room)) {
        return;
    }
    let mut inner = room.lock();
    if inner.state != (RoomState::Idle { since }) || inner.openers > 0 || !inner.conns.is_empty() {
        return;
    }
    inner.state = RoomState::Parking;
    // This task is the park task: its handle goes, and it is not aborted.
    inner.park = None;
    drop(inner);
    table.rooms.remove(room.document());
}
