//! The timers of the documents on the rooms' clock: one for each document, and a later start takes the place of the
//! earlier one. They are by document, not by room, so a timer outlives a park.
use std::{
    collections::HashMap,
    sync::{Mutex, Weak},
    time::Duration,
};

use ferrobase_data::yjs::DocumentId;
use tokio::task::AbortHandle;

use super::{Rooms, locked};

/// The running timers of one kind, by document.
#[derive(Default)]
pub(crate) struct Timers {
    last: u64,
    /// Each running timer: its number, its task and the time when it ends (ms from the Unix epoch).
    running: HashMap<DocumentId, (u64, AbortHandle, i64)>,
}

impl Timers {
    /// Starts the timer of `document` again: `ended` gets the number of the timer after `delay`. It needs a tokio
    /// runtime.
    pub(crate) fn start(
        timers: &Mutex<Timers>,
        rooms: &Rooms,
        document: &DocumentId,
        delay: Duration,
        ended: impl FnOnce(&Rooms, DocumentId, u64) + Send + 'static,
    ) {
        let at = rooms.now().saturating_add(delay);
        let at_ms = i64::try_from(at.as_millis()).unwrap_or(i64::MAX);
        let wait = rooms.clock().sleep_until(at_ms);
        let (held, id): (Weak<Rooms>, _) = (rooms.this(), document.clone());
        let mut timers = locked(timers);
        timers.last = timers.last.saturating_add(1);
        let number = timers.last;
        let task = ferrobase_spawn::spawn(async move {
            wait.await;
            if let Some(rooms) = held.upgrade() {
                ended(&rooms, id, number);
            }
        });
        if let Some((_, old, _)) = timers.running.insert(document.clone(), (number, task.abort_handle(), at_ms)) {
            old.abort();
        }
    }

    /// Stops the timer of `document`; true when one ran.
    pub(crate) fn stop(&mut self, document: &DocumentId) -> bool {
        self.running.remove(document).map(|(_, timer, _)| timer.abort()).is_some()
    }

    /// True when the timer `number` of `document` is the one that runs; it runs no more. False when a later start took
    /// its place.
    pub(crate) fn ended(&mut self, document: &DocumentId, number: u64) -> bool {
        let current = self.running.get(document).is_some_and(|(running, _, _)| *running == number);
        if current {
            self.running.remove(document);
        }
        current
    }

    /// True when a timer of `document` runs.
    pub(crate) fn runs(&self, document: &DocumentId) -> bool {
        self.running.contains_key(document)
    }

    /// True when a timer ends at `at_ms` or before it.
    pub(crate) fn ends_by(&self, at_ms: i64) -> bool {
        self.running.values().any(|(_, _, end)| *end <= at_ms)
    }

    /// The time when the timer of `document` ends.
    #[cfg(feature = "test-support")]
    pub(crate) fn deadline(&self, document: &DocumentId) -> Option<i64> {
        self.running.get(document).map(|(_, _, at_ms)| *at_ms)
    }
}
