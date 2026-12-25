//! The derived search text of a document (spec 2d section 17; plan 2d-3 Task 14). After an append to a document whose
//! `yjs` field has `text`, a timer of `yjs.textDelayMs` on the rooms' clock starts; a later append starts it again. When
//! it ends, and at park, the Yjs writer task writes the text of the committed state (ruling 47: never the room's
//! document, which also holds batches with no commit) into the derived field.
//!
//! The timers are by document, not by room, so a timer outlives a park and an append of a row transaction needs no room.
use std::{sync::Arc, time::Duration};

use ferrobase_data::{
    Authority, CollectionName, Database, FieldType, Op, QueryError, Schema, Value, WriteError, YjsText,
    yjs::{DocTarget, DocumentId, StoreError},
};
use ferrobase_yjs::{ReadLimits, extract_text};

use super::{
    Room, Rooms,
    compact::{ApplyBudget, committed_copy, weight_of_load},
    locked,
};
use crate::server::blocking;

/// The `text` option of the field of `target`, when the schema has one.
fn text_option<'a>(schema: &'a Schema, target: &DocTarget) -> Option<&'a YjsText> {
    match &schema.collections.get(&target.collection)?.fields.get(&target.field)?.field_type {
        FieldType::Yjs(options) => options.text.as_ref(),
        _ => None,
    }
}

/// Why a text pass did not write.
enum TextFailure {
    /// Something is busy (the apply budget, a stop round, the hook runtimes): the pass runs again after the delay.
    Busy,
    /// The document went with its row.
    Gone,
    /// The stored parts of the document weigh more than the whole apply budget: no later pass of this state can run.
    TooHeavy,
    /// Another failure, with its error code. The next append or park tries again.
    Failed(&'static str),
}

impl From<StoreError> for TextFailure {
    fn from(failure: StoreError) -> TextFailure {
        match failure {
            StoreError::Busy => TextFailure::Busy,
            StoreError::UnknownDocument(_) => TextFailure::Gone,
            other => TextFailure::Failed(other.code()),
        }
    }
}

impl From<QueryError> for TextFailure {
    fn from(failure: QueryError) -> TextFailure {
        match failure {
            QueryError::Stopped => TextFailure::Busy,
            other => TextFailure::Failed(other.code()),
        }
    }
}

impl From<WriteError> for TextFailure {
    fn from(failure: WriteError) -> TextFailure {
        match failure {
            WriteError::Busy => TextFailure::Busy,
            other => TextFailure::Failed(other.code()),
        }
    }
}

/// Writes the text of the committed state of `document` into its derived field, when an append came after the last write:
/// one update of the row and then the mark, or only the mark when the field holds that text already. It does nothing for
/// a document with no derived text, or whose row is gone. It runs on the Yjs writer task only, so two writes of one
/// document never cross.
fn write(
    database: &Database,
    document: &DocumentId,
    limits: &ReadLimits,
    budget: &Arc<ApplyBudget>,
    busy: bool,
) -> Result<(), TextFailure> {
    let state = database.yjs_text_state(document)?;
    // The marks first: a document with no new append is not loaded.
    if state.seq <= state.text_seq {
        return Ok(());
    }
    let schema = database.schema();
    let target = state.target;
    let Some(option) = text_option(&schema, &target) else { return Ok(()) };
    let loaded = database.yjs_load(document)?;
    let seq = loaded.seq;
    if weight_of_load(&loaded, limits) > budget.limit() {
        return Err(TextFailure::TooHeavy);
    }
    let (doc, _weight) = committed_copy(loaded, limits, budget)?;
    let text = extract_text(&doc, &option.from).map_err(|_| TextFailure::Failed("invalid_update"))?;
    let Some(row) = database.get_record(&Authority::Full, &target.collection, &target.record)? else { return Ok(()) };
    let same = match row.get(&option.field) {
        Some(Value::Text(stored)) => *stored == text,
        // A field with no value holds the empty text.
        _ => text.is_empty(),
    };
    if !same {
        let set = [(option.field.clone(), Value::Text(text))].into_iter().collect();
        let update = Op::Update { collection: target.collection.clone(), id: target.record.clone(), set };
        if busy {
            return Err(WriteError::Busy.into());
        }
        database.system_write(vec![update], |_| Ok(()))?;
    }
    database.yjs_mark_text(document, seq)?;
    Ok(())
}

/// The fields of the schema whose `yjs` documents write their text into a row field.
pub(crate) fn text_fields(schema: &Schema) -> Vec<(CollectionName, String)> {
    schema
        .collections
        .iter()
        .flat_map(|(collection, spec)| {
            spec.fields.iter().filter_map(move |(name, field)| match &field.field_type {
                FieldType::Yjs(options) if options.text.is_some() => Some((collection.clone(), name.clone())),
                _ => None,
            })
        })
        .collect()
}

impl Rooms {
    /// Starts the text timer of the document of `room` again, when its field writes its text into a row field.
    pub(crate) fn arm_room_text(&self, room: &Arc<Room>) {
        let Ok(database) = self.database() else { return };
        let Ok(opened) = room.opened() else { return };
        if text_option(&database.schema(), &opened.target).is_some() {
            self.arm_text(room.document());
        }
    }

    /// The end of one text delay from now, and the wait until it.
    fn text_wait(&self) -> (Duration, impl Future<Output = ()> + Send + use<>) {
        let at = self.now().saturating_add(self.limits().text_delay);
        (at, self.clock().sleep_until(i64::try_from(at.as_millis()).unwrap_or(i64::MAX)))
    }

    /// Starts the text timer of `document` again. It needs a tokio runtime.
    pub(crate) fn arm_text(&self, document: &DocumentId) {
        let (at, wait) = self.text_wait();
        let (rooms, id) = (self.this(), document.clone());
        let mut timers = locked(&self.text_timers);
        timers.last = timers.last.saturating_add(1);
        let number = timers.last;
        let task = ferrobase_spawn::spawn(async move {
            wait.await;
            if let Some(rooms) = rooms.upgrade() {
                rooms.text_due(id, number);
            }
        });
        let at_ms = i64::try_from(at.as_millis()).unwrap_or(i64::MAX);
        if let Some((_, old, _)) = timers.running.insert(document.clone(), (number, task.abort_handle(), at_ms)) {
            old.abort();
        }
        drop(timers);
        self.notify_changed();
    }

    /// Stops the text timer of `document`: its text is written now.
    pub(crate) fn cancel_text(&self, document: &DocumentId) {
        if let Some((_, timer, _)) = locked(&self.text_timers).running.remove(document) {
            timer.abort();
        }
    }

    /// The timer `number` of `document` has ended: the writer writes the text, unless a later timer took its place.
    fn text_due(&self, document: DocumentId, number: u64) {
        {
            let mut timers = locked(&self.text_timers);
            if timers.running.get(&document).is_none_or(|(running, _, _)| *running != number) {
                return;
            }
            timers.running.remove(&document);
        }
        locked(&self.texts).push(document);
        self.wake.notify_one();
    }

    /// The documents whose text the writer writes now.
    pub(crate) fn take_texts(&self) -> Vec<DocumentId> {
        std::mem::take(&mut *locked(&self.texts))
    }

    /// One text pass of `document`, on the writer task.
    pub(crate) async fn write_text(&self, document: DocumentId) {
        let Ok(database) = self.database() else { return };
        let (limits, budget, id) = (self.limits().read_limits.clone(), self.apply_budget().clone(), document.clone());
        let busy = self.take_text_write_busy();
        let written = blocking(move || write(&database, &id, &limits, &budget, busy)).await;
        let code = match written {
            Ok(Ok(())) => None,
            Ok(Err(TextFailure::Busy)) => {
                self.arm_text(&document);
                None
            }
            Ok(Err(TextFailure::Gone)) => {
                self.cancel_text(&document);
                None
            }
            Ok(Err(TextFailure::TooHeavy)) => Some("document_too_large"),
            Ok(Err(TextFailure::Failed(code))) => Some(code),
            Err(_) => Some("server_error"),
        };
        if let Some(code) = code {
            // The id and the code only: no text and no user data (ruling 64).
            tracing::warn!(
                parent: None,
                document = %document.as_str(),
                code,
                "the text of a document was not written; its next append or park tries again"
            );
        }
        self.count_text_pass();
    }

    /// Queues the pass of a document whose text is behind its appends and that has no timer (ruling 63): a stop during
    /// the delay lost it.
    pub(crate) fn queue_stale_text(&self, document: &DocumentId) {
        if locked(&self.text_timers).running.contains_key(document) {
            return;
        }
        locked(&self.texts).push(document.clone());
        self.wake.notify_one();
    }

    /// Queues each document whose text is behind its appends: the start of the server, on the writer task (ruling 63).
    pub(crate) async fn queue_stale_texts(&self) {
        let Ok(database) = self.database() else { return };
        let busy = self.take_stale_scan_busy();
        let stale = blocking(move || {
            if busy {
                return Err(StoreError::Busy);
            }
            database.yjs_stale_texts(&text_fields(&database.schema()))
        })
        .await;
        match stale {
            Ok(Ok(documents)) => documents.iter().for_each(|document| self.queue_stale_text(document)),
            Ok(Err(StoreError::Busy)) => {
                // Ruling 65: tried again after the text delay. The wait starts before the failure is counted, so that
                // a test that moves its clock after the count ends it.
                let wait = self.text_wait().1;
                let rooms = self.this();
                ferrobase_spawn::spawn(async move {
                    wait.await;
                    if let Some(rooms) = rooms.upgrade() {
                        rooms.write_stale_texts();
                    }
                });
                self.count_stale_scan_fail();
            }
            _ => tracing::warn!(code = "storage", "the documents with old text were not read; each one is written at its next open"),
        }
    }
}

#[cfg(feature = "test-support")]
impl Rooms {
    /// The time when the text timer of `document` ends (ms from the Unix epoch), when one runs.
    #[must_use]
    pub fn text_deadline(&self, document: &DocumentId) -> Option<i64> {
        locked(&self.text_timers).running.get(document).map(|(_, _, at_ms)| *at_ms)
    }
}

/// The running text timers, by document.
#[derive(Default)]
pub(crate) struct TextTimers {
    last: u64,
    /// Each running timer: its number, its task and the time when it ends (ms from the Unix epoch).
    running: std::collections::HashMap<DocumentId, (u64, tokio::task::AbortHandle, i64)>,
}
