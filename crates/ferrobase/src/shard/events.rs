//! The events that the orgs of a shard send to their supervisor (plan 9-1, Task 8, ruling 22). Each org has its own
//! queue: the supervisor seam of its packages (`PackageContext::supervisor`) adds to it, and the long poll
//! `GET /org/events` of the config socket takes from it. A poll gives each event one time, in order, and only the events
//! of its own org. The queue stays after the close of its org until a poll takes its last event, so that an event of the
//! stop (a `Release`) is not lost.
use std::{
    collections::VecDeque,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use ferrobase_packages::{Supervisor, SupervisorEvent};

use super::{
    OrgName, Shard, ShardCode, ShardError,
    protocol::{EVENTS_WAIT_MS, OrgEvent},
};

/// The longest wait of one long poll for an event (ruling 22), on the timer of the shard.
pub const EVENTS_WAIT: Duration = Duration::from_millis(EVENTS_WAIT_MS);

/// The most events that wait in the queue of one org. An org whose supervisor does not poll cannot fill the memory of
/// the shard: a later event is dropped, with a `warn` line.
const MAX_QUEUED: usize = 1024;

/// The queue of the events of one org.
pub(super) struct OrgEvents {
    org: OrgName,
    queue: Mutex<VecDeque<SupervisorEvent>>,
    /// The count of the events that came; a poll waits for a change.
    added: tokio::sync::watch::Sender<u64>,
}

impl OrgEvents {
    pub(super) fn new(org: OrgName) -> OrgEvents {
        OrgEvents { org, queue: Mutex::new(VecDeque::new()), added: tokio::sync::watch::Sender::new(0) }
    }

    /// Each event of the queue, in order; the queue is then empty.
    fn take(&self) -> Vec<SupervisorEvent> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).drain(..).collect()
    }

    /// True when no event waits.
    pub(super) fn is_empty(&self) -> bool {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }
}

impl Supervisor for OrgEvents {
    fn send(&self, event: SupervisorEvent) {
        {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.len() >= MAX_QUEUED {
                // The value of the event is not in the line: the supervisor gets the names from the org, not the log.
                tracing::warn!(event = "supervisor_event_dropped", org = %self.org, "the queue of the supervisor events of the org is full");
                return;
            }
            queue.push_back(event);
        }
        self.added.send_modify(|count| *count += 1);
    }
}

impl Shard {
    /// The long poll of the events of the org `org` (ruling 22): the events that wait, at once; else the events that
    /// come in [`EVENTS_WAIT`] on the timer of the shard, from the first one that comes; else none. Each event goes to one
    /// poll only, in the order that the org sent it.
    ///
    /// # Errors
    ///
    /// `not_open` for an org that is not open or opening and has no event that waits.
    pub async fn next_events(&self, org: &OrgName) -> Result<Vec<OrgEvent>, ShardError> {
        let Some(events) = self.inner.events_of(org) else {
            return Err(ShardError::new(ShardCode::NotOpen, format!("the org {org} is not open and has no event")));
        };
        // The receiver sees each event that comes after this line; one that came before it is in `take`.
        let mut added = events.added.subscribe();
        let mut taken = events.take();
        if taken.is_empty() {
            tokio::select! {
                // The sender lives as long as `events`.
                _ = added.changed() => {}
                () = self.inner.timer.sleep(EVENTS_WAIT) => {}
            }
            taken = events.take();
        }
        self.inner.forget_events(org);
        Ok(taken.into_iter().map(org_event).collect())
    }
}

/// The message of an event.
fn org_event(event: SupervisorEvent) -> OrgEvent {
    match event {
        SupervisorEvent::Claim { kind, value } => OrgEvent::Claim { kind, value },
        SupervisorEvent::Release { kind, value } => OrgEvent::Release { kind, value },
    }
}
