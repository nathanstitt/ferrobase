//! The events of an open org (plan 9-3, ruling 14; checklist 1, 10, 19, 22).
//!
//! An org claims and releases its own names through its shard: a Rust package sends `Claim` or `Release` (kinds
//! `hostname` and `mail-domain`) with `cx.supervisor()`, and the shard keeps them in the queue of the org. The open of
//! an org starts one long poll of `GET /org/events` for it ([`OrgEvents::poll`]), on its own connection; the open
//! owns the poll ([`EventPoll`]), and the close of the org stops it.
//!
//! The events are input from a less trusted process, so:
//!
//! - A `Claim` is only a request: it adds a `pending` row when the name rules and the limits of the org pass, and starts
//!   a check of the DNS proof at once. It never makes a row `verified` (only the proof does) and never takes a row of
//!   another org. A claim of an org that is hidden, archived or purging is refused.
//! - A `Release` removes a row only when the org of the event holds it.
//! - At most [`MAX_PER_WINDOW`] events of one org in [`RATE_WINDOW`] on the router's timer; the rest of an answer is
//!   dropped with one `warn`. An answer with `dropped` (the queue of the shard was full) gives one `warn`.
//! - An answer is at most 1 MiB (the client of the shard refuses a larger one; one `warn`, and its events are lost).
//! - No log line holds the text of an event: only its org, its known kind and the code of a refusal.
//!
//! Each change takes the org lock of the org (checklist 1), through [`Hostnames`] and [`MailDomains`].
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_shard_protocol::{EventsAnswer, OrgEvent};
use ferrobase_sync::time::Timer;
use tokio::{sync::watch, task::JoinHandle};

use crate::{
    hostnames::Hostnames,
    mail_domains::MailDomains,
    store::StoreError,
    supervise::{ShardHandle, client::ShardRefusal},
};

/// The most events of one org in [`RATE_WINDOW`] (9-3 ruling 14, checklist 19).
pub const MAX_PER_WINDOW: usize = 60;

/// The window of the rate limit of the events of one org: one minute.
pub const RATE_WINDOW: Duration = Duration::from_secs(60);

/// The wait on the router's timer after a failed poll, before the next one.
pub const POLL_RETRY: Duration = Duration::from_secs(5);

/// The kind of the events of a custom host name.
pub const KIND_HOSTNAME: &str = "hostname";

/// The kind of the events of a mail domain.
pub const KIND_MAIL_DOMAIN: &str = "mail-domain";

/// The events of the open orgs of the router: the long poll of each, and the rate limit of each org.
pub struct OrgEvents {
    timer: Arc<dyn Timer>,
    hostnames: Hostnames,
    domains: MailDomains,
    /// The times of the events of each org (by slug) that were taken in the last [`RATE_WINDOW`].
    rate: Mutex<HashMap<String, VecDeque<i64>>>,
    /// The count of the answers of the polls that were handled (also a failed poll).
    answers: watch::Sender<u64>,
    /// The count of the polls that run now.
    running: watch::Sender<usize>,
}

impl std::fmt::Debug for OrgEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgEvents").field("running", &*self.running.borrow()).finish_non_exhaustive()
    }
}

/// The long poll of the events of one open org. The open owns it: [`EventPoll::stop`] and the drop end its task.
#[derive(Debug, Default)]
pub struct EventPoll(Option<JoinHandle<()>>);

impl EventPoll {
    /// Ends the task of the poll (a request in flight is dropped: its connection closes).
    pub fn stop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Drop for EventPoll {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One poll in the count of [`OrgEvents`]: the drop of its task counts it down, also at an abort.
struct Running(Arc<OrgEvents>);

impl Running {
    fn new(events: Arc<OrgEvents>) -> Running {
        events.running.send_modify(|count| *count += 1);
        Running(events)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// The fixed text of a failed poll for its log line: the shard's own text is not logged.
fn failure_kind(error: &ShardRefusal) -> &'static str {
    match error {
        ShardRefusal::Refused { .. } => "refused",
        ShardRefusal::TooLarge => "too_large",
        ShardRefusal::TimedOut(_) => "timed_out",
        ShardRefusal::Unreachable(_) => "unreachable",
        ShardRefusal::BadAnswer(_) => "bad_answer",
    }
}

impl OrgEvents {
    /// The events over the host names `hostnames` and the mail domains `domains`, with the router's timer `timer`
    /// (the rate limit, the wait after a failed poll, and the time limit of each poll).
    #[must_use]
    pub fn new(timer: Arc<dyn Timer>, hostnames: Hostnames, domains: MailDomains) -> Arc<OrgEvents> {
        Arc::new(OrgEvents {
            timer,
            hostnames,
            domains,
            rate: Mutex::new(HashMap::new()),
            answers: watch::Sender::new(0),
            running: watch::Sender::new(0),
        })
    }

    /// Starts the long poll of the open org `slug` in the shard `handle`: one connection at a time, until the stop of
    /// the returned [`EventPoll`] or the end of the shard.
    #[must_use]
    pub fn poll(self: &Arc<Self>, slug: &str, handle: ShardHandle) -> EventPoll {
        let (running, events, slug) = (Running::new(Arc::clone(self)), Arc::clone(self), slug.to_owned());
        EventPoll(Some(ferrobase_spawn::spawn(async move {
            let _running = running;
            events.run(&slug, &handle).await;
        })))
    }

    /// Ends when at least `n` answers of polls were handled (a failed poll counts, before its wait).
    #[cfg(feature = "test-support")]
    pub async fn answers(&self, n: u64) {
        let mut answers = self.answers.subscribe();
        // The sender lives in `self`.
        let _ = answers.wait_for(|count| *count >= n).await;
    }

    /// The count of the polls that run now.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn running(&self) -> usize {
        *self.running.borrow()
    }

    /// Ends when at most `n` polls run.
    #[cfg(feature = "test-support")]
    pub async fn running_at_most(&self, n: usize) {
        let mut running = self.running.subscribe();
        // The sender lives in `self`.
        let _ = running.wait_for(|count| *count <= n).await;
    }

    /// The loop of the poll of `slug`.
    async fn run(&self, slug: &str, handle: &ShardHandle) {
        let client = handle.client(Arc::clone(&self.timer));
        loop {
            let answer = tokio::select! {
                biased;
                _ = handle.ended() => return,
                answer = client.events(slug) => answer,
            };
            let failed = match answer {
                Ok(answer) => {
                    self.apply(slug, answer).await;
                    false
                }
                Err(ShardRefusal::TooLarge) => {
                    tracing::warn!(org = %slug, "an answer of the events of the org is larger than 1 MiB; it is refused, and its events are lost");
                    true
                }
                Err(error) => {
                    tracing::warn!(org = %slug, failure = failure_kind(&error), "the poll of the events of the org failed; it polls again after a wait");
                    true
                }
            };
            // The wait is on the timer before the count goes up: a test that sees the count can move the clock.
            let wait = failed.then(|| self.timer.sleep(POLL_RETRY));
            self.answers.send_modify(|count| *count += 1);
            if let Some(wait) = wait {
                tokio::select! {
                    biased;
                    _ = handle.ended() => return,
                    () = wait => {}
                }
            }
        }
    }

    /// The events of one answer of `slug`: the rate limit, then each event in order. The checks that the claims start
    /// run at once (at most 8 lookups at once), and the answer ends after them.
    async fn apply(&self, slug: &str, answer: EventsAnswer) {
        if answer.dropped {
            tracing::warn!(org = %slug, "the shard dropped events of the org (its queue was full); the names of those events did not change");
        }
        let (taken, over) = self.admit(slug, answer.events);
        if over > 0 {
            tracing::warn!(org = %slug, dropped = over, "the org sent more than 60 events in a minute; the router drops the rest");
        }
        let mut checks = Vec::new();
        for event in taken {
            checks.extend(self.apply_one(slug, event).await);
        }
        for check in checks {
            // A check that stopped has its own line.
            let _ = check.await;
        }
    }

    /// The events of `events` that the rate limit of `slug` takes now, and the count of the rest.
    fn admit(&self, slug: &str, events: Vec<OrgEvent>) -> (Vec<OrgEvent>, usize) {
        let now = self.timer.now_ms();
        let window = i64::try_from(RATE_WINDOW.as_millis()).unwrap_or(i64::MAX);
        let mut rate = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
        let times = rate.entry(slug.to_owned()).or_default();
        while times.front().is_some_and(|at| now.saturating_sub(*at) >= window) {
            times.pop_front();
        }
        let mut taken = Vec::new();
        let mut over = 0;
        for event in events {
            if times.len() < MAX_PER_WINDOW {
                times.push_back(now);
                taken.push(event);
            } else {
                over += 1;
            }
        }
        if times.is_empty() {
            rate.remove(slug);
        }
        (taken, over)
    }

    /// One event of `slug`; a claim that added a row gives the task of its check.
    async fn apply_one(&self, slug: &str, event: OrgEvent) -> Option<JoinHandle<()>> {
        match event {
            OrgEvent::Claim { kind, value } => match kind.as_str() {
                KIND_HOSTNAME => match self.hostnames.claim(slug, &value).await {
                    Ok(Some(check)) => {
                        let hostnames = self.hostnames.clone();
                        Some(ferrobase_spawn::spawn(async move { hostnames.check_claimed(check).await }))
                    }
                    Ok(None) => None,
                    Err(code) => {
                        tracing::warn!(org = %slug, kind = KIND_HOSTNAME, code, "a claim of the org is refused; nothing changed");
                        None
                    }
                },
                KIND_MAIL_DOMAIN => match self.domains.claim(slug, &value).await {
                    Ok(Some(check)) => {
                        let domains = self.domains.clone();
                        Some(ferrobase_spawn::spawn(async move { domains.check_claimed(check).await }))
                    }
                    Ok(None) => None,
                    Err(code) => {
                        tracing::warn!(org = %slug, kind = KIND_MAIL_DOMAIN, code, "a claim of the org is refused; nothing changed");
                        None
                    }
                },
                _ => {
                    unknown_kind(slug, &kind);
                    None
                }
            },
            OrgEvent::Release { kind, value } => {
                match kind.as_str() {
                    KIND_HOSTNAME => released(slug, KIND_HOSTNAME, self.hostnames.release_claim(slug, &value).await),
                    KIND_MAIL_DOMAIN => released(slug, KIND_MAIL_DOMAIN, self.domains.release_claim(slug, &value).await),
                    _ => unknown_kind(slug, &kind),
                }
                None
            }
        }
    }
}

/// The line of an event of `slug` with an unknown kind (its text is not logged, only its length).
fn unknown_kind(slug: &str, kind: &str) {
    tracing::warn!(org = %slug, kind_bytes = kind.len(), "an event of the org has an unknown kind; it is ignored");
}

/// The line of a release of `slug` of the kind `kind`.
fn released(slug: &str, kind: &'static str, result: Result<bool, StoreError>) {
    match result {
        Ok(true) => tracing::info!(org = %slug, kind, "the org released a name; its row is removed"),
        Ok(false) => tracing::info!(org = %slug, kind, "the org released a name that it does not hold; nothing changed"),
        Err(error) => tracing::error!(org = %slug, kind, error = %error, "a release of the org cannot be written"),
    }
}
