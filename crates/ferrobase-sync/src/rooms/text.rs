//! The derived search text of a document (spec 2d section 17; plan 2d-3 Task 14). After an append to a document whose
//! `yjs` field has `text`, a timer of `yjs.textDelayMs` on the rooms' clock starts; a later append starts it again. When
//! it ends, and at park, the Yjs writer task writes the text of the committed state (ruling 47: never the room's
//! document, which also holds batches with no commit) into the derived field.
//!
//! The timers are by document, not by room, so a timer outlives a park and an append of a row transaction needs no room.
use std::sync::Arc;

use ferrobase_data::{
    Authority, Database, FieldType, Op, Schema, Value, YjsText,
    yjs::{DocTarget, DocumentId, StoreError},
};
use ferrobase_yjs::{ReadLimits, extract_text};

use super::{
    Room, Rooms,
    compact::{ApplyBudget, committed_copy},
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

/// Writes the text of the committed state of `document` into its derived field, when an append came after the last write:
/// one update of the row and then the mark, or only the mark when the field holds that text already. False when the
/// document has no derived text, or its row is gone. It runs on the Yjs writer task only, so two writes of one document
/// never cross.
fn write(database: &Database, document: &DocumentId, limits: &ReadLimits, budget: &Arc<ApplyBudget>) -> Result<bool, StoreError> {
    let target = database.yjs_target(document)?;
    let schema = database.schema();
    let Some(option) = text_option(&schema, &target) else { return Ok(false) };
    let loaded = database.yjs_load(document)?;
    let seq = loaded.seq;
    if seq <= loaded.text_seq {
        return Ok(false);
    }
    let (doc, _weight) = committed_copy(loaded, limits, budget)?;
    let text = extract_text(&doc, &option.from).map_err(|_| StoreError::Storage("the text of the document does not read".into()))?;
    let row = database
        .get_record(&Authority::Full, &target.collection, &target.record)
        .map_err(|failure| StoreError::Storage(failure.to_string()))?;
    let Some(row) = row else { return Ok(false) };
    let same = match row.get(&option.field) {
        Some(Value::Text(stored)) => *stored == text,
        // A field with no value holds the empty text.
        _ => text.is_empty(),
    };
    if !same {
        let set = [(option.field.clone(), Value::Text(text))].into_iter().collect();
        let update = Op::Update { collection: target.collection.clone(), id: target.record.clone(), set };
        database.system_write(vec![update], |_| Ok(())).map_err(|failure| StoreError::Storage(failure.to_string()))?;
    }
    database.yjs_mark_text(document, seq)?;
    Ok(true)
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

    /// Starts the text timer of `document` again. It needs a tokio runtime.
    pub(crate) fn arm_text(&self, document: &DocumentId) {
        let at = self.now().saturating_add(self.limits().text_delay);
        let wait = self.clock().sleep_until(i64::try_from(at.as_millis()).unwrap_or(i64::MAX));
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
        if let Some((_, old)) = timers.running.insert(document.clone(), (number, task.abort_handle())) {
            old.abort();
        }
    }

    /// Stops the text timer of `document`: its text is written now.
    pub(crate) fn cancel_text(&self, document: &DocumentId) {
        if let Some((_, timer)) = locked(&self.text_timers).running.remove(document) {
            timer.abort();
        }
    }

    /// The timer `number` of `document` has ended: the writer writes the text, unless a later timer took its place.
    fn text_due(&self, document: DocumentId, number: u64) {
        {
            let mut timers = locked(&self.text_timers);
            if timers.running.get(&document).is_none_or(|(running, _)| *running != number) {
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
        match blocking(move || write(&database, &id, &limits, &budget)).await {
            Ok(Ok(false)) => return,
            Ok(Ok(true)) => {}
            // A full apply budget or a stop round: the text waits its delay again.
            Ok(Err(StoreError::Busy)) => self.arm_text(&document),
            Ok(Err(failure)) => {
                tracing::warn!(code = failure.code(), "the text of a document was not written; its next append tries again");
            }
            Err(_) => tracing::warn!(code = "storage", "the text pass of a document failed; its next append tries again"),
        }
        self.count_text_pass();
    }
}

/// The running text timers, by document, each with its number.
#[derive(Default)]
pub(crate) struct TextTimers {
    last: u64,
    running: std::collections::HashMap<DocumentId, (u64, tokio::task::AbortHandle)>,
}
