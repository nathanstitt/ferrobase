//! The Yjs rooms of a hub (spec 2d sections 11 and 12.3; plan 2d-3 Tasks 9 and 10): one room for each open document,
//! with the connections that opened it and its batches. The table of the rooms is a field of the [`crate::server::Hub`]
//! (ruling 24): no `static` and no cache of the process.
//!
//! - [`Rooms::open`] is the open of a `state_request` (spec 12.3 steps 2 to 4): the room loads, the read rule and the
//!   count of the connection are checked, and the connection joins the room with its `state_reply`.
//! - [`Rooms::leave`] is a `close`, and [`Rooms::leave_all`] the end of a connection. After the last leave a room is
//!   idle, and parks after `yjs.parkAfterMs` on the hub's clock, with a checkpoint when its log has rows. At
//!   `yjs.maxOpenDocuments` an open parks the idle room that was used least recently; with no idle room the open is
//!   `server_busy`. A room with a batch that is not committed does not park.
//! - The write path is in `batch` (the client updates and the rebuild) and `writer` (the Yjs writer task, server
//!   appends and restores, the store notice); compaction and the apply budget are in `compact`.
//! - The binary frames of one connection are in `socket`.
//! - The access recompute after each commit (spec 14.1) is in `access`.
mod access;
mod batch;
mod compact;
pub(crate) mod open;
mod room;
mod server_copy;
pub mod share;
pub(crate) mod socket;
mod text;
mod timers;
mod trigger;
mod writer;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use compact::len_of;
use ferrobase_data::{
    Clock, CollectionName, Database, SystemClock, User,
    yjs::{DocumentId, StoreError},
};
use tokio::sync::{Notify, mpsc};

#[cfg(feature = "test-support")]
pub use access::RecheckFault;
pub(crate) use batch::UpdateAnswer;
pub use room::{Room, RoomState};
pub use server_copy::CopyRestore;
pub use writer::{AppendOptions, ServerAppendError};

use crate::{chunks::ReassemblyBudget, limits::YjsLimits, server::blocking};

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

/// The answer of an open that joined the room: its `state_reply`, and the awareness snapshot that goes after it.
#[derive(Debug)]
pub struct Joined {
    /// The document sequence that the reply covers.
    pub seq: u64,
    /// The payload of the `state_reply`.
    pub(crate) reply: Reply,
    /// The awareness states of the room at the join (spec 12.5), as awareness updates that each fit in one frame. Empty
    /// when the room has no state.
    pub awareness: Vec<Vec<u8>>,
}

/// The payload of a `state_reply`, as the [`ByteBound`] of its connection takes it (ruling 84).
#[derive(Debug)]
pub(crate) enum Reply {
    /// It goes in one frame.
    Whole(Bytes),
    /// It goes in chunks, and the transfer budget counts it.
    Chunked(Bytes, Charge),
    /// It goes in chunks and does not fit in the transfer budget now: its length. The server does not keep it; the open
    /// runs again when the budget has room.
    Waits(u64),
}

/// Closes a connection with `fell_behind` (ruling 44): the hub drops it from its index, as for a commit feed that is
/// full.
#[derive(Clone)]
pub struct Closer(Arc<dyn Fn() + Send + Sync>);

impl Closer {
    /// A closer that runs `close`.
    pub fn new(close: impl Fn() + Send + Sync + 'static) -> Closer {
        Closer(Arc::new(close))
    }
}

impl std::fmt::Debug for Closer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Closer")
    }
}

/// The bytes that one connection holds, and their bound. A connection has two (ruling 85): the frame budget, of the room
/// frames that did not go out (two of `yjs.maxTransferBytes` with their headers, and 1 MiB); and the transfer budget,
/// `yjs.maxStateBytes`, of the payloads of the chunked transfers that the server sends, each until its last `chunk_ack`.
#[derive(Debug)]
pub struct ByteBound {
    used: AtomicU64,
    max: u64,
    /// True when a charge passes with nothing else counted, whatever its size.
    alone_fits: bool,
}

impl ByteBound {
    /// A frame budget of `max` bytes with nothing that waits.
    #[must_use]
    pub fn new(max: u64) -> Arc<ByteBound> {
        Arc::new(ByteBound { used: AtomicU64::new(0), max, alone_fits: false })
    }

    /// A transfer budget of `max` bytes. One transfer larger than it goes when no other one holds bytes: a `state_reply`
    /// can be a little larger than `yjs.maxStateBytes`, and it must not wait with no end.
    #[must_use]
    pub fn of_transfers(max: u64) -> Arc<ByteBound> {
        Arc::new(ByteBound { used: AtomicU64::new(0), max, alone_fits: true })
    }

    /// Counts `len` bytes, until the drop of the charge; `None` when they would pass the bound.
    pub(crate) fn charge(self: &Arc<Self>, len: u64) -> Option<Charge> {
        let counted = self.used.try_update(Ordering::SeqCst, Ordering::SeqCst, |used| self.after(used, len));
        counted.is_ok().then(|| Charge { len, bound: self.clone() })
    }

    /// True when a charge of `len` bytes passes now.
    pub(crate) fn fits(&self, len: u64) -> bool {
        self.after(self.used.load(Ordering::SeqCst), len).is_some()
    }

    /// The count after a charge of `len` bytes on `used`, when it passes.
    fn after(&self, used: u64, len: u64) -> Option<u64> {
        used.checked_add(len).filter(|after| *after <= self.max || (self.alone_fits && used == 0))
    }
}

/// Bytes that count against a [`ByteBound`] until the drop.
#[derive(Debug)]
pub(crate) struct Charge {
    len: u64,
    bound: Arc<ByteBound>,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.bound.used.fetch_sub(self.len, Ordering::SeqCst);
    }
}

/// A frame of a room that waits for one connection: in its queue, in the hold of its room, behind a `state_reply`, or on
/// its way to the socket. Its bytes are shared by the members of the room, and count against the [`ByteBound`] of its
/// connection until the drop.
#[derive(Debug)]
pub struct RoomFrame {
    bytes: Bytes,
    /// Frees the bytes from the frame budget at the drop.
    _charge: Charge,
}

impl RoomFrame {
    /// The encoded frame.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }
}

/// A connection as a room knows it.
#[derive(Debug, Clone)]
pub struct RoomConn {
    /// The id of the connection in the hub.
    pub id: u64,
    /// The user of the connection; `None` for a share connection.
    pub user: Option<User>,
    /// The claims of a share connection (spec 14.5); `None` for a connection of a user. A connection with neither may
    /// read nothing.
    pub share: Option<Arc<share::ShareClaims>>,
    /// False when the scopes of the connection's API token have no `write`: the role is read-only whatever the rule
    /// says.
    pub may_write: bool,
    /// The binary frames that the room sends to the connection: acks, updates, errors and `closed`.
    pub out: mpsc::Sender<RoomFrame>,
    /// The frame budget of the connection.
    pub waiting: Arc<ByteBound>,
    /// The transfer budget of the connection.
    pub transfers: Arc<ByteBound>,
    /// Closes the connection when its queue is full.
    pub closer: Closer,
}

impl RoomConn {
    /// The principal of the connection for its awareness client ids (ruling 52): `user:<id>` for a user, the share row of
    /// a share connection (`share:<collection>/<id>`), else the connection itself. A principal stays in the memory of the
    /// room only; the log names its kind, never the rest.
    pub(crate) fn principal(&self) -> String {
        match (&self.user, &self.share) {
            (Some(user), _) => format!("user:{}", user.id.as_str()),
            (None, Some(claims)) => claims.principal(),
            (None, None) => format!("connection:{}", self.id),
        }
    }

    /// Sends `frame` to the connection. A full queue loses no frame in silence (ruling 44): the connection is closed with
    /// `fell_behind`, and its client syncs again after it connects.
    pub(crate) fn send(&self, frame: Bytes) {
        if let Some(frame) = self.count(frame) {
            self.queue(frame);
        }
    }

    /// Puts a frame that [`RoomConn::count`] counted in the queue of the connection.
    pub(crate) fn queue(&self, frame: RoomFrame) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.out.try_send(frame) {
            self.fell_behind();
        }
    }

    /// Counts `bytes` against the frame budget of the connection. Past the budget it gives `None` and closes the connection
    /// with `fell_behind` (ruling 83).
    pub(crate) fn count(&self, bytes: Bytes) -> Option<RoomFrame> {
        let Some(charge) = self.waiting.charge(len_of(&bytes)) else {
            self.fell_behind();
            return None;
        };
        Some(RoomFrame { bytes, _charge: charge })
    }

    /// Closes the connection with `fell_behind`: the frames of a room for it fill its queue (ruling 44).
    pub(crate) fn fell_behind(&self) {
        tracing::debug!(code = "fell_behind", "a connection did not read the frames of a room");
        (self.closer.0)();
    }
}

/// The rooms of one hub.
pub(crate) struct Table {
    pub(crate) rooms: HashMap<DocumentId, Arc<Room>>,
    /// The documents that each connection has open (`yjs.maxDocumentsPerConnection`).
    pub(crate) open_by: HashMap<u64, HashSet<DocumentId>>,
    /// The number of the next use of a room (the order of the least recently used).
    pub(crate) next_use: u64,
}

/// The test hooks of the rooms.
#[cfg(feature = "test-support")]
#[derive(Default)]
struct Hooks {
    /// The loads that fail before they read (`fail_next_loads`).
    failing_loads: std::sync::atomic::AtomicUsize,
    /// The gate that the next load waits at before it reads (`hold_next_load`).
    held_load: Mutex<Option<LoadGate>>,
    /// The gate that the next load waits at after it read the store (`hold_next_loaded`).
    held_loaded: Mutex<Option<LoadGate>>,
    /// The next encode of a `state_reply` acts as on a poisoned document (`poison_next_encode`).
    poisoned_encode: std::sync::atomic::AtomicBool,
    /// The gate that the next append call of the writer waits at (`hold_next_append`).
    held_append: Mutex<Option<LoadGate>>,
    /// The gate that the writer waits at after its next append call, before the bookkeeping (`hold_next_committed`).
    held_committed: Mutex<Option<LoadGate>>,
    /// The gate that the next apply waits at, with its weight taken (`hold_next_apply`).
    held_apply: Mutex<Option<LoadGate>>,
    /// The gate that the next join of a connection waits at, under the work lock (`hold_next_join`).
    held_join: Mutex<Option<LoadGate>>,
    /// The gate that the next join waits at after its rule check and before the member enters the room
    /// (`hold_next_join_insert`).
    held_join_insert: Mutex<Option<LoadGate>>,
    /// The gate that the next join waits at after the member entered the room and the awareness lock went, under the
    /// work lock (`hold_next_join_end`).
    held_join_end: Mutex<Option<LoadGate>>,
    /// True while the check of new blocks of the server id is off (`skip_blocks_check`).
    skip_blocks: std::sync::atomic::AtomicBool,
    /// The protected roots that the rooms use in place of the schema's (`set_protected_roots`).
    protected: Mutex<Option<Vec<String>>>,
    /// The counts of the loads, the engine decodes, the poisons and the checkpoints.
    loads: std::sync::atomic::AtomicUsize,
    decodes: std::sync::atomic::AtomicUsize,
    poisons: std::sync::atomic::AtomicUsize,
    checkpoints: std::sync::atomic::AtomicUsize,
    /// The text passes that ended.
    text_passes: std::sync::atomic::AtomicUsize,
    /// The trigger passes that ended.
    trigger_passes: std::sync::atomic::AtomicUsize,
    /// The next read of the state for a trigger of a document with no room fails: `true` for a busy store
    /// (`fail_next_trigger_read`).
    trigger_read_fault: Mutex<Option<bool>>,
    /// The gate that the next trigger pass waits at, after its read and before its enqueue (`hold_next_trigger_enqueue`).
    held_trigger_enqueue: Mutex<Option<LoadGate>>,
    /// The gate that the next trigger pass waits at, before its read (`hold_next_trigger_read`).
    held_trigger_read: Mutex<Option<LoadGate>>,
    /// The batches of server code that rooms took into their queues.
    server_batches: std::sync::atomic::AtomicUsize,
    /// The next row write of a text pass is busy (`fail_next_text_write`).
    text_write_busy: std::sync::atomic::AtomicBool,
    /// The next start scan of the old texts is busy (`fail_next_stale_scan`).
    stale_scan_busy: std::sync::atomic::AtomicBool,
    /// The start scans that failed.
    stale_scan_fails: std::sync::atomic::AtomicUsize,
    /// The next load of the appended rows of a room fails (`fail_next_sent_load`).
    sent_load_fails: std::sync::atomic::AtomicBool,
    /// The next load of the appended rows of a room finds no document (`lose_next_sent_load`).
    sent_load_gone: std::sync::atomic::AtomicBool,
    /// The park checkpoints that the writer task started.
    parks_on_writer: std::sync::atomic::AtomicUsize,
    /// The room frames that came to a connection before its `state_reply` went out whole.
    held_frames: std::sync::atomic::AtomicUsize,
    /// The gate that the next park checkpoint waits at after its read (`hold_next_park`).
    held_park: Mutex<Option<LoadGate>>,
    /// The rule checks of the access rechecks.
    checks: std::sync::atomic::AtomicUsize,
    /// The gate that the next entry of the recheck task waits at (`hold_next_recheck`).
    held_recheck: Mutex<Option<LoadGate>>,
    /// The failure of the next recheck of a room (`fail_next_recheck`).
    recheck_fault: Mutex<Option<access::RecheckFault>>,
    /// The gate that the answer of the next open waits at, after the join (`hold_next_open_answer`).
    held_open_answer: Mutex<Option<LoadGate>>,
    /// The opens that a connection answered.
    answered_opens: std::sync::atomic::AtomicUsize,
    /// The most opens of one connection that ran at one time.
    peak_opens: std::sync::atomic::AtomicUsize,
    /// The gate that the next join with a batch in progress waits at before it loads its copy (`hold_next_join_copy`).
    held_join_copy: Mutex<Option<LoadGate>>,
    /// Woken at each change of the state of a room, for `until`.
    changed: Arc<tokio::sync::Notify>,
}

/// The rooms of a hub, its Yjs limits, its database and clock, the reassembly budget of its connections, its apply
/// budget and its Yjs writer task.
pub struct Rooms {
    /// The rooms, for the tasks that they start.
    this: Weak<Rooms>,
    table: Arc<Mutex<Table>>,
    limits: YjsLimits,
    database: OnceLock<Arc<Database>>,
    clock: RwLock<Arc<dyn Clock>>,
    budget: Arc<ReassemblyBudget>,
    /// `yjs.applyBudgetBytes` (ruling 32).
    apply_budget: Arc<compact::ApplyBudget>,
    /// The rooms that have a closed batch, for the writer.
    queue: Mutex<Vec<Weak<Room>>>,
    /// The documents of the store notices, for the writer.
    notices: Mutex<Vec<(DocumentId, Option<u64>)>>,
    /// The documents of the rooms that parked, whose checkpoints the writer writes.
    parks: Mutex<Vec<DocumentId>>,
    /// The running text timers (`text`).
    text_timers: Mutex<timers::Timers>,
    /// The after-append triggers (`trigger`).
    triggers: trigger::Triggers,
    /// The documents whose text the writer writes (spec 17).
    texts: Mutex<Vec<DocumentId>>,
    /// Set by `write_stale_texts`; the writer takes it and queues the documents with an old text.
    stale_texts: AtomicBool,
    /// Wakes the writer.
    wake: Arc<Notify>,
    /// Set once the writer task and the recheck task run.
    writer: OnceLock<()>,
    /// Set by `stop_writer`: the writer task ends, and its end is no fault.
    writer_stopped: AtomicBool,
    /// The commits and the rooms that the recheck task checks (spec 14.1).
    rechecks: access::Queue,
    /// Wakes the recheck task.
    recheck_wake: Arc<Notify>,
    /// The count of the commits that `on_commit` saw: an open that reads it before its rules and again at its join
    /// knows whether a commit came between.
    access_epoch: AtomicU64,
    /// The highest commit sequence whose recheck has ended.
    rechecked_through: AtomicU64,
    /// The number of the last join of a connection: a recheck changes only the member of the join that it checked.
    joins: AtomicU64,
    /// The share collections of the ready share connections (review M8).
    share_collections: Arc<share::ShareCollections>,
    #[cfg(feature = "test-support")]
    hooks: Hooks,
}

/// The lock of a table; a lock that a panic poisoned is taken as it is (nothing in it is left half done).
fn lock_table(table: &Mutex<Table>) -> MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The lock of a list.
fn locked<T>(list: &Mutex<T>) -> MutexGuard<'_, T> {
    list.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The time of `clock` as a length from the Unix epoch (a time before the epoch is 0).
fn time_of(clock: &dyn Clock) -> Duration {
    Duration::from_millis(u64::try_from(clock.now_ms()).unwrap_or(0))
}

impl Drop for Rooms {
    fn drop(&mut self) {
        // The writer task and the recheck task hold the rooms weakly: each wakes, finds them gone, and ends.
        self.wake.notify_one();
        self.recheck_wake.notify_one();
    }
}

impl Rooms {
    /// The rooms of a hub with `limits`, no database yet and the clock of the system.
    #[must_use]
    pub fn new(limits: YjsLimits) -> Arc<Rooms> {
        Arc::new_cyclic(|this| Rooms {
            this: this.clone(),
            table: Arc::new(Mutex::new(Table { rooms: HashMap::new(), open_by: HashMap::new(), next_use: 0 })),
            budget: Arc::new(ReassemblyBudget::new(limits.reassembly_bytes)),
            apply_budget: Arc::new(compact::ApplyBudget::new(limits.apply_budget_bytes)),
            limits,
            database: OnceLock::new(),
            clock: RwLock::new(Arc::new(SystemClock)),
            queue: Mutex::new(Vec::new()),
            notices: Mutex::new(Vec::new()),
            parks: Mutex::new(Vec::new()),
            text_timers: Mutex::default(),
            triggers: trigger::Triggers::default(),
            texts: Mutex::new(Vec::new()),
            stale_texts: AtomicBool::new(false),
            wake: Arc::new(Notify::new()),
            writer: OnceLock::new(),
            writer_stopped: AtomicBool::new(false),
            rechecks: Mutex::new(std::collections::VecDeque::new()),
            recheck_wake: Arc::new(Notify::new()),
            access_epoch: AtomicU64::new(0),
            rechecked_through: AtomicU64::new(0),
            joins: AtomicU64::new(0),
            share_collections: Arc::default(),
            #[cfg(feature = "test-support")]
            hooks: Hooks::default(),
        })
    }

    /// Counts a share connection of the share collection `collection` while the hold lives (review M8): the access
    /// recheck scans the rooms for share members only after a commit that changes a held collection.
    pub(crate) fn hold_share_collection(&self, collection: &CollectionName) -> share::ShareCollectionHold {
        share::ShareCollections::hold(&self.share_collections, collection)
    }

    /// The database of the rooms; set once, by `Hub::attach`.
    pub(crate) fn attach_database(&self, database: Arc<Database>) {
        // The hub takes one database and asserts it; a second call cannot come.
        let _ = self.database.set(database);
    }

    /// Asks the writer for the start-up text pass (ruling 63). Only this call makes the pass run: the writer can run
    /// before it, for a store notice.
    pub(crate) fn write_stale_texts(&self) {
        // With no derived text in the schema, the pass has nothing to read, and the writer waits for its first use.
        if self.database().is_ok_and(|database| text::text_fields(&database.schema()).is_empty()) {
            return;
        }
        self.stale_texts.store(true, Ordering::Release);
        // With no runtime here, the writer starts at the first open and runs the pass then.
        if tokio::runtime::Handle::try_current().is_ok() {
            self.start_writer();
        }
        self.wake.notify_one();
    }

    /// True once after each `write_stale_texts`.
    pub(crate) fn take_stale_texts_wanted(&self) -> bool {
        self.stale_texts.swap(false, Ordering::AcqRel)
    }

    /// The clock of the park time, of the batch windows and of the transfer times; set by `Hub::attach_clock`.
    pub(crate) fn attach_clock(&self, clock: Arc<dyn Clock>) {
        *self.clock.write().unwrap_or_else(PoisonError::into_inner) = clock;
    }

    /// The rooms, weakly: for the tasks that they start.
    pub(crate) fn this(&self) -> Weak<Rooms> {
        self.this.clone()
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

    /// The apply budget of the hub (`yjs.applyBudgetBytes`, ruling 32).
    pub(crate) fn apply_budget(&self) -> &Arc<compact::ApplyBudget> {
        &self.apply_budget
    }

    /// The bytes that the inbound transfers of all connections hold now. A test and diagnostic reading.
    #[must_use]
    pub fn reassembly_used(&self) -> u64 {
        self.budget.used()
    }

    /// The apply weight that the applies hold now. A test and diagnostic reading.
    #[must_use]
    pub fn apply_used(&self) -> u64 {
        self.apply_budget.used()
    }

    /// The room of `document`, when the hub holds one.
    #[must_use]
    pub fn room(&self, document: &DocumentId) -> Option<Arc<Room>> {
        lock_table(&self.table).rooms.get(document).cloned()
    }

    /// The documents of the rooms that the hub holds now.
    fn documents(&self) -> Vec<DocumentId> {
        lock_table(&self.table).rooms.keys().cloned().collect()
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

    /// The connection `conn_id` leaves the room of `document` (a `close`), and the others get the synthetic leave of its
    /// awareness ids. After the last leave the room is idle.
    pub fn leave(&self, conn_id: u64, document: &DocumentId) {
        self.leave_member(conn_id, document, None);
    }

    /// [`Rooms::leave`]; with `joined`, only when the connection is in the room with the join of that number (a recheck
    /// leaves alone a connection that opened the document again since its check). True when it left.
    pub(crate) fn leave_member(&self, conn_id: u64, document: &DocumentId, joined: Option<u64>) -> bool {
        let mut table = lock_table(&self.table);
        let room = table.rooms.get(document).cloned();
        // One inner lock from the check of the join to the remove: a join that replaces the member between them is not
        // removed by the leave of an older check.
        let mut inner = room.as_ref().map(|room| room.lock());
        if let Some(joined) = joined
            && !inner.as_ref().is_some_and(|inner| inner.conns.get(&conn_id).is_some_and(|member| member.joined == joined))
        {
            return false;
        }
        if let Some(open) = table.open_by.get_mut(&conn_id) {
            open.remove(document);
            if open.is_empty() {
                table.open_by.remove(&conn_id);
            }
        }
        let used = self.next_use(&mut table);
        if let Some(inner) = inner.as_mut() {
            inner.conns.remove(&conn_id);
            inner.last_use = used;
        }
        drop(inner);
        drop(table);
        let Some(room) = room else { return true };
        // The synthetic leave (spec 12.5): for each way out (a `close`, the end of the socket with or without a close
        // frame, an access loss), after the connection left the room, so that it gets no frame of its own leave.
        room.leave_awareness(conn_id);
        self.idle_if_unused(&room);
        true
    }

    /// True when the room of `document` has the connection `conn_id`.
    pub(crate) fn is_member(&self, conn_id: u64, document: &DocumentId) -> bool {
        let table = lock_table(&self.table);
        table.rooms.get(document).is_some_and(|room| room.lock().conns.contains_key(&conn_id))
    }

    /// The read-only flag and the stickiness (ruling 48) of the connection `conn_id` in the room of `document`, when the
    /// room has it.
    pub(crate) fn role_of(&self, conn_id: u64, document: &DocumentId) -> Option<(bool, bool)> {
        let room = self.room(document)?;
        let inner = room.lock();
        inner.conns.get(&conn_id).map(|member| (member.read_only, member.sticky))
    }

    /// The number of a new join of a connection.
    pub(crate) fn next_join(&self) -> u64 {
        self.joins.fetch_add(1, std::sync::atomic::Ordering::SeqCst).saturating_add(1)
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

    /// Starts the Yjs writer task and the recheck task once, in the runtime of the first open.
    fn start_writer(&self) {
        self.writer.get_or_init(|| {
            drop(ferrobase_spawn::spawn(writer::run(self.this(), self.wake.clone())));
            drop(ferrobase_spawn::spawn(access::run(self.this(), self.recheck_wake.clone())));
        });
    }

    /// Ends the writer task: for a backend that is given up, at its stop or at a start that failed. No later batch
    /// commits.
    pub fn stop_writer(&self) {
        self.writer_stopped.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    /// True after [`Rooms::stop_writer`].
    pub(crate) fn writer_stopped(&self) -> bool {
        self.writer_stopped.load(Ordering::Acquire)
    }

    /// Takes the room of `document` for an open: the room that the hub holds (`false`), or a new room in `Loading` that
    /// the caller loads (`true`). The room counts the open as an opener until [`Rooms::end_open`].
    ///
    /// At `yjs.maxOpenDocuments` rooms, the idle room that was used least recently and has no batch that is not committed
    /// parks; with no such room the open is [`OpenRefusal::ServerBusy`].
    pub(crate) fn enter(&self, document: &DocumentId) -> Result<(Arc<Room>, bool), OpenRefusal> {
        self.start_writer();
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
                    (matches!(inner.state, RoomState::Idle { .. }) && inner.uncommitted == 0).then(|| (inner.last_use, id.clone()))
                })
                .min();
            let Some((_, parked)) = lru else { return Err(OpenRefusal::ServerBusy) };
            if let Some(room) = table.rooms.remove(&parked) {
                self.park(&room);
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

    /// A room whose document is poisoned (ruling 27), or whose rebuild failed, is never used again: it is `Broken` and
    /// leaves the table, and each connection in it gets `closed` `storage` and no longer counts the document among its
    /// open documents (spec 11.1). A connection whose queue is full is closed with `fell_behind` (ruling 44), so the
    /// `closed` is never lost. The next open makes a new room and loads again.
    pub(crate) fn break_room(&self, room: &Arc<Room>) {
        room.end_load(Err(OpenRefusal::Storage));
        let conns: Vec<RoomConn> = room.lock().conns.drain().map(|(_, member)| member.conn).collect();
        for conn in &conns {
            self.unreserve(conn.id, room.document());
        }
        self.drop_broken(room);
        let Some(document) = crate::yjs_wire::ulid_bytes(room.document()) else { return };
        let refusal = OpenRefusal::Storage;
        let closed = socket::coded(crate::yjs_wire::FrameKind::Close, document, 0, refusal.code(), refusal.message());
        for conn in conns {
            conn.send(closed.clone());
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
    pub(crate) fn idle_if_unused(&self, room: &Arc<Room>) {
        let since = self.now();
        let mut inner = room.lock();
        if inner.state != RoomState::Open || !inner.conns.is_empty() || inner.openers > 0 {
            return;
        }
        inner.state = RoomState::Idle { since };
        if let Some(park) = inner.park.take() {
            park.abort();
        }
        let at_ms = since.saturating_add(self.limits.park_after);
        let at_ms = i64::try_from(at_ms.as_millis()).unwrap_or(i64::MAX);
        let wait = self.clock().sleep_until(at_ms);
        let (rooms, weak) = (self.this(), Arc::downgrade(room));
        let task = ferrobase_spawn::spawn(async move {
            wait.await;
            if let Some(rooms) = rooms.upgrade() {
                rooms.park_if_idle(&weak, since);
                rooms.notify_changed();
            }
        });
        inner.park = Some(task.abort_handle());
        drop(inner);
        self.notify_changed();
    }

    /// The end of the park time of a room that went idle at `since`: the room parks when it is still in the table and idle
    /// since that time (a room that was used again has another state or another time). A room with a batch that is not
    /// committed waits one more park time.
    fn park_if_idle(&self, room: &Weak<Room>, since: Duration) {
        let Some(room) = room.upgrade() else { return };
        let mut table = lock_table(&self.table);
        if !table.rooms.get(room.document()).is_some_and(|held| Arc::ptr_eq(held, &room)) {
            return;
        }
        let mut inner = room.lock();
        if inner.state != (RoomState::Idle { since }) || inner.openers > 0 || !inner.conns.is_empty() {
            return;
        }
        // This task is the park task: its handle goes, and it is not aborted.
        inner.park = None;
        if inner.uncommitted > 0 {
            inner.state = RoomState::Open;
            drop(inner);
            drop(table);
            self.idle_if_unused(&room);
            return;
        }
        drop(inner);
        table.rooms.remove(room.document());
        drop(table);
        self.park(&room);
    }

    /// Parks `room`, which the caller took out of the table: its state is `Parking`, its park task stops, and the Yjs
    /// writer task writes a checkpoint of the committed state when the log has rows (spec 11.1). The checkpoint runs on
    /// the writer task, as each compaction does (spec 11.3, C-1): a room of the same document that opens again commits
    /// and compacts on that task too, so no compaction comes between the read and the write of the park checkpoint.
    /// The memory of the room goes with the last reference.
    fn park(&self, room: &Arc<Room>) {
        {
            let mut inner = room.lock();
            inner.state = RoomState::Parking;
            if let Some(park) = inner.park.take() {
                park.abort();
            }
        }
        locked(&self.parks).push(room.document().clone());
        self.wake.notify_one();
    }

    /// The documents whose park checkpoints the writer writes now.
    fn take_parks(&self) -> Vec<DocumentId> {
        std::mem::take(&mut *locked(&self.parks))
    }

    /// The park checkpoint of `document`, on the writer task.
    async fn park_checkpoint(&self, document: DocumentId) {
        self.count_park_on_writer();
        let Ok(database) = self.database() else { return };
        let (limits, budget, gate) = (self.limits.read_limits.clone(), self.apply_budget.clone(), self.this());
        let written = blocking(move || {
            compact::checkpoint(&database, &document, &limits, true, &budget, || {
                if let Some(rooms) = gate.upgrade() {
                    rooms.hold_park();
                }
            })
        })
        .await;
        match written {
            Ok(Ok(Some(_))) => self.count_checkpoint(),
            Ok(Ok(None)) => {}
            _ => tracing::warn!(code = "storage", "the checkpoint of a park failed; the next park or compaction writes one"),
        }
        self.notify_changed();
    }

    /// Queues `room` for the writer: it has a closed batch.
    pub(crate) fn queue_room(&self, room: &Arc<Room>) {
        locked(&self.queue).push(Arc::downgrade(room));
        self.wake.notify_one();
        self.notify_changed();
    }

    /// The rooms that the writer looks at now.
    fn take_queue(&self) -> Vec<Arc<Room>> {
        std::mem::take(&mut *locked(&self.queue)).iter().filter_map(Weak::upgrade).collect()
    }

    /// Queues the reloads of `documents` for the writer.
    fn push_notices(&self, notices: Vec<(DocumentId, Option<u64>)>) {
        if notices.is_empty() {
            return;
        }
        locked(&self.notices).extend(notices);
        self.wake.notify_one();
    }

    /// Queues again the notice of `appended` that a loading room kept; an empty one is a reload.
    pub(crate) fn notice_again(&self, document: &DocumentId, appended: &[u64]) {
        let mut notices: Vec<_> = appended.iter().map(|seq| (document.clone(), Some(*seq))).collect();
        if notices.is_empty() {
            notices.push((document.clone(), None));
        }
        self.push_notices(notices);
    }

    /// The documents whose rooms the writer reloads now, each one time, with the sequences that row transactions appended.
    fn take_notices(&self) -> Vec<(DocumentId, Vec<u64>)> {
        let mut at = HashMap::new();
        let mut notices: Vec<(DocumentId, Vec<u64>)> = Vec::new();
        for (document, seq) in std::mem::take(&mut *locked(&self.notices)) {
            let index = *at.entry(document.clone()).or_insert_with(|| {
                notices.push((document, Vec::new()));
                notices.len() - 1
            });
            if let Some((_, appended)) = notices.get_mut(index) {
                appended.extend(seq);
            }
        }
        notices
    }

    /// A new id of a version row: a ULID of the time now.
    pub fn new_version_id(&self) -> String {
        let now_ms = u64::try_from(self.clock().now_ms()).unwrap_or(0);
        let mut random = [0u8; 10];
        if getrandom::fill(&mut random).is_err() {
            random[2..].copy_from_slice(&now_ms.to_be_bytes());
        }
        ferrobase_data::new_ulid(now_ms, random)
    }

    /// Wakes the waits of `until`.
    pub(super) fn notify_changed(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.changed.notify_waiters();
    }

    /// The database, or `Storage` before `Hub::attach`.
    pub(crate) fn database(&self) -> Result<Arc<Database>, OpenRefusal> {
        self.database.get().cloned().ok_or(OpenRefusal::Storage)
    }

    /// Counts a load of a room (a test reading).
    fn count_load(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Counts an engine decode of an update (a test reading).
    fn count_decode(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.decodes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Counts a poison of a document (a test reading).
    fn count_poison(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.poisons.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Counts a park checkpoint that the writer task starts (a test reading).
    fn count_park_on_writer(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.parks_on_writer.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify_changed();
    }

    /// Waits at the gate of `hold_next_park`, once, on a blocking thread: the park checkpoint has read the store.
    fn hold_park(&self) {
        #[cfg(feature = "test-support")]
        if let Some(gate) = locked(&self.hooks.held_park).take() {
            tokio::runtime::Handle::current().block_on(gate.wait());
        }
    }

    /// Counts a room frame that waits for the `state_reply` of its connection, or a `closed` that waits for the answer of
    /// an open (a test reading).
    pub(crate) fn count_held(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.held_frames.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify_changed();
    }

    /// Counts an open that a connection answered (a test reading).
    pub(crate) fn count_answered_open(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.answered_opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify_changed();
    }

    /// Records `running`, the opens of one connection that run now (a test reading).
    #[cfg_attr(not(feature = "test-support"), expect(clippy::unused_self))]
    pub(crate) fn count_running_opens(&self, running: usize) {
        #[cfg(feature = "test-support")]
        self.hooks.peak_opens.fetch_max(running, std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        let _ = running;
    }

    /// Counts a text pass that ended (a test reading).
    fn count_text_pass(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.text_passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify_changed();
    }

    /// Counts a trigger pass that ended (a test reading).
    fn count_trigger_pass(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.trigger_passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify_changed();
    }

    /// Counts a batch of server code that a room took into its queue (a test reading).
    pub(crate) fn count_server_batch(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.server_batches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify_changed();
    }

    /// True once after `fail_next_text_write`; false in production.
    fn take_text_write_busy(&self) -> bool {
        #[cfg(feature = "test-support")]
        return self.hooks.text_write_busy.swap(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        false
    }

    /// True once after `fail_next_sent_load`; false in production.
    fn take_sent_load_fail(&self) -> bool {
        #[cfg(feature = "test-support")]
        return self.hooks.sent_load_fails.swap(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        false
    }

    /// True once after `lose_next_sent_load`; false in production.
    fn take_sent_load_gone(&self) -> bool {
        #[cfg(feature = "test-support")]
        return self.hooks.sent_load_gone.swap(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        false
    }

    /// The failure of `fail_next_trigger_read`, once; `None` in production.
    pub(crate) fn take_trigger_read_fault(&self) -> Option<StoreError> {
        #[cfg(feature = "test-support")]
        return locked(&self.hooks.trigger_read_fault)
            .take()
            .map(|busy| if busy { StoreError::Busy } else { StoreError::Storage("a test failure".into()) });
        #[cfg(not(feature = "test-support"))]
        None
    }

    /// True once after `fail_next_stale_scan`.
    pub(crate) fn take_stale_scan_busy(&self) -> bool {
        #[cfg(feature = "test-support")]
        return self.hooks.stale_scan_busy.swap(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        false
    }

    /// Counts a start scan that failed (a test reading).
    pub(crate) fn count_stale_scan_fail(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.stale_scan_fails.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.notify_changed();
    }

    /// Counts a checkpoint of a compaction or a park (a test reading).
    fn count_checkpoint(&self) {
        #[cfg(feature = "test-support")]
        self.hooks.checkpoints.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// True while a test turned off the check of new blocks of the server id (`skip_blocks_check`); false in
    /// production.
    fn skips_blocks_check(&self) -> bool {
        #[cfg(feature = "test-support")]
        return self.hooks.skip_blocks.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(feature = "test-support"))]
        false
    }
}

#[cfg(feature = "test-support")]
impl Rooms {
    /// The next `count` loads fail before they read the store, as a failure of the store does (a test hook).
    pub fn fail_next_loads(&self, count: usize) {
        self.hooks.failing_loads.store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// True once for each load that `fail_next_loads` asked to fail.
    pub(crate) fn take_failing_load(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.hooks.failing_loads.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok()
    }

    /// The next load waits at the gate that this gives, before it reads the store, until [`LoadGate::release`] (a test
    /// hook: an event, not a time).
    pub fn hold_next_load(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_load) = Some(gate.clone());
        gate
    }

    /// The gate of `hold_next_load`, once.
    pub(crate) fn take_held_load(&self) -> Option<LoadGate> {
        locked(&self.hooks.held_load).take()
    }

    /// The next load waits at the gate that this gives after it read the store and before the room is open (a test hook).
    pub fn hold_next_loaded(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_loaded) = Some(gate.clone());
        gate
    }

    /// The gate of `hold_next_loaded`, once.
    pub(crate) fn take_held_loaded(&self) -> Option<LoadGate> {
        locked(&self.hooks.held_loaded).take()
    }

    /// The next append call of the writer waits at the gate that this gives, with its batches taken (a test hook).
    pub fn hold_next_append(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_append) = Some(gate.clone());
        gate
    }

    /// The gate of `hold_next_append`, once.
    fn take_held_append(&self) -> Option<LoadGate> {
        locked(&self.hooks.held_append).take()
    }

    /// The writer waits at the gate that this gives after its next append call ended (the store has the batch, or
    /// refused it) and before the bookkeeping of the batch takes the work lock (a test hook).
    pub fn hold_next_committed(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_committed) = Some(gate.clone());
        gate
    }

    /// The gate of `hold_next_committed`, once.
    fn take_held_committed(&self) -> Option<LoadGate> {
        locked(&self.hooks.held_committed).take()
    }

    /// The next read of the state for a trigger of a document with no room finds the store busy, or else fails (a test
    /// hook).
    pub fn fail_next_trigger_read(&self, busy: bool) {
        *locked(&self.hooks.trigger_read_fault) = Some(busy);
    }

    /// The next trigger pass waits at the gate that this gives, after it read the store and before it enqueues (a test
    /// hook).
    pub fn hold_next_trigger_enqueue(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_trigger_enqueue) = Some(gate.clone());
        gate
    }

    /// The gate of `hold_next_trigger_enqueue`, once.
    pub(crate) fn take_held_trigger_enqueue(&self) -> Option<LoadGate> {
        locked(&self.hooks.held_trigger_enqueue).take()
    }

    /// The next trigger pass waits at the gate that this gives, on its blocking thread, before it reads the store (a test
    /// hook).
    pub fn hold_next_trigger_read(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_trigger_read) = Some(gate.clone());
        gate
    }

    /// The gate of `hold_next_trigger_read`, once.
    pub(crate) fn take_held_trigger_read(&self) -> Option<LoadGate> {
        locked(&self.hooks.held_trigger_read).take()
    }

    /// The next client apply waits at the gate that this gives, with its weight taken and the work lock of its room held,
    /// before the engine decode (a test hook).
    pub fn hold_next_apply(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_apply) = Some(gate.clone());
        gate
    }

    /// Waits at the gate of `hold_next_apply`, once, on a blocking thread.
    fn hold_apply(&self) {
        let gate = locked(&self.hooks.held_apply).take();
        if let Some(gate) = gate {
            tokio::runtime::Handle::current().block_on(gate.wait());
        }
    }

    /// The next join of a connection waits at the gate that this gives, under the work lock of its room, before its
    /// `state_reply` is encoded (a test hook).
    pub fn hold_next_join(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_join) = Some(gate.clone());
        gate
    }

    /// Waits at the gate of `hold_next_join`, once, on a blocking thread.
    pub(crate) fn hold_join(&self) {
        let gate = locked(&self.hooks.held_join).take();
        if let Some(gate) = gate {
            tokio::runtime::Handle::current().block_on(gate.wait());
        }
    }

    /// The next join of a connection waits at the gate that this gives, under the work lock of its room, after its rule
    /// check and its encode and before the member enters the room (a test hook).
    pub fn hold_next_join_insert(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_join_insert) = Some(gate.clone());
        gate
    }

    /// Waits at the gate of `hold_next_join_insert`, once, on a blocking thread.
    pub(crate) fn hold_join_insert(&self) {
        let gate = locked(&self.hooks.held_join_insert).take();
        if let Some(gate) = gate {
            tokio::runtime::Handle::current().block_on(gate.wait());
        }
    }

    /// The next join of a connection waits at the gate that this gives, under the work lock of its room, after the member
    /// entered the room and the awareness lock went (a test hook): an awareness relay of the room can run meanwhile.
    pub fn hold_next_join_end(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_join_end) = Some(gate.clone());
        gate
    }

    /// Waits at the gate of `hold_next_join_end`, once, on a blocking thread.
    pub(crate) fn hold_join_end(&self) {
        let gate = locked(&self.hooks.held_join_end).take();
        if let Some(gate) = gate {
            tokio::runtime::Handle::current().block_on(gate.wait());
        }
    }

    /// The answer of the next open of a connection waits at the gate that this gives, after the join and before the
    /// connection handles the answer (a test hook).
    pub fn hold_next_open_answer(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_open_answer) = Some(gate.clone());
        gate
    }

    /// The most opens of one connection that ran at one time (a test reading).
    #[must_use]
    pub fn peak_opens(&self) -> usize {
        self.hooks.peak_opens.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The opens that connections answered so far (a test reading).
    #[must_use]
    pub fn answered_opens(&self) -> usize {
        self.hooks.answered_opens.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The next join with a batch in progress waits at the gate that this gives, under the work lock of its room, before
    /// it loads its copy of the committed state (a test hook).
    pub fn hold_next_join_copy(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_join_copy) = Some(gate.clone());
        gate
    }

    /// Waits at the gate of `hold_next_join_copy`, once.
    pub(crate) fn hold_join_copy(&self) {
        let gate = locked(&self.hooks.held_join_copy).take();
        if let Some(gate) = gate {
            tokio::runtime::Handle::current().block_on(gate.wait());
        }
    }

    /// Waits at the gate of `hold_next_open_answer`, once.
    pub(crate) async fn hold_open_answer(&self) {
        let gate = locked(&self.hooks.held_open_answer).take();
        if let Some(gate) = gate {
            gate.wait().await;
        }
    }

    /// Turns the check of new blocks of the room's server id off or on (a test hook of W18).
    pub fn skip_blocks_check(&self, skip: bool) {
        self.hooks.skip_blocks.store(skip, std::sync::atomic::Ordering::SeqCst);
    }

    /// The protected roots that the rooms use from now on in place of the schema's (a test hook).
    pub fn set_protected_roots(&self, roots: Vec<String>) {
        *locked(&self.hooks.protected) = Some(roots);
    }

    /// The protected roots of `set_protected_roots`.
    fn protected_override(&self) -> Option<Vec<String>> {
        locked(&self.hooks.protected).clone()
    }

    /// The loads of rooms so far: first loads and rebuilds.
    #[must_use]
    pub fn loads(&self) -> usize {
        self.hooks.loads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The engine decodes of updates so far.
    #[must_use]
    pub fn decodes(&self) -> usize {
        self.hooks.decodes.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The poisons of documents so far.
    #[must_use]
    pub fn poisons(&self) -> usize {
        self.hooks.poisons.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The checkpoints that compactions and parks wrote so far.
    #[must_use]
    pub fn checkpoints(&self) -> usize {
        self.hooks.checkpoints.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The next row write of a text pass is busy, as when no hook runtime is free (a test hook).
    pub fn fail_next_text_write(&self) {
        self.hooks.text_write_busy.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The next load of the appended rows of a room finds that the document is gone (a test hook).
    pub fn lose_next_sent_load(&self) {
        self.hooks.sent_load_gone.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The next load that gets the appended rows of a row transaction for the members of a room fails (a test hook).
    pub fn fail_next_sent_load(&self) {
        self.hooks.sent_load_fails.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The next start scan of the old texts finds the store busy.
    pub fn fail_next_stale_scan(&self) {
        self.hooks.stale_scan_busy.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The start scans that failed so far.
    #[must_use]
    pub fn stale_scan_fails(&self) -> usize {
        self.hooks.stale_scan_fails.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The text passes (spec 17) that ended so far.
    #[must_use]
    pub fn text_passes(&self) -> usize {
        self.hooks.text_passes.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The batches of server code that rooms took into their queues so far.
    #[must_use]
    pub fn server_batches_pushed(&self) -> usize {
        self.hooks.server_batches.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The room frames so far that came to a connection before its `state_reply` went out whole, and the `closed` frames
    /// that came during an open.
    #[must_use]
    pub fn held_frames(&self) -> usize {
        self.hooks.held_frames.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The park checkpoints that the Yjs writer task started so far.
    #[must_use]
    pub fn parks_on_writer(&self) -> usize {
        self.hooks.parks_on_writer.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The next park checkpoint waits at the gate that this gives, after it read the store and before it writes, until
    /// [`LoadGate::release`] (a test hook).
    pub fn hold_next_park(&self) -> LoadGate {
        let gate = LoadGate::new();
        *locked(&self.hooks.held_park) = Some(gate.clone());
        gate
    }

    /// The next encode of a `state_reply` fails as the encode of a poisoned document does (a test hook: an engine panic
    /// cannot be made from a test).
    pub fn poison_next_encode(&self) {
        self.hooks.poisoned_encode.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// True once after `poison_next_encode`.
    pub(crate) fn take_poisoned_encode(&self) -> bool {
        self.hooks.poisoned_encode.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits until `done` is true for the rooms. It is checked again at each change of the state of a room: an event,
    /// not a time.
    ///
    /// # Panics
    ///
    /// When `done` is not true within `HANG_GUARD`, with `what` in the message: a guard against a hang.
    pub async fn until(&self, what: &str, done: impl Fn(&Rooms) -> bool) {
        let wait = async {
            loop {
                let changed = self.hooks.changed.notified();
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

/// A gate that a load, an append call, an apply or a join waits at (a test hook).
#[cfg(feature = "test-support")]
#[derive(Clone, Debug)]
pub struct LoadGate(Arc<(tokio::sync::Semaphore, tokio::sync::watch::Sender<bool>)>);

#[cfg(feature = "test-support")]
impl LoadGate {
    /// A closed gate.
    fn new() -> LoadGate {
        LoadGate(Arc::new((tokio::sync::Semaphore::new(0), tokio::sync::watch::Sender::new(false))))
    }

    /// Lets the waiter go on.
    pub fn release(&self) {
        self.0.0.add_permits(1);
    }

    /// Waits until the waiter has come to the gate (an event, not a time).
    ///
    /// # Panics
    ///
    /// When no waiter comes within `HANG_GUARD`.
    pub async fn reached(&self) {
        let mut arrived = self.0.1.subscribe();
        let wait = arrived.wait_for(|arrived| *arrived);
        if tokio::time::timeout(crate::test_support::HANG_GUARD, wait).await.is_err() {
            panic!("nothing came to the gate within the hang guard");
        }
    }

    /// Waits until the gate is released, or until a handle of the gate drops (a test that failed before its release:
    /// a waiter that waits for good would hold a blocking thread, and the end of the runtime would wait for it).
    pub(crate) async fn wait(&self) {
        self.0.1.send_replace(true);
        // The semaphore is never closed: an error cannot come, and the wait ends with the release.
        let _ = self.0.0.acquire().await;
    }
}

#[cfg(feature = "test-support")]
impl Drop for LoadGate {
    fn drop(&mut self) {
        // A gate is used once: a permit too many after its release lets nothing else through.
        self.0.0.add_permits(1);
    }
}
