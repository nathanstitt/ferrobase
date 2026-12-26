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
    protocol::{EVENTS_WAIT_MS, EventsAnswer, OrgEvent},
};

/// The longest wait of one long poll for an event (ruling 22), on the timer of the shard.
pub const EVENTS_WAIT: Duration = Duration::from_millis(EVENTS_WAIT_MS);

/// The most events that wait in the queue of one org. An org whose supervisor does not poll cannot fill the memory of
/// the shard: a later event is dropped, with a `warn` line, and the next answer says `dropped` (the Task 8 ruling of
/// minor 3), so that the supervisor reads the names of the org again.
const MAX_QUEUED: usize = 1024;

/// The events that wait, and the mark of an event that the cap dropped since the last take.
#[derive(Default)]
struct Queued {
    events: VecDeque<SupervisorEvent>,
    dropped: bool,
}

/// The queue of the events of one org.
pub(super) struct OrgEvents {
    org: OrgName,
    queue: Mutex<Queued>,
    /// The count of the events that came; a poll waits for a change.
    added: tokio::sync::watch::Sender<u64>,
}

impl OrgEvents {
    pub(super) fn new(org: OrgName) -> OrgEvents {
        OrgEvents { org, queue: Mutex::new(Queued::default()), added: tokio::sync::watch::Sender::new(0) }
    }

    /// Each event of the queue, in order, and true when the cap dropped an event since the last take; the queue is then
    /// empty and the mark is off.
    fn take(&self) -> EventsAnswer {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let events = queue.events.drain(..).map(org_event).collect();
        EventsAnswer { events, dropped: std::mem::take(&mut queue.dropped) }
    }

    /// True when no event waits and no drop is to be told.
    pub(super) fn is_empty(&self) -> bool {
        let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.events.is_empty() && !queue.dropped
    }
}

impl Supervisor for OrgEvents {
    fn send(&self, event: SupervisorEvent) {
        {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.events.len() >= MAX_QUEUED {
                queue.dropped = true;
                // The value of the event is not in the line: the supervisor gets the names from the org, not the log.
                tracing::warn!(event = "supervisor_event_dropped", org = %self.org, "the queue of the supervisor events of the org is full");
                return;
            }
            queue.events.push_back(event);
        }
        self.added.send_modify(|count| *count += 1);
    }
}

impl Shard {
    /// The long poll of the events of the org `org` (ruling 22): the events that wait, at once; else the events that
    /// come in [`EVENTS_WAIT`] on the timer of the shard, from the first one that comes, or until the stop of the shard
    /// ends; else none. Each event goes to one
    /// poll only, in the order that the org sent it. `dropped` is true when the cap of the queue dropped an event since
    /// the last poll. Delivery is at most once: the events leave the queue before the answer is written.
    ///
    /// # Errors
    ///
    /// `not_open` for an org that is not open or opening and has no event that waits.
    pub async fn next_events(&self, org: &OrgName) -> Result<EventsAnswer, ShardError> {
        let Some(events) = self.inner.events_of(org) else {
            return Err(ShardError::new(ShardCode::NotOpen, format!("the org {org} is not open and has no event")));
        };
        // The receiver sees each event that comes after this line; one that came before it is in `take`.
        let mut added = events.added.subscribe();
        let mut taken = events.take();
        if taken.events.is_empty() && !taken.dropped {
            tokio::select! {
                // The sender lives as long as `events`.
                _ = added.changed() => {}
                () = self.inner.timer.sleep(EVENTS_WAIT) => {}
                () = self.stopped() => {}
            }
            taken = events.take();
        }
        self.inner.forget_events(org);
        Ok(taken)
    }
}

/// The message of an event.
fn org_event(event: SupervisorEvent) -> OrgEvent {
    match event {
        SupervisorEvent::Claim { kind, value } => OrgEvent::Claim { kind, value },
        SupervisorEvent::Release { kind, value } => OrgEvent::Release { kind, value },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(value: usize) -> SupervisorEvent {
        SupervisorEvent::Claim { kind: "mail-domain".to_string(), value: format!("d{value}.example") }
    }

    /// The Task 8 ruling of minor 3: past the cap, an event is dropped and the next take says `dropped`, one time. The
    /// twin: a take with no drop says `dropped: false`. Mutation: no mark at the cap gives `dropped: false`.
    #[test]
    fn a_full_queue_marks_the_next_answer_dropped() {
        let events = OrgEvents::new(OrgName::parse("acme").unwrap());
        events.send(claim(0));
        let first = events.take();
        assert_eq!((first.events.len(), first.dropped), (1, false));
        for value in 0..=MAX_QUEUED {
            events.send(claim(value));
        }
        assert!(!events.is_empty());
        let full = events.take();
        assert_eq!(full.events.len(), MAX_QUEUED);
        assert_eq!(full.events.last(), Some(&org_event(claim(MAX_QUEUED - 1))), "the newest event is the one dropped");
        assert!(full.dropped, "the answer after a drop says dropped");
        let next = events.take();
        assert_eq!((next.events.len(), next.dropped), (0, false), "the mark is told one time");
        assert!(events.is_empty());
    }
}
