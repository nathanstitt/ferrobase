//! The batches of a room and the client path of the write (spec 2d section 11.2; plan 2d-3 Task 10): the checks of a
//! client update, its apply to the room's document in memory, the batch that it joins, and the rebuild of the document
//! after a refusal.
//!
//! - Each check comes before the apply in this order: the read-only role, the size (`update_too_large`), the raw scan
//!   (a client id of 2^53 or more), the apply weight of the hub's budget (`server_busy`, ruling 32), then under the work
//!   lock the new blocks and the new deletes of the room's server id (ruling 9). Then the apply with its changed roots
//!   (`apply_with_roots`): an apply error poisons the document (ruling 27), pending content and a protected root refuse
//!   the update, and a full state over `yjs.maxStateBytes` is `document_too_large`. After each refusal that follows the
//!   apply, the room rebuilds.
//! - A rebuild drops the document, loads it again from the store and applies again each update of a batch that is not
//!   committed, each checked again by its kind (Task 7 fix round 6, I-3). An update that its rebuild refuses leaves its
//!   batch: `storage` when it is pending only because content of a dropped batch is gone (a sync clears it), and the
//!   code of a first apply for a lasting refusal (ruling 37).
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use bytes::Bytes;
use ferrobase_data::{
    FieldType, User,
    yjs::{BatchSource, DocumentId, VersionWrite},
};
use ferrobase_yjs::{
    ServerEdit, YDoc, apply_with_roots, check_dependencies, has_new_blocks_of, has_new_deletes_of, state_vector_of, touches_protected,
};
use tokio::sync::oneshot;

use super::{
    OpenRefusal, Rooms,
    compact::{Load, len_of, load_document, weight_of},
    room::{Opened, Room},
    share::ShareClaims,
    writer::ServerAppendError,
};
use crate::yjs_wire::{FrameKind, YjsFrame, encode_frame, ulid_bytes};

/// The answer of a server append or a restore.
pub(crate) type Reply = Option<oneshot::Sender<Result<u64, ServerAppendError>>>;

/// Who sent one update of a batch.
pub(crate) enum From {
    /// A connection: its id, the number of its join, the client counter of the update, and who sent it. The answers go
    /// only to the member of that join: a connection that opened the document again gets none for an update of its old
    /// join.
    Client { conn: u64, joined: u64, counter: u64, who: Sender },
    /// Server code (`yjs.apply`).
    Server(Reply),
    /// A restore of the room, with its edit.
    Restore(ServerEdit, Reply),
}

/// Who sent a client update: a user (the store checks the update rule) or a share connection (the store checks the share
/// row, the document and the role of its credential; spec 14.5). A batch of clients holds updates of one kind of sender
/// only: users, or one share row (`Rooms::join_batch`).
#[derive(Debug, Clone)]
pub(crate) enum Sender {
    /// A user.
    User(User),
    /// A share connection, with the claims of its credential.
    Share(Arc<ShareClaims>),
}

impl Sender {
    /// The key of the store source of the sender: equal for two senders whose updates may share one batch (users; one
    /// share row with one document and role).
    fn source_key(&self) -> Option<(&ferrobase_data::CollectionName, &ferrobase_data::RowId, &ferrobase_data::yjs::DocTarget, bool)> {
        match self {
            Sender::User(_) => None,
            Sender::Share(claims) => Some((&claims.share.0, &claims.share.1, &claims.document, claims.edit)),
        }
    }
}

/// The store source key of an update of a batch (`Sender::source_key`); `None` for users and for server code.
fn source_key(from: &From) -> Option<(&ferrobase_data::CollectionName, &ferrobase_data::RowId, &ferrobase_data::yjs::DocTarget, bool)> {
    if let From::Client { who, .. } = from { who.source_key() } else { None }
}

/// One update of a batch, applied to the room's document already.
pub(crate) struct Entry {
    /// The update (lib0 v1).
    pub(crate) update: Vec<u8>,
    /// Its sender.
    pub(crate) from: From,
}

/// What a batch of server code gives the store.
pub(crate) struct ServerPart {
    pub(crate) source: BatchSource,
    pub(crate) expect_seq: Option<u64>,
    pub(crate) version: Option<VersionWrite>,
    /// The database id of the build of a restore: the store refuses the batch when it is another one.
    pub(crate) database_id: Option<u64>,
}

/// One batch of a room: its updates, in the order of their apply.
pub(crate) struct Batch {
    pub(crate) id: u64,
    pub(crate) entries: Vec<Entry>,
    pub(crate) bytes: usize,
    /// `Some` for the own batch of a server append or a restore; `None` for a batch of clients.
    pub(crate) server: Option<ServerPart>,
}

impl Batch {
    /// True for the batch of a restore.
    fn is_restore(&self) -> bool {
        self.entries.iter().any(|entry| matches!(entry.from, From::Restore(..)))
    }
}

/// What the work lock of a room holds: the committed state that the room knows, and its batches that are not committed.
#[derive(Default)]
pub(crate) struct Work {
    /// The document sequence of the committed state.
    pub(crate) seq: u64,
    /// The state vector of the committed state (fix round 5, R4-1): the state vector at the load, joined with the end
    /// clocks of the groups of each batch that committed after it.
    pub(crate) committed: BTreeMap<u64, u64>,
    /// The bytes of the log after the checkpoint (the compaction rule).
    pub(crate) log_bytes: u64,
    /// The rows of the log after the checkpoint.
    pub(crate) log_rows: u64,
    /// The bytes of the checkpoint.
    pub(crate) checkpoint_bytes: u64,
    /// An upper estimate of the size of the encoded full state: the size at the load, plus each accepted update with a
    /// margin for its structs. Only when it passes `yjs.maxStateBytes` does the room encode the state to know.
    pub(crate) state_bytes: u64,
    /// The batch of clients that takes updates now.
    pub(crate) open: Option<Batch>,
    /// The closed batches, oldest first; the writer takes the first one.
    pub(crate) closed: VecDeque<Batch>,
    /// The batch that the writer commits now.
    pub(crate) flight: Option<Batch>,
    /// True when a rebuild during the commit of `flight` could not apply a part of it again: after the commit, the room
    /// loads again.
    pub(crate) flight_dropped: bool,
    /// The id of the last batch.
    pub(crate) next_batch: u64,
}

impl Work {
    /// The batches that are not committed or refused yet.
    pub(crate) fn count(&self) -> usize {
        usize::from(self.open.is_some()) + self.closed.len() + usize::from(self.flight.is_some())
    }

    /// True while a restore batch of the room is not committed or refused (one open server-edit batch for each room).
    pub(crate) fn has_restore(&self) -> bool {
        self.flight.iter().chain(self.closed.iter()).chain(self.open.iter()).any(Batch::is_restore)
    }

    /// The state vector (lib0 v1) of the committed state.
    pub(crate) fn committed_vector(&self) -> Vec<u8> {
        state_vector_of(&self.committed)
    }

    /// A new batch id.
    pub(crate) fn new_id(&mut self) -> u64 {
        self.next_batch += 1;
        self.next_batch
    }

    /// Takes the committed state of a load.
    pub(crate) fn take_load(&mut self, load: &Load) {
        self.seq = load.seq;
        self.committed.clone_from(&load.committed);
        (self.log_bytes, self.log_rows, self.checkpoint_bytes) = load.log;
        self.state_bytes = load.state_bytes;
    }
}

/// The margin of the state estimate for each struct and each delete range of an update (M-4). The content of an update
/// is in its bytes already; what it can add to the encoded state past its bytes is the splits that it makes. A struct
/// splits at most two items (at its origin and at its right origin), and a delete range at most two (at its two ends).
/// Each split adds one struct header: an info byte and at most two ids of two varints of 10 bytes each (41 bytes), and a
/// delete range adds at most one entry of the delete set (a client varint and two varints: 30 bytes). So each struct
/// adds at most 82 bytes and each delete range at most 112: 128 is an upper bound for both. When the estimate passes
/// `yjs.maxStateBytes`, the room encodes the state to know; near the limit that is an encode for each update, which
/// the binary rate limit of the connection bounds.
const STATE_MARGIN: u64 = 128;

/// The answer of a client update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateAnswer {
    /// The update joined a batch: its `ack` comes after the commit.
    Accepted,
    /// The update of a read-only connection was dropped, and its `error` went before.
    Dropped,
    /// The update is refused with this code: an `error` with its counter.
    Refused(&'static str),
}

/// Why a rebuild could not apply an update again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// It waits for content that a dropped batch held, or it names server content that a dropped batch held: a sync
    /// clears it (`storage`).
    Pending,
    /// The engine refused it (`invalid_update`).
    Invalid,
    /// It changes a protected root (`protected_key`).
    Protected,
}

/// What a rebuild checks each update against: the protected roots, and the server id of the load and whether it is the
/// id of the room before the load.
struct Again<'a> {
    protected: &'a [String],
    server_id: u64,
    same_id: bool,
}

impl<'a> Again<'a> {
    /// The checks of a rebuild.
    fn checks(protected: &'a [String], server_id: u64, same_id: bool) -> Again<'a> {
        Again { protected, server_id, same_id }
    }
}

/// The first update that a rebuild refuses after its apply, or none.
enum Refusal {
    None,
    /// The place of its batch (`Some(index)` in `closed`, `None` for the open batch), its index, and why.
    At {
        place: Option<usize>,
        index: usize,
        why: Why,
    },
}

/// The message of an `error` of a refused client update. It names no document content.
pub(crate) fn message_of(code: &str) -> &'static str {
    match code {
        "invalid_update" => "the server refused the update; it is not valid on this document",
        "protected_key" => "the update changes a root that only server code may change",
        "document_too_large" => "the update makes the document larger than the server allows",
        "update_too_large" => "the update is larger than the server allows outside the first diff after a state reply",
        "server_busy" => "the server is busy; send the update again later",
        "read_only" => "the connection may not write this document; its updates are dropped",
        "not_allowed" => "the connection may no longer write this document",
        "refused_read_only" => {
            "the server refused an update of the connection; it is read-only for this document until the client opens it again"
        }
        _ => "the server could not store the update; sync again",
    }
}

/// A frame of the server for `document` (`None` for an id that is not a ULID: a document id always is).
pub(crate) fn frame_for(document: &DocumentId, kind: FrameKind, seq: u64, payload: Vec<u8>) -> Option<Vec<u8>> {
    let document = ulid_bytes(document)?;
    Some(encode_frame(&YjsFrame { kind, document, seq, payload: Bytes::from(payload) }))
}

/// The `error` frame of a refused client update of `document`, with its counter.
pub(crate) fn error_frame(document: &DocumentId, counter: u64, code: &str) -> Option<Vec<u8>> {
    frame_for(document, FrameKind::Error, counter, crate::yjs_wire::error_payload(code, message_of(code)))
}

impl Rooms {
    /// A client update of the connection `conn_id` for the document of `room` (spec 11.2 steps 1 to 4), whole or
    /// reassembled from chunks (`chunked`). It runs on a blocking thread: the scan and the apply are CPU work, and the
    /// work lock orders it with the other changes of the room.
    pub(crate) fn client_update(&self, room: &Arc<Room>, conn_id: u64, counter: u64, update: Vec<u8>, chunked: bool) -> UpdateAnswer {
        let (opened, who, first, joined) = {
            let mut inner = room.lock();
            let opened = inner.opened.clone();
            let Some(member) = inner.conns.get_mut(&conn_id) else { return UpdateAnswer::Refused("storage") };
            if member.read_only {
                if member.warned {
                    return UpdateAnswer::Dropped;
                }
                member.warned = true;
                return UpdateAnswer::Refused("read_only");
            }
            let first = std::mem::replace(&mut member.first_diff, false);
            // A connection with no user and no share writes nothing. A share member here is not read-only, so its role is
            // edit: `read_only` is set only from the edit right of `share_rights` (open and recheck), which is `claims.edit`
            // of the member's own claims; the store binds the role again (fix round 1: a check of `claims.edit` here
            // could not refuse).
            let who = match (&member.conn.user, &member.conn.share) {
                (Some(user), _) => Sender::User(user.clone()),
                (None, Some(claims)) => Sender::Share(claims.clone()),
                (None, None) => return UpdateAnswer::Refused("not_allowed"),
            };
            let Some(opened) = opened else { return UpdateAnswer::Refused("storage") };
            (opened, who, first, member.joined)
        };
        if update.len() > self.limits().max_update_bytes && !(chunked && first) {
            return UpdateAnswer::Refused("update_too_large");
        }
        // The raw scan before each decode (ruling 9): a client id of 2^53 or more is refused here.
        let Ok(scanned) = opened.doc.scan(&update) else { return UpdateAnswer::Refused("invalid_update") };
        let Some(_weight) = self.apply_budget().take(weight_of(scanned.scan())) else { return UpdateAnswer::Refused("server_busy") };
        let mut work = room.work();
        #[cfg(feature = "test-support")]
        self.hold_apply();
        let Ok(opened) = room.opened() else { return UpdateAnswer::Refused("storage") };
        let Ok(vector) = opened.doc.state_vector() else {
            self.rebuild(room, &mut work);
            return UpdateAnswer::Refused("storage");
        };
        let new_blocks = !self.skips_blocks_check() && has_new_blocks_of(&vector, scanned.scan(), opened.server_id).unwrap_or(true);
        if new_blocks || has_new_deletes_of(&vector, scanned.scan(), opened.server_id).unwrap_or(true) {
            return UpdateAnswer::Refused("invalid_update");
        }
        self.count_decode();
        let refusal = match apply_with_roots(&opened.doc, &scanned) {
            Err(_) => {
                self.count_poison();
                Some("invalid_update")
            }
            Ok(applied) if applied.pending => Some("invalid_update"),
            Ok(applied) if touches_protected(&applied.roots, &self.protected_roots(&opened)) => Some("protected_key"),
            Ok(_) => self.over_state(&opened.doc, &mut work, scanned.scan(), len_of(&update)).then_some("document_too_large"),
        };
        drop(scanned);
        if let Some(code) = refusal {
            self.rebuild(room, &mut work);
            return UpdateAnswer::Refused(code);
        }
        self.join_batch(room, &mut work, Entry { update, from: From::Client { conn: conn_id, joined, counter, who } });
        UpdateAnswer::Accepted
    }

    /// True when the full state after an accepted update is over `yjs.maxStateBytes` (refused before the commit). The
    /// estimate grows with each update; only when it passes the limit does the room encode the state to know.
    pub(crate) fn over_state(&self, doc: &YDoc, work: &mut Work, scan: &ferrobase_yjs::UpdateScan, bytes: u64) -> bool {
        let margin = scan.structs.saturating_add(scan.delete_ranges()).saturating_mul(STATE_MARGIN);
        let estimate = work.state_bytes.saturating_add(bytes).saturating_add(margin);
        if estimate <= self.limits().max_state_bytes {
            work.state_bytes = estimate;
            return false;
        }
        match doc.encode_state() {
            Ok(state) if len_of(&state) <= self.limits().max_state_bytes => {
                work.state_bytes = len_of(&state);
                false
            }
            _ => true,
        }
    }

    /// The protected roots of the field of `opened` (spec 10.1), or the roots that a test set.
    pub(crate) fn protected_roots(&self, opened: &Opened) -> Vec<String> {
        #[cfg(feature = "test-support")]
        if let Some(roots) = self.protected_override() {
            return roots;
        }
        let Ok(database) = self.database() else { return Vec::new() };
        let schema = database.schema();
        let field = schema.collections.get(&opened.target.collection).and_then(|collection| collection.fields.get(&opened.target.field));
        match field.map(|field| &field.field_type) {
            Some(FieldType::Yjs(options)) => options.protected_keys.clone(),
            _ => Vec::new(),
        }
    }

    /// Puts an accepted client update into the open batch of the room, which starts with it when there is none: its
    /// close comes `yjs.batchWindowMs` after its first update on the clock, or at `yjs.batchMaxBytes`.
    fn join_batch(&self, room: &Arc<Room>, work: &mut Work, entry: Entry) {
        let bytes = entry.update.len();
        // One store source for each batch (spec 14.5): an update of another kind of sender (a share among users, users
        // after a share, another share row) closes the open batch first, and starts its own.
        let other_source = work
            .open
            .as_ref()
            .and_then(|batch| batch.entries.first())
            .is_some_and(|first| source_key(&first.from) != source_key(&entry.from));
        if other_source && let Some(batch) = work.open.take() {
            work.closed.push_back(batch);
            self.queue_room(room);
        }
        if work.open.is_none() {
            let id = work.new_id();
            work.open = Some(Batch { id, entries: Vec::new(), bytes: 0, server: None });
            self.close_later(room, id);
        }
        let full = work.open.as_mut().is_some_and(|batch| {
            batch.entries.push(entry);
            batch.bytes = batch.bytes.saturating_add(bytes);
            batch.bytes >= self.limits().batch_max_bytes
        });
        if full && let Some(batch) = work.open.take() {
            work.closed.push_back(batch);
            self.queue_room(room);
        }
        sync_count(room, work);
        self.notify_changed();
    }

    /// Closes the open batch `id` of `room` (its window ended), when it is still open.
    pub(crate) fn close_batch(&self, room: &Arc<Room>, id: u64) {
        let mut work = room.work();
        if work.open.as_ref().is_some_and(|batch| batch.id == id)
            && let Some(batch) = work.open.take()
        {
            work.closed.push_back(batch);
            self.queue_room(room);
        }
    }

    /// Drops the document of `room`, loads it again from the store, and applies again each update of a batch that is not
    /// committed (spec 11.2 step 7). Each is checked again by its kind (fix round 6, I-3). An update of a closed or open
    /// batch that a check refuses leaves its batch, its sender gets the code, and the load starts again: the refused
    /// apply can have changed the document. An update of the batch in commit stays in it, and the room loads again after
    /// that commit. A load that fails breaks the room.
    pub(crate) fn rebuild(&self, room: &Arc<Room>, work: &mut Work) {
        let (Ok(database), Ok(current)) = (self.database(), room.opened()) else {
            self.break_with(room, work);
            return;
        };
        let limits = self.limits().read_limits.clone();
        let protected = self.protected_roots(&current);
        // The updates of the batch in commit that no load could apply again.
        let mut kept_out: BTreeSet<usize> = BTreeSet::new();
        loop {
            self.count_load();
            #[cfg(feature = "test-support")]
            let fails = self.take_failing_load();
            #[cfg(not(feature = "test-support"))]
            let fails = false;
            // A rebuild is a load: it reads the database id again (ruling 46), so after a data step of a migration the room
            // takes the server id of the new id. A rebuild takes no apply weight: it must end, or the room breaks (a first
            // load takes none either; the room's document is in memory already).
            let loaded = if fails { Err(OpenRefusal::Storage) } else { load_document(&database, room.document(), &limits, None, None) };
            let Ok(load) = loaded else {
                self.break_with(room, work);
                return;
            };
            // The committed content that the members do not have: the store is ahead of the room after an append that did not
            // go through it (a row transaction, ruling 14). It is read before the open batches go into the document again.
            let news = (load.seq > work.seq)
                .then(|| load.doc.encode_diff(&work.committed_vector()).ok())
                .flatten()
                .and_then(|diff| frame_for(room.document(), FrameKind::Update, load.seq, diff));
            let again = Again::checks(&protected, load.server_id, load.server_id == current.server_id);
            let refused_in_flight = work.flight.as_ref().and_then(|flight| {
                flight.entries.iter().enumerate().find_map(|(index, entry)| {
                    (!kept_out.contains(&index) && self.apply_again(&load.doc, entry, &again).is_err()).then_some(index)
                })
            });
            if let Some(index) = refused_in_flight {
                kept_out.insert(index);
                work.flight_dropped = true;
                continue;
            }
            match self.first_refusal(room, &load.doc, work, &again) {
                Refusal::None => {}
                Refusal::At { place, index, why } => {
                    let batch = match place {
                        Some(at) => work.closed.get_mut(at),
                        None => work.open.as_mut(),
                    };
                    let Some(batch) = batch.filter(|batch| index < batch.entries.len()) else {
                        // The place came from the batches under the same lock, so it is there; a rebuild that cannot drop
                        // the refused update would load for good, so the room breaks.
                        self.break_with(room, work);
                        return;
                    };
                    let entry = batch.entries.remove(index);
                    batch.bytes = batch.bytes.saturating_sub(entry.update.len());
                    self.refuse_again(room, entry, why);
                    continue;
                }
            }
            work.closed.retain(|batch| !batch.entries.is_empty());
            if work.open.as_ref().is_some_and(|batch| batch.entries.is_empty()) {
                work.open = None;
            }
            work.take_load(&load);
            room.replace(Opened { doc: load.doc, server_id: load.server_id, target: current.target.clone() });
            if let Some(frame) = news {
                for (conn, joined) in room.members() {
                    room.deliver(&conn, joined, frame.clone());
                }
            }
            sync_count(room, work);
            self.notify_changed();
            return;
        }
    }

    /// Applies again the updates of the closed batches and of the open batch to `doc`, in order, and gives the first one
    /// that a check refuses after its apply: the place of its batch (`Some(index)` in `closed`, `None` for the open
    /// batch), its index, and why. An update whose dependencies are not in `doc` is pending (M-6): it leaves its batch with
    /// `storage` before any apply, so the load goes on with no reload.
    fn first_refusal(&self, room: &Arc<Room>, doc: &YDoc, work: &mut Work, again: &Again<'_>) -> Refusal {
        let closed = work.closed.iter_mut().enumerate().map(|(at, batch)| (Some(at), batch));
        for (place, batch) in closed.chain(work.open.iter_mut().map(|batch| (None, batch))) {
            let mut index = 0;
            while index < batch.entries.len() {
                let Some(entry) = batch.entries.get(index) else { break };
                if self.is_pending(doc, entry) {
                    let entry = batch.entries.remove(index);
                    batch.bytes = batch.bytes.saturating_sub(entry.update.len());
                    self.refuse_again(room, entry, Why::Pending);
                    continue;
                }
                if let Err(why) = self.apply_again(doc, entry, again) {
                    return Refusal::At { place, index, why };
                }
                index += 1;
            }
        }
        Refusal::None
    }

    /// True when a client update or a server-code append depends on content that `doc` does not hold (its `check_dependencies`
    /// against the state vector of `doc` fails): it is pending, and no apply is needed to know it. A restore is checked by
    /// its apply.
    fn is_pending(&self, doc: &YDoc, entry: &Entry) -> bool {
        if matches!(entry.from, From::Restore(..)) {
            return false;
        }
        doc.state_vector().is_ok_and(|vector| check_dependencies(&entry.update, &vector).is_err())
    }

    /// Applies one update again in a rebuild, checked by its kind: a client update and a server-code append through
    /// `apply_with_roots` (pending; a protected root for a client); a restore through `YDoc::apply_server_edit` and then
    /// `YDoc::has_pending` (`apply_with_roots` would poison the document for the room's own blocks, ruling 31). A restore
    /// that was built with another server id (the database id changed, ruling 46) is not applied: it is `storage`, and
    /// server code builds it again.
    fn apply_again(&self, doc: &YDoc, entry: &Entry, again: &Again<'_>) -> Result<(), Why> {
        let (protected, server_id) = (again.protected, again.server_id);
        if let From::Restore(edit, _) = &entry.from {
            if !again.same_id {
                return Err(Why::Pending);
            }
            if doc.apply_server_edit(edit).is_err() {
                self.count_poison();
                return Err(Why::Invalid);
            }
            return match doc.has_pending() {
                Ok(false) => Ok(()),
                Ok(true) => Err(Why::Pending),
                Err(_) => Err(Why::Invalid),
            };
        }
        let client = matches!(entry.from, From::Client { .. });
        let scanned = doc.scan(&entry.update).map_err(|_| Why::Invalid)?;
        if client {
            let vector = doc.state_vector().map_err(|_| Why::Invalid)?;
            let new_blocks = !self.skips_blocks_check() && has_new_blocks_of(&vector, scanned.scan(), server_id).unwrap_or(true);
            if new_blocks || has_new_deletes_of(&vector, scanned.scan(), server_id).unwrap_or(true) {
                // The update passed these checks at its first apply, on the room's document then: the server content that
                // it names left with a dropped batch (a restore that was refused), or the server id changed. A sync clears
                // it, and its resent diff is checked again as a new update (M-8).
                return Err(Why::Pending);
            }
        }
        self.count_decode();
        let applied = apply_with_roots(doc, &scanned).map_err(|_| {
            self.count_poison();
            Why::Invalid
        })?;
        if applied.pending {
            return Err(Why::Pending);
        }
        if client && touches_protected(&applied.roots, protected) {
            return Err(Why::Protected);
        }
        Ok(())
    }

    /// The answer to the sender of an update that a rebuild refused: `storage` for a pending one (a sync clears it), the
    /// lasting code of a first apply for each other refusal (ruling 37).
    fn refuse_again(&self, room: &Arc<Room>, entry: Entry, why: Why) {
        match entry.from {
            From::Client { conn, joined, counter, .. } => {
                let code = match why {
                    Why::Pending => "storage",
                    Why::Invalid => "invalid_update",
                    Why::Protected => "protected_key",
                };
                tracing::debug!(code, "refused");
                self.send_to(room, conn, joined, error_frame(room.document(), counter, code));
            }
            From::Server(reply) | From::Restore(_, reply) => {
                let refusal = match why {
                    Why::Pending => ServerAppendError::Storage,
                    Why::Invalid | Why::Protected => ServerAppendError::InvalidUpdate,
                };
                if let Some(reply) = reply {
                    let _ = reply.send(Err(refusal));
                }
            }
        }
    }

    /// Breaks `room` while its work lock is held: each server update of a batch that is not committed gets `storage`
    /// (the connections get `closed` `storage`), and the batches go.
    pub(crate) fn break_with(&self, room: &Arc<Room>, work: &mut Work) {
        let batches: Vec<Batch> = work.open.take().into_iter().chain(work.closed.drain(..)).collect();
        for batch in batches {
            for entry in batch.entries {
                if let From::Server(Some(reply)) | From::Restore(_, Some(reply)) = entry.from {
                    let _ = reply.send(Err(ServerAppendError::Storage));
                }
            }
        }
        sync_count(room, work);
        self.break_room(room);
    }

    /// Sends `frame` to the connection `conn_id` of `room`, when it is still in the room with the join `joined` (through
    /// the hold of ruling 50).
    pub(crate) fn send_to(&self, room: &Room, conn_id: u64, joined: u64, frame: Option<Vec<u8>>) {
        let Some(frame) = frame else { return };
        let conn = room.lock().conns.get(&conn_id).filter(|member| member.joined == joined).map(|member| member.conn.clone());
        if let Some(conn) = conn {
            room.deliver(&conn, joined, frame);
        }
    }
}

/// Copies the count of the batches of `work` into the inner lock of `room` (a room with batches does not park).
pub(crate) fn sync_count(room: &Room, work: &Work) {
    room.lock().uncommitted = work.count();
}
