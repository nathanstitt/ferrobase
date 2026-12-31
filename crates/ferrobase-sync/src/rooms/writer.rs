//! The Yjs writer of a hub (spec 2d section 11.2 steps 5 to 7, 11.3; plan 2d-3 Task 10; ruling 13): one task that
//! collects the closed batches of all rooms and commits them with one `Database::yjs_append` call, at most one batch of
//! each room in a call (the oldest closed batch of the room; Task 7 fix round 6, I-1). After the commit each sender gets
//! its `ack`, and each other connection of the room one `update` frame; nothing goes out before the commit. A refused or
//! failed batch makes its room rebuild. Compaction runs on this task between the append calls.
//!
//! Server code writes through [`Rooms::server_append`] and [`Rooms::server_restore`], each in its own batch, closed at
//! once. Both depend only on the committed state of the room (fix rounds 5 and 6): the room reloads first when the store
//! is ahead of it (M-2), a server append checks its dependencies against the committed state vector (M-1), and a restore
//! is built on the committed state, read from the store (I-2). The store notice of a row transaction
//! ([`Rooms::store_notice`], ruling 14) makes the room load again from the store (ruling 31 (f)).
use std::{
    collections::HashSet,
    sync::{Arc, Weak},
};

use ferrobase_data::yjs::{
    AppendBatch, AppendRefusal, Appended, BatchSource, DocTarget, DocumentId, StoreError, VersionKind, VersionWrite,
};
use ferrobase_yjs::{
    ReadLimits, YDoc, apply_with_roots, check_dependencies, has_new_blocks_of, has_new_deletes_of, merge_updates_with_limits,
    restore_update, scan_update, server_client_id,
};
use tokio::sync::{Notify, oneshot};

use super::{
    OpenRefusal, Rooms,
    batch::{Batch, Entry, From, Sender, ServerPart, error_frame, frame_for, sync_count},
    compact::{checkpoint, compaction_due, len_of, load_document, weight_of},
    room::Room,
    share::ShareClaims,
    socket::coded,
};
use crate::{
    server::blocking,
    yjs_wire::{FrameKind, ack_payload, ulid_bytes},
};

/// The options of a server append or a restore (spec 15.1).
#[derive(Debug, Clone)]
pub struct AppendOptions {
    /// The document sequence that server code expects; another is [`ServerAppendError::Stale`].
    pub expect_seq: Option<u64>,
    /// With a label, a `before_apply` version of the committed state is written first.
    pub version_label: Option<String>,
    /// True for an `apply` of server code (ruling 9 check); false for a restore of the room.
    pub check_server_id: bool,
    /// The origin of the batch (ruling 29): `BatchSource::Users(vec![user])` for a user's call (the store checks that
    /// user's update rule), `BatchSource::Server` for full authority.
    pub source: BatchSource,
}

/// Each refusal or failure that the store and the room can give a server append (ruling 29: each maps to one code of
/// spec 24, which is the `cause` of a `partial_apply`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerAppendError {
    /// The document sequence is not `expect_seq` (`stale_revision`).
    Stale {
        /// The document sequence.
        seq: u64,
    },
    /// The document or its row is gone (`not_found`).
    Gone,
    /// The update is not valid on the committed state (`invalid_update`).
    InvalidUpdate,
    /// The document would be over `yjs.maxStateBytes` (`document_too_large`).
    TooLarge,
    /// The store failed, or the update was dropped in a rebuild; server code can call again (`storage`).
    Storage,
    /// The user of the source may not write the document (`not_allowed`).
    NotAllowed,
    /// The apply budget is full, the writer stopped, or a restore of the room is open (`server_busy`).
    ServerBusy,
    /// The app is read-only (`read_only`).
    ReadOnly,
    /// A hook of the transaction ran out of time (`hook_timeout`).
    HookTimeout,
    /// Another failure (`server_error`).
    ServerError,
}

impl ServerAppendError {
    /// The code of spec 24.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            ServerAppendError::Stale { .. } => "stale_revision",
            ServerAppendError::Gone => "not_found",
            ServerAppendError::InvalidUpdate => "invalid_update",
            ServerAppendError::TooLarge => "document_too_large",
            ServerAppendError::Storage => "storage",
            ServerAppendError::NotAllowed => "not_allowed",
            ServerAppendError::ServerBusy => "server_busy",
            ServerAppendError::ReadOnly => "read_only",
            ServerAppendError::HookTimeout => "hook_timeout",
            ServerAppendError::ServerError => "server_error",
        }
    }

    /// The error of a failed store call, by its code.
    pub(super) fn of_store(failure: &StoreError) -> ServerAppendError {
        match failure.code() {
            "storage" => ServerAppendError::Storage,
            "server_busy" => ServerAppendError::ServerBusy,
            "read_only" => ServerAppendError::ReadOnly,
            "hook_timeout" => ServerAppendError::HookTimeout,
            "unknown_document" => ServerAppendError::Gone,
            code => {
                tracing::warn!(code, "a server append failed in the store");
                ServerAppendError::ServerError
            }
        }
    }

    /// The error of a refused batch.
    fn of_refusal(refusal: AppendRefusal) -> ServerAppendError {
        match refusal {
            AppendRefusal::NotAllowed => ServerAppendError::NotAllowed,
            AppendRefusal::Gone => ServerAppendError::Gone,
            AppendRefusal::Stale { seq } => ServerAppendError::Stale { seq },
            AppendRefusal::VersionTaken => {
                tracing::warn!(code = "conflict", "the version of a server append has a used id");
                ServerAppendError::ServerError
            }
            AppendRefusal::DatabaseChanged => ServerAppendError::Storage,
        }
    }
}

/// The outcome of one batch of an append call.
enum Outcome {
    Committed(u64),
    Refused(AppendRefusal),
    Failed(StoreError),
}

/// A batch that the writer took for a call: its room, and its merged update.
struct Picked {
    room: Arc<Room>,
    merged: Vec<u8>,
    append: AppendBatch,
}

/// Logs the end of the writer task while its rooms still live (M-12): the runtime of the first open ended, so no later
/// batch commits until the hub starts again.
struct WriterEnd(Weak<Rooms>);

impl Drop for WriterEnd {
    fn drop(&mut self) {
        // A stop, or a failed start, ends the runtime while a task of it can still hold the rooms; it stops the writer first.
        if self.0.upgrade().is_some_and(|rooms| !rooms.writer_stopped()) {
            tracing::error!(code = "storage", "the Yjs writer task ended while its rooms live; no later Yjs batch commits");
        }
    }
}

/// The writer task: a round at each wake, until the rooms go or `stop_writer` ends it.
pub(crate) async fn run(rooms: Weak<Rooms>, wake: Arc<Notify>) {
    let _end = WriterEnd(rooms.clone());
    loop {
        let Some(held) = rooms.upgrade() else { return };
        if held.writer_stopped() {
            return;
        }
        // The round takes the rooms and gives them back at its end: the wait below holds them only weakly.
        let worked = held.writer_round().await;
        if !worked {
            wake.notified().await;
        }
    }
}

impl Rooms {
    /// One round of the writer: the store notices first, then the park checkpoints, then one append call. False when
    /// there was nothing to do.
    async fn writer_round(self: Arc<Self>) -> bool {
        // The documents that it queues are in the `texts` of this round.
        if self.take_stale_texts_wanted() {
            self.queue_stale_texts().await;
        }
        // The documents that it queues are in the `triggers` of this round.
        self.scan_pending_triggers().await;
        let notices = self.take_notices();
        let parks = self.take_parks();
        let texts = self.take_texts();
        let triggers = self.take_triggers();
        let mut worked = !notices.is_empty() || !parks.is_empty() || !texts.is_empty() || !triggers.is_empty();
        for (document, appended) in notices {
            // A notice is an append (a row transaction) or a reload: the text waits its delay again. A document with no
            // loaded room has no field to read here; the pass reads it.
            // A room that still loads keeps the notice: the writer takes it again when the load ends.
            let room = self.room(&document).filter(|room| !room.keep_notice(&appended));
            let Some(room) = room.filter(|room| room.opened().is_ok()) else {
                self.arm_text(&document);
                self.arm_trigger(&document).await;
                continue;
            };
            self.arm_room_text(&room);
            self.arm_room_trigger(&room);
            let rooms = self.clone();
            let _ = blocking(move || {
                let mut work = room.work();
                rooms.rebuild(&room, &mut work);
                rooms.send_appended(&room, &appended);
            })
            .await;
        }
        for document in texts {
            self.write_text(document).await;
        }
        for document in triggers {
            self.fire_trigger(document).await;
        }
        for document in parks {
            if self.stop_trigger(&document) {
                self.fire_trigger(document.clone()).await;
            }
            self.cancel_text(&document);
            self.write_text(document.clone()).await;
            self.park_checkpoint(document).await;
        }
        let queued = self.take_queue();
        let rooms = self.clone();
        let picked = blocking(move || rooms.collect(queued)).await.unwrap_or_default();
        if picked.is_empty() {
            return worked;
        }
        worked = true;
        #[cfg(feature = "test-support")]
        if let Some(gate) = self.take_held_append() {
            gate.wait().await;
        }
        let appends: Vec<AppendBatch> = picked.iter().map(|picked| picked.append.clone()).collect();
        let outcome = match self.database() {
            Ok(database) => blocking(move || database.yjs_append(appends))
                .await
                .unwrap_or_else(|_| Err(StoreError::Storage("the append task failed".into()))),
            Err(_) => Err(StoreError::Busy),
        };
        #[cfg(feature = "test-support")]
        if let Some(gate) = self.take_held_committed() {
            gate.wait().await;
        }
        let mut due = Vec::new();
        for (index, picked) in picked.into_iter().enumerate() {
            let outcome = match &outcome {
                Ok(appended) => match appended.get(index).map(|appended| appended.outcome) {
                    Some(Ok(seq)) => Outcome::Committed(seq),
                    Some(Err(refusal)) => Outcome::Refused(refusal),
                    None => Outcome::Failed(StoreError::Storage("the store gave no outcome for a batch".into())),
                },
                Err(failure) => Outcome::Failed(failure.clone()),
            };
            let rooms = self.clone();
            let room = picked.room.clone();
            match blocking(move || rooms.finish(&room, outcome, &picked.merged)).await {
                Ok(true) => due.push(picked.room),
                Ok(false) => {}
                Err(_) => {
                    // The bookkeeping panicked: its senders got no answer, and the document can be half changed. The room
                    // breaks: each connection gets `closed` `storage` and syncs again (M-12).
                    tracing::error!(code = "storage", "the bookkeeping of a Yjs batch failed; the room breaks");
                    let (rooms, room) = (self.clone(), picked.room);
                    let _ = blocking(move || rooms.break_room(&room)).await;
                }
            }
        }
        for room in due {
            self.compact(room).await;
        }
        worked
    }

    /// Takes the oldest closed batch of each queued room that has none in commit, with its merged update.
    fn collect(&self, queued: Vec<Arc<Room>>) -> Vec<Picked> {
        let limits = self.limits().read_limits.clone();
        let mut seen = HashSet::new();
        let mut picked = Vec::new();
        for room in queued {
            if !seen.insert(Arc::as_ptr(&room)) {
                continue;
            }
            let mut work = room.work();
            if work.flight.is_some() {
                continue;
            }
            let Some(batch) = work.closed.pop_front() else { continue };
            let updates: Vec<&[u8]> = batch.entries.iter().map(|entry| entry.update.as_slice()).collect();
            let merged = match updates.as_slice() {
                [one] => Ok(one.to_vec()),
                many => merge_updates_with_limits(many, &limits),
            };
            let Ok(merged) = merged else {
                // The updates applied to the document one by one, so their merge does not fail; if it does, the batch is
                // answered as a failed transaction.
                work.flight = Some(batch);
                drop(work);
                let _ = self.finish(&room, Outcome::Failed(StoreError::Storage("the merge of a batch failed".into())), &[]);
                continue;
            };
            let append = append_of(room.document(), &batch, merged.clone());
            work.flight = Some(batch);
            drop(work);
            picked.push(Picked { room, merged, append });
        }
        picked
    }

    /// The bookkeeping of one batch after its append call (spec 11.2 steps 6 and 7), under the work lock: a commit sends
    /// the acks and the broadcast; a refusal or a failure answers its senders and rebuilds the room. True when the
    /// compaction rule says that the room compacts now.
    fn finish(&self, room: &Arc<Room>, outcome: Outcome, merged: &[u8]) -> bool {
        let mut work = room.work();
        let Some(batch) = work.flight.take() else { return false };
        // The count of the room drops before any sender learns of the end of its batch: a room whose client has its ack
        // and leaves can park at once.
        sync_count(room, &work);
        let document = room.document().clone();
        let mut compact = false;
        match outcome {
            Outcome::Committed(seq) => {
                // A sequence past the next one: a row transaction appended and its notice has not come.
                let skipped = seq > work.seq.saturating_add(1);
                work.seq = work.seq.max(seq);
                if let Ok(scan) = scan_update(merged, &self.limits().read_limits) {
                    for (client, _, end) in scan.groups {
                        let clock = work.committed.entry(client).or_insert(0);
                        *clock = (*clock).max(end);
                    }
                }
                work.log_bytes = work.log_bytes.saturating_add(len_of(merged));
                work.log_rows = work.log_rows.saturating_add(1);
                // Before the answers: a sender that has its ack finds the timer running.
                self.arm_room_text(room);
                self.arm_room_trigger(room);
                self.send_commit(room, batch, seq, merged);
                if std::mem::take(&mut work.flight_dropped) || skipped {
                    self.rebuild(room, &mut work);
                }
                compact = compaction_due(self.limits(), work.log_bytes, work.log_rows, work.checkpoint_bytes);
            }
            Outcome::Refused(refusal) => {
                tracing::debug!(code = "not_allowed", "a batch was refused");
                // The room holds the committed state again before a sender learns of the refusal.
                work.flight_dropped = false;
                self.rebuild(room, &mut work);
                let refused_users = self.refused_users(room, &batch, refusal);
                let mut refused_conns = Vec::new();
                let mut share_refused = false;
                for entry in batch.entries {
                    match entry.from {
                        From::Client { conn, joined, counter, who: Sender::Share(_) } => {
                            // Spec 14.5: the store refuses a share batch when the share row is gone. The share gets
                            // `not_allowed`, and the recheck of the room closes the document for it (Review Focus 5).
                            share_refused = true;
                            self.send_to(room, conn, joined, error_frame(&document, counter, "not_allowed"));
                        }
                        From::Client { conn, joined, counter, who: Sender::User(user) } => {
                            // Ruling 45: only a user whose rule refuses gets the lasting `not_allowed`; each other sender of
                            // the batch gets `storage` and sends its update again.
                            let code = if refused_users.as_ref().is_none_or(|refused| refused.contains(&user.id)) {
                                if !refused_conns.contains(&(conn, joined)) {
                                    refused_conns.push((conn, joined));
                                }
                                "not_allowed"
                            } else {
                                "storage"
                            };
                            self.send_to(room, conn, joined, error_frame(&document, counter, code));
                        }
                        From::Server(reply) | From::Restore(_, reply) => answer(reply, Err(ServerAppendError::of_refusal(refusal))),
                    }
                }
                // Ruling 48: after its lasting `not_allowed`, each refused connection is read-only for the document until it
                // opens it again.
                for (conn, joined) in refused_conns {
                    self.refuse_for_good(room, &work, conn, joined);
                }
                if share_refused {
                    self.queue_room_recheck(room);
                }
            }
            Outcome::Failed(failure) => {
                tracing::debug!(code = failure.code(), "a batch was rolled back");
                work.flight_dropped = false;
                self.rebuild(room, &mut work);
                for entry in batch.entries {
                    match entry.from {
                        From::Client { conn, joined, counter, .. } => {
                            self.send_to(room, conn, joined, error_frame(&document, counter, "storage"));
                        }
                        From::Server(reply) | From::Restore(_, reply) => answer(reply, Err(ServerAppendError::of_store(&failure))),
                    }
                }
            }
        }
        if !work.closed.is_empty() {
            self.queue_room(room);
        }
        sync_count(room, &work);
        drop(work);
        self.notify_changed();
        compact
    }

    /// The users of a refused batch of clients whose update rule refuses them now (ruling 45), when the batch has more than
    /// one user and the store refused it with `not_allowed`; `None` when each sender gets `not_allowed` (one user, or
    /// another refusal). A check that fails counts as a pass: that sender gets the transient `storage`, and the store
    /// checks its rule again when its update comes again.
    fn refused_users(&self, room: &Arc<Room>, batch: &Batch, refusal: AppendRefusal) -> Option<HashSet<ferrobase_data::UserId>> {
        let mut users: Vec<&ferrobase_data::User> = Vec::new();
        for entry in &batch.entries {
            if let From::Client { who: Sender::User(user), .. } = &entry.from
                && !users.iter().any(|seen| seen.id == user.id)
            {
                users.push(user);
            }
        }
        if refusal != AppendRefusal::NotAllowed || users.len() < 2 {
            return None;
        }
        let (database, opened) = (self.database().ok()?, room.opened().ok()?);
        let refused = users
            .into_iter()
            .filter(|user| matches!(super::open::may_update(&database, user, &opened.target), Ok(false)))
            .map(|user| user.id.clone())
            .collect();
        Some(refused)
    }

    /// The frames of a committed batch: each client sender gets an `ack` for each of its updates (`seq` the client
    /// counter, payload the document sequence), each server sender its answer, and each connection of the room that did
    /// not send every update of the batch gets one `update` frame with the merged bytes and the document sequence.
    fn send_commit(&self, room: &Arc<Room>, batch: Batch, seq: u64, merged: &[u8]) {
        let document = room.document().clone();
        let senders: Vec<Option<(u64, u64)>> = batch
            .entries
            .iter()
            .map(|entry| if let From::Client { conn, joined, .. } = entry.from { Some((conn, joined)) } else { None })
            .collect();
        for entry in batch.entries {
            match entry.from {
                From::Client { conn, joined, counter, .. } => {
                    self.send_to(room, conn, joined, frame_for(&document, FrameKind::Ack, counter, ack_payload(seq).to_vec()));
                }
                From::Server(reply) | From::Restore(_, reply) => answer(reply, Ok(seq)),
            }
        }
        let Some(update) = frame_for(&document, FrameKind::Update, seq, merged.to_vec()) else { return };
        for (conn, joined) in room.members_before(seq) {
            if senders.iter().any(|sender| *sender != Some((conn.id, joined))) {
                room.deliver(&conn, joined, update.clone());
            }
        }
    }

    /// The compaction of `room` (spec 11.3), on the writer task between append calls: a checkpoint of the committed state
    /// from the store, and the log counters of the room start again.
    async fn compact(self: &Arc<Self>, room: Arc<Room>) {
        let Ok(database) = self.database() else { return };
        let (limits, budget) = (self.limits().read_limits.clone(), self.apply_budget().clone());
        let document = room.document().clone();
        let written = blocking(move || checkpoint(&database, &document, &limits, false, &budget, || {})).await;
        let (bytes, compacted) = match written {
            Ok(Ok(Some(done))) => done,
            Ok(Ok(None)) => return,
            _ => {
                tracing::warn!(code = "storage", "a compaction failed; the next commit tries again");
                return;
            }
        };
        let rooms = self.clone();
        let _ = blocking(move || {
            let mut work = room.work();
            // The counters of the store's transaction (M-5): a row transaction between the read and now is counted.
            (work.log_bytes, work.log_rows, work.checkpoint_bytes) = (compacted.log_bytes, compacted.log_rows, bytes);
            drop(work);
            rooms.count_checkpoint();
            rooms.notify_changed();
        })
        .await;
    }

    /// Starts the close of the open batch `id` of `room` at the end of its window, on the clock of the rooms.
    pub(crate) fn close_later(&self, room: &Arc<Room>, id: u64) {
        let at = self.now().saturating_add(self.limits().batch_window);
        let at_ms = i64::try_from(at.as_millis()).unwrap_or(i64::MAX);
        let wait = self.clock().sleep_until(at_ms);
        let (rooms, room) = (self.this(), Arc::downgrade(room));
        ferrobase_spawn::spawn(async move {
            wait.await;
            let (Some(rooms), Some(room)) = (rooms.upgrade(), room.upgrade()) else { return };
            let _ = blocking(move || rooms.close_batch(&room, id)).await;
        });
    }

    /// A server-code append (spec 15.1 `apply`): its own batch, closed at once.
    ///
    /// # Errors
    /// The [`ServerAppendError`] of the first check that refuses it, or of its commit.
    pub async fn server_append(&self, target: &DocTarget, update: Vec<u8>, options: AppendOptions) -> Result<u64, ServerAppendError> {
        let (rooms, room, _opener) = self.room_for_server(target).await?;
        let (reply, answered) = oneshot::channel();
        let held = room.clone();
        let refused = blocking(move || rooms.server_apply(&held, update, options, reply)).await.unwrap_or(Err(ServerAppendError::Storage));
        refused?;
        answered.await.unwrap_or(Err(ServerAppendError::Storage))
    }

    /// A restore outside a transaction (Task 7 fix round 6, I-2): the room builds `restore_update(committed, version)` on
    /// its committed state (loaded from the store at its last seq with the room's `server_id`) and applies the
    /// `ServerEdit` to its document with `YDoc::apply_server_edit`, in its own batch. One open server-edit batch for each
    /// room: while one is open, a second restore is `ServerAppendError::ServerBusy` at once (no wait).
    ///
    /// # Errors
    /// The [`ServerAppendError`] of the first check that refuses it, or of its commit.
    pub async fn server_restore(
        &self,
        target: &DocTarget,
        version_state: Vec<u8>,
        options: AppendOptions,
    ) -> Result<u64, ServerAppendError> {
        let (rooms, room, _opener) = self.room_for_server(target).await?;
        let (reply, answered) = oneshot::channel();
        let held = room.clone();
        let refused = blocking(move || rooms.server_restore_now(&held, &version_state, options, reply))
            .await
            .unwrap_or(Err(ServerAppendError::Storage));
        refused?;
        answered.await.unwrap_or(Err(ServerAppendError::Storage))
    }

    /// The notice of appends that a row transaction committed (ruling 14): the room loads its document again with
    /// `YDoc::load*` from the store (ruling 31 (f)); it never applies the new log rows with `YDoc::apply` or
    /// `YDoc::apply_server_edit`. It runs on the writer thread of the database, so it only queues the reloads for the
    /// Yjs writer task.
    pub fn store_notice(&self, appended: &[Appended]) {
        let notices = appended
            .iter()
            .filter_map(|appended| appended.outcome.as_ref().ok().map(|seq| (appended.document.clone(), Some(*seq))))
            .collect();
        self.push_notices(notices);
    }

    /// Sends the log rows `appended` of a row transaction to each member of `room`: they did not go through the room, so
    /// no member has them. A row that a checkpoint holds now goes as the full state, which a client merges. When the
    /// server cannot get the content, the document closes for each member with the code of the failure, so that the
    /// client opens it again and gets the content then (ruling 69).
    fn send_appended(&self, room: &Arc<Room>, appended: &[u64]) {
        if appended.is_empty() || room.members().is_empty() {
            return;
        }
        let fails = self.take_sent_load_fail();
        let gone = self.take_sent_load_gone();
        let loaded = match self.database() {
            _ if gone => Err(ServerAppendError::Gone),
            Ok(database) if !fails => database.yjs_load(room.document()).map_err(|failure| ServerAppendError::of_store(&failure)),
            _ => Err(ServerAppendError::Storage),
        };
        let loaded = match loaded {
            Ok(loaded) => loaded,
            Err(failure) => return self.close_members(room, failure),
        };
        for seq in appended {
            let row = loaded.log.iter().find(|(at, _)| at == seq).map(|(_, update)| update.clone());
            let payload = match row.map_or_else(|| self.copy_state(&loaded), Ok) {
                Ok(payload) => payload,
                Err(failure) => return self.close_members(room, failure),
            };
            let Some(frame) = frame_for(room.document(), FrameKind::Update, *seq, payload) else { return };
            for (conn, joined) in room.members_before(*seq) {
                room.deliver(&conn, joined, frame.clone());
            }
        }
    }

    /// Takes each member out of `room` and sends it `closed` with `code`: the connection keeps its socket and opens
    /// the document again.
    fn close_members(&self, room: &Arc<Room>, failure: ServerAppendError) {
        // A client keeps its recoverable work of a gone document only for `unknown_document`.
        let code = match failure {
            ServerAppendError::Gone => "unknown_document",
            other => other.code(),
        };
        tracing::warn!(code, "the members did not get the content of a transaction; the document closes for them");
        let Some(document) = ulid_bytes(room.document()) else { return };
        let message = "the server could not send the new content; open the document again";
        let closed = coded(FrameKind::Close, document, 0, code, message);
        for (conn, joined) in room.members() {
            if self.leave_member(conn.id, room.document(), Some(joined)) {
                conn.send(closed.clone());
            }
        }
    }

    /// Each open room loads again from the store (rulings 43 and 46): the entry point for a change of the rows of open
    /// documents outside the Yjs writes, such as a data step of a live migration. Each load reads the database id again.
    ///
    /// The cost (M-13): `Hub::on_raise` calls it at each raise (an operation that changed rows, a down, an uninstall, a
    /// `with_writer` closure that changed rows, a new database id). The writer task then loads each open room once, one
    /// after the other, and the Yjs commits wait meanwhile. A raise is rare (operations and migrations), and the hub
    /// cannot know which raise changed Yjs rows, so each raise reloads.
    pub fn reload_all(&self) {
        let notices = self.documents().into_iter().map(|document| (document, None)).collect();
        self.push_notices(notices);
    }

    /// The room of `target` for a call of server code: it opens the room when none is open (spec 11.1), and counts the
    /// call as an opener until the guard drops.
    async fn room_for_server(&self, target: &DocTarget) -> Result<(Arc<Rooms>, Arc<Room>, super::open::Opener<'_>), ServerAppendError> {
        let rooms = self.this().upgrade().ok_or(ServerAppendError::ServerBusy)?;
        let database = self.database().map_err(|_| ServerAppendError::Storage)?;
        let lookup = {
            let (database, target) = (database.clone(), target.clone());
            blocking(move || database.yjs_document_of(&target)).await.map_err(|_| ServerAppendError::Storage)?
        };
        let document = lookup.map_err(|failure| ServerAppendError::of_store(&failure))?.ok_or(ServerAppendError::Gone)?;
        let (room, loads) = self.enter(&document).map_err(|_| ServerAppendError::ServerBusy)?;
        let opener = super::open::Opener::new(self, room.clone());
        if loads {
            self.load_room(database, &room).await;
        } else {
            room.wait_loaded().await;
        }
        if room.opened().is_err() {
            self.drop_broken(&room);
            return Err(ServerAppendError::Storage);
        }
        Ok((rooms, room, opener))
    }

    /// Loads the room again first when the store holds a later sequence than the room (M-2): a row transaction committed
    /// and its store notice has not come yet.
    pub(super) fn reload_if_behind(&self, room: &Arc<Room>, work: &mut super::batch::Work) -> Result<(), ServerAppendError> {
        let database = self.database().map_err(|_| ServerAppendError::Storage)?;
        let stored = database.yjs_seq(room.document()).map_err(|failure| ServerAppendError::of_store(&failure))?;
        if stored > work.seq {
            self.rebuild(room, work);
        }
        Ok(())
    }

    /// The body of [`Rooms::server_append`], on a blocking thread: the checks, the apply and the batch.
    fn server_apply(
        &self,
        room: &Arc<Room>,
        update: Vec<u8>,
        options: AppendOptions,
        reply: oneshot::Sender<Result<u64, ServerAppendError>>,
    ) -> Result<(), ServerAppendError> {
        let opened = room.opened().map_err(|_| ServerAppendError::Storage)?;
        let scanned = opened.doc.scan(&update).map_err(|_| ServerAppendError::InvalidUpdate)?;
        let _weight = self.apply_budget().take(weight_of(scanned.scan())).ok_or(ServerAppendError::ServerBusy)?;
        let mut work = room.work();
        self.reload_if_behind(room, &mut work)?;
        let opened = room.opened().map_err(|_| ServerAppendError::Storage)?;
        if options.check_server_id {
            let vector = opened.doc.state_vector().map_err(|_| ServerAppendError::Storage)?;
            if has_new_blocks_of(&vector, scanned.scan(), opened.server_id).unwrap_or(true)
                || has_new_deletes_of(&vector, scanned.scan(), opened.server_id).unwrap_or(true)
            {
                return Err(ServerAppendError::InvalidUpdate);
            }
        }
        // A server append depends only on the committed state (fix round 6, M-1).
        if check_dependencies(&update, &work.committed_vector()).is_err() {
            return Err(ServerAppendError::InvalidUpdate);
        }
        let version = self.version_of(room, &options)?;
        self.count_decode();
        let refusal = match apply_with_roots(&opened.doc, &scanned) {
            Err(_) => {
                self.count_poison();
                Some(ServerAppendError::InvalidUpdate)
            }
            Ok(applied) if applied.pending => Some(ServerAppendError::InvalidUpdate),
            Ok(_) => self.over_state(&opened.doc, &mut work, scanned.scan(), len_of(&update)).then_some(ServerAppendError::TooLarge),
        };
        drop(scanned);
        if let Some(refusal) = refusal {
            self.rebuild(room, &mut work);
            return Err(refusal);
        }
        let entry = Entry { update, from: From::Server(Some(reply)) };
        self.push_server_batch(room, &mut work, entry, options, (version, None));
        Ok(())
    }

    /// The body of [`Rooms::server_restore`], on a blocking thread.
    fn server_restore_now(
        &self,
        room: &Arc<Room>,
        version_state: &[u8],
        options: AppendOptions,
        reply: oneshot::Sender<Result<u64, ServerAppendError>>,
    ) -> Result<(), ServerAppendError> {
        let database = self.database().map_err(|_| ServerAppendError::Storage)?;
        let mut work = room.work();
        if work.has_restore() {
            return Err(ServerAppendError::ServerBusy);
        }
        self.reload_if_behind(room, &mut work)?;
        let opened = room.opened().map_err(|_| ServerAppendError::Storage)?;
        let limits = self.limits().read_limits.clone();
        // The id that the build writes with: the store refuses the batch when the database has another one then (N-1).
        let database_id = database.database_id().map_err(|_| ServerAppendError::Storage)?;
        if server_client_id(database_id) != opened.server_id {
            return Err(ServerAppendError::Storage);
        }
        // The committed state, from the store with the room's server id (I-2); its load takes the apply weight of its
        // stored parts before it builds the document (ruling 32, M-7).
        let committed =
            load_document(&database, room.document(), &limits, Some(opened.server_id), Some(self.apply_budget())).map_err(|refusal| {
                if refusal == OpenRefusal::ServerBusy { ServerAppendError::ServerBusy } else { ServerAppendError::Storage }
            })?;
        let current_state = committed.doc.encode_state().map_err(|_| ServerAppendError::Storage)?;
        // The memory of the restore (Task 7 review M7) is taken from the apply budget before it starts.
        let _weight =
            self.apply_budget().take(restore_weight(&current_state, version_state, &limits)?).ok_or(ServerAppendError::ServerBusy)?;
        let version =
            YDoc::load_with_limits(opened.server_id, limits, Some(version_state), &[]).map_err(|_| ServerAppendError::InvalidUpdate)?;
        let edit = restore_update(&committed.doc, &version).map_err(|_| ServerAppendError::InvalidUpdate)?;
        let applied = opened.doc.apply_server_edit(&edit);
        let refusal = match applied {
            Err(_) => {
                self.count_poison();
                Some(ServerAppendError::InvalidUpdate)
            }
            Ok(()) => match opened.doc.has_pending() {
                Ok(false) => None,
                _ => Some(ServerAppendError::InvalidUpdate),
            },
        };
        if let Some(refusal) = refusal {
            self.rebuild(room, &mut work);
            return Err(refusal);
        }
        let entry = Entry { update: edit.bytes().to_vec(), from: From::Restore(edit, Some(reply)) };
        let before = VersionWrite { id: self.new_version_id(), state: current_state, kind: VersionKind::BeforeRestore, label: None };
        self.push_server_batch(room, &mut work, entry, options, (Some(before), Some(database_id)));
        Ok(())
    }

    /// The `before_apply` version of a server append with a label: a new id, the committed state from the store.
    fn version_of(&self, room: &Arc<Room>, options: &AppendOptions) -> Result<Option<VersionWrite>, ServerAppendError> {
        let Some(label) = options.version_label.clone() else { return Ok(None) };
        let database = self.database().map_err(|_| ServerAppendError::Storage)?;
        let opened = room.opened().map_err(|_| ServerAppendError::Storage)?;
        let committed =
            load_document(&database, room.document(), &self.limits().read_limits, Some(opened.server_id), Some(self.apply_budget()))
                .map_err(
                    |refusal| {
                        if refusal == OpenRefusal::ServerBusy { ServerAppendError::ServerBusy } else { ServerAppendError::Storage }
                    },
                )?;
        let state = committed.doc.encode_state().map_err(|_| ServerAppendError::Storage)?;
        Ok(Some(VersionWrite { id: self.new_version_id(), state, kind: VersionKind::BeforeApply, label: Some(label) }))
    }

    /// Puts the own batch of a server append or a restore at the end of the closed batches, and wakes the writer.
    fn push_server_batch(
        &self,
        room: &Arc<Room>,
        work: &mut super::batch::Work,
        entry: Entry,
        options: AppendOptions,
        (version, database_id): (Option<VersionWrite>, Option<u64>),
    ) {
        let source = options.source;
        let id = work.new_id();
        let bytes = entry.update.len();
        let server = ServerPart { source, expect_seq: options.expect_seq, version, database_id };
        work.closed.push_back(Batch { id, entries: vec![entry], bytes, server: Some(server) });
        sync_count(room, work);
        self.queue_room(room);
        self.count_server_batch();
    }
}

/// The apply weight of a restore of `version` over `current`: 4 times the current state, the version state, 100 bytes for
/// each struct of each state (the root kinds), and the state bytes.
pub(super) fn restore_weight(current: &[u8], version: &[u8], limits: &ReadLimits) -> Result<u64, ServerAppendError> {
    let structs = |state: &[u8]| scan_update(state, limits).map(|scan| scan.structs).map_err(|_| ServerAppendError::InvalidUpdate);
    let kinds = structs(current)?.saturating_add(structs(version)?);
    let kinds = kinds.saturating_mul(100);
    let bytes = len_of(current).saturating_mul(5).saturating_add(len_of(version).saturating_mul(2));
    Ok(bytes.saturating_add(kinds))
}

/// The store batch of `batch` of `document` with its merged update: a batch of clients names each distinct user.
fn append_of(document: &DocumentId, batch: &Batch, data: Vec<u8>) -> AppendBatch {
    match &batch.server {
        Some(server) => AppendBatch {
            document: document.clone(),
            data,
            source: server.source.clone(),
            expect_seq: server.expect_seq,
            version: server.version.clone(),
            database_id: server.database_id,
        },
        None => AppendBatch {
            document: document.clone(),
            data,
            source: client_source(batch),
            expect_seq: None,
            version: None,
            database_id: None,
        },
    }
}

/// The store source of a batch of clients: each distinct user, or the share of a batch of one share (spec 14.5). A batch
/// that mixes a share with any other sender cannot come (`Rooms::join_batch`); should one come, it has no user, and the
/// store refuses it (fail closed).
fn client_source(batch: &Batch) -> BatchSource {
    let mut users: Vec<ferrobase_data::User> = Vec::new();
    let mut share: Option<&ShareClaims> = None;
    let mut mixed = false;
    for entry in &batch.entries {
        match &entry.from {
            From::Client { who: Sender::User(user), .. } => {
                mixed |= share.is_some();
                if !users.iter().any(|seen| seen.id == user.id) {
                    users.push(user.clone());
                }
            }
            From::Client { who: Sender::Share(claims), .. } => {
                mixed |= !users.is_empty() || share.is_some_and(|seen| seen != claims.as_ref());
                share = Some(claims);
            }
            From::Server(_) | From::Restore(..) => mixed = true,
        }
    }
    match share {
        _ if mixed => BatchSource::Users(Vec::new()),
        Some(claims) => BatchSource::Share(Box::new(ferrobase_data::yjs::ShareSource {
            collection: claims.share.0.clone(),
            id: claims.share.1.clone(),
            document: claims.document.clone(),
            edit: claims.edit,
        })),
        None => BatchSource::Users(users),
    }
}

/// Sends the answer of a server append or a restore, when its caller still waits.
fn answer(reply: super::batch::Reply, result: Result<u64, ServerAppendError>) {
    if let Some(reply) = reply {
        let _ = reply.send(result);
    }
}
