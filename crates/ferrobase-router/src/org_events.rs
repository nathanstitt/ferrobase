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
//!   dropped with a `warn`. An answer with `dropped` (the queue of the shard was full) gives a `warn`. Each of the two
//!   warns comes at most one time for each org in [`RATE_WINDOW`].
//! - The next poll of an org starts [`POLL_GAP`] or more after the start of the last one: a shard that answers at once
//!   does not make the router poll in a hot loop.
//! - At most one check that a claim started runs for each org (two lookups); a further claim adds its `pending` row,
//!   and the check loop checks it later.
//! - An answer is at most 1 MiB (the client of the shard refuses a larger one; one `warn`, and its events are lost).
//! - Each event is applied on a task of its own, so a close of the org, which stops the poll, does not cut it between
//!   the commit of its change and its refresh. The events that the poll did not start yet are lost with the close.
//! - No log line holds the text of an event: only its org, its known kind and the code of a refusal.
//!
//! Each change takes the org lock of the org (checklist 1), through [`Hostnames`] and [`MailDomains`].
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_shard_protocol::{EventsAnswer, OrgEvent};
use ferrobase_sync::time::Timer;
use tokio::{sync::watch, task::JoinHandle};

use crate::{
    hostnames::{ClaimCheck, Hostnames},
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

/// The least time between the starts of two polls of one org, on the router's timer: a shard that answers at once
/// does not make the router poll in a hot loop.
pub const POLL_GAP: Duration = Duration::from_secs(1);

/// The kind of the events of a custom host name.
pub const KIND_HOSTNAME: &str = "hostname";

/// The kind of the events of a mail domain.
pub const KIND_MAIL_DOMAIN: &str = "mail-domain";

/// The events of the open orgs of the router: the long poll of each, and the rate limit of each org.
pub struct OrgEvents {
    timer: Arc<dyn Timer>,
    hostnames: Hostnames,
    domains: MailDomains,
    /// The rate state of each org (by slug).
    rate: Mutex<HashMap<String, OrgRate>>,
    /// The orgs (by slug) with a check in flight that a claim started.
    checking: Arc<Mutex<HashSet<String>>>,
    /// The count of the answers of the polls that were handled (also a failed poll).
    answers: watch::Sender<u64>,
    /// The count of the polls that run now.
    running: watch::Sender<usize>,
    /// The count of the waits of [`POLL_GAP`] that started.
    gaps: watch::Sender<u64>,
    /// The count of the claims whose check did not start, as a check of the same org ran.
    skipped: watch::Sender<u64>,
}

impl std::fmt::Debug for OrgEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgEvents").field("running", &*self.running.borrow()).finish_non_exhaustive()
    }
}

/// The rate state of one org: the times of the events taken in the last [`RATE_WINDOW`], and the times of the last
/// warns.
#[derive(Debug, Default)]
struct OrgRate {
    times: VecDeque<i64>,
    over_warned: Option<i64>,
    dropped_warned: Option<i64>,
}

/// The warns of one answer that are due.
#[derive(Debug, Clone, Copy)]
struct Warns {
    over: bool,
    dropped: bool,
}

/// True when no warn of its kind came in the last `window` before `now`; then `last` becomes `now`.
fn due(last: &mut Option<i64>, now: i64, window: i64) -> bool {
    if last.is_some_and(|at| now.saturating_sub(at) < window) {
        return false;
    }
    *last = Some(now);
    true
}

/// A row that a claim added, to check.
enum Check {
    Hostname(ClaimCheck),
    MailDomain(ClaimCheck),
}

/// The place of the one claim check of an org: its drop (also at an abort) frees the place.
struct CheckGuard {
    checking: Arc<Mutex<HashSet<String>>>,
    slug: String,
}

impl CheckGuard {
    /// The place of `slug`, or `None` when a check of `slug` holds it.
    fn take(checking: &Arc<Mutex<HashSet<String>>>, slug: &str) -> Option<CheckGuard> {
        let inserted = checking.lock().unwrap_or_else(PoisonError::into_inner).insert(slug.to_owned());
        inserted.then(|| CheckGuard { checking: Arc::clone(checking), slug: slug.to_owned() })
    }
}

impl Drop for CheckGuard {
    fn drop(&mut self) {
        self.checking.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.slug);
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
            checking: Arc::new(Mutex::new(HashSet::new())),
            answers: watch::Sender::new(0),
            running: watch::Sender::new(0),
            gaps: watch::Sender::new(0),
            skipped: watch::Sender::new(0),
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

    /// The count of the waits of [`POLL_GAP`] that started. A wait starts before the count of the answers goes up, so
    /// a test that sees a new answer and a new wait can move the clock by [`POLL_GAP`].
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn gap_count(&self) -> u64 {
        *self.gaps.borrow()
    }

    /// Ends when at least `n` claims did not start their check, as a check of the same org ran.
    #[cfg(feature = "test-support")]
    pub async fn skipped_checks(&self, n: u64) {
        let mut skipped = self.skipped.subscribe();
        // The sender lives in `self`.
        let _ = skipped.wait_for(|count| *count >= n).await;
    }

    /// Ends when at most `n` polls run.
    #[cfg(feature = "test-support")]
    pub async fn running_at_most(&self, n: usize) {
        let mut running = self.running.subscribe();
        // The sender lives in `self`.
        let _ = running.wait_for(|count| *count <= n).await;
    }

    /// The loop of the poll of `slug`.
    async fn run(self: &Arc<Self>, slug: &str, handle: &ShardHandle) {
        let client = handle.client(Arc::clone(&self.timer));
        let gap = i64::try_from(POLL_GAP.as_millis()).unwrap_or(i64::MAX);
        let window = i64::try_from(RATE_WINDOW.as_millis()).unwrap_or(i64::MAX);
        // One `warn` in a minute for the failed polls, with the count of the failures since the line before it.
        let mut warned = None;
        let mut failures = 0_u64;
        loop {
            let started = self.timer.now_ms();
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
                    failures += 1;
                    if due(&mut warned, self.timer.now_ms(), window) {
                        tracing::warn!(org = %slug, failure = failure_kind(&error), failures, "the poll of the events of the org failed; it polls again after a wait (one warn in a minute)");
                        failures = 0;
                    }
                    true
                }
            };
            // The wait is on the timer before the count goes up: a test that sees the count can move the clock. A failed
            // poll waits POLL_RETRY; else the next poll starts POLL_GAP or more after the start of this one.
            let left = started.saturating_add(gap).saturating_sub(self.timer.now_ms());
            let wait = if failed {
                Some(self.timer.sleep(POLL_RETRY))
            } else if left > 0 {
                self.gaps.send_modify(|count| *count += 1);
                Some(self.timer.sleep(Duration::from_millis(u64::try_from(left).unwrap_or(0))))
            } else {
                None
            };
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
    async fn apply(self: &Arc<Self>, slug: &str, answer: EventsAnswer) {
        let (taken, over, warn) = self.admit(slug, answer.events, answer.dropped);
        if warn.dropped {
            tracing::warn!(org = %slug, "the shard dropped events of the org (its queue was full); the names of those events did not change");
        }
        if warn.over {
            tracing::warn!(org = %slug, dropped = over, "the org sent more than 60 events in a minute; the router drops the rest (one warn in a minute)");
        }
        let mut checks = Vec::new();
        for event in taken {
            // On a task of its own: a close of the org, which stops this poll, does not cut an event between the commit
            // of its change and its refresh.
            let (events, owned) = (Arc::clone(self), slug.to_owned());
            let applied = ferrobase_spawn::spawn(async move { events.apply_one(&owned, event).await });
            let check = match applied.await {
                Ok(check) => check,
                Err(error) => {
                    tracing::error!(org = %slug, panicked = error.is_panic(), "an event of the org was not applied");
                    None
                }
            };
            let Some(check) = check else { continue };
            checks.extend(self.start_check(slug, check));
        }
        for check in checks {
            // A check that stopped has its own line.
            let _ = check.await;
        }
    }

    /// Starts the check of a row that a claim of `slug` added, when no check that a claim of `slug` started runs (review
    /// M5: at most two lookups in flight for the claims of one org). Else the row stays `pending`, and the check loop
    /// checks it later.
    fn start_check(&self, slug: &str, check: Check) -> Option<JoinHandle<()>> {
        let guard = CheckGuard::take(&self.checking, slug);
        let Some(guard) = guard else {
            self.skipped.send_modify(|count| *count += 1);
            return None;
        };
        let (hostnames, domains) = (self.hostnames.clone(), self.domains.clone());
        Some(ferrobase_spawn::spawn(async move {
            let _guard = guard;
            match check {
                Check::Hostname(check) => hostnames.check_claimed(check).await,
                Check::MailDomain(check) => domains.check_claimed(check).await,
            }
        }))
    }

    /// The events of `events` that the rate limit of `slug` takes now, the count of the rest, and the warns that are
    /// due: at most one warn of each kind for each org in [`RATE_WINDOW`] (`dropped` is the mark of the answer).
    fn admit(&self, slug: &str, events: Vec<OrgEvent>, dropped: bool) -> (Vec<OrgEvent>, usize, Warns) {
        let now = self.timer.now_ms();
        let window = i64::try_from(RATE_WINDOW.as_millis()).unwrap_or(i64::MAX);
        let mut rate = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
        let org = rate.entry(slug.to_owned()).or_default();
        while org.times.front().is_some_and(|at| now.saturating_sub(*at) >= window) {
            org.times.pop_front();
        }
        let mut taken = Vec::new();
        let mut over = 0;
        for event in events {
            if org.times.len() < MAX_PER_WINDOW {
                org.times.push_back(now);
                taken.push(event);
            } else {
                over += 1;
            }
        }
        let warns = Warns {
            over: over > 0 && due(&mut org.over_warned, now, window),
            dropped: dropped && due(&mut org.dropped_warned, now, window),
        };
        let quiet = |at: Option<i64>| at.is_none_or(|at| now.saturating_sub(at) >= window);
        if org.times.is_empty() && quiet(org.over_warned) && quiet(org.dropped_warned) {
            rate.remove(slug);
        }
        (taken, over, warns)
    }

    /// One event of `slug`; a claim that added a row gives the row to check.
    async fn apply_one(&self, slug: &str, event: OrgEvent) -> Option<Check> {
        match event {
            OrgEvent::Claim { kind, value } => match kind.as_str() {
                KIND_HOSTNAME => match self.hostnames.claim(slug, &value).await {
                    Ok(check) => check.map(Check::Hostname),
                    Err(code) => {
                        tracing::warn!(org = %slug, kind = KIND_HOSTNAME, code, "a claim of the org is refused; nothing changed");
                        None
                    }
                },
                KIND_MAIL_DOMAIN => match self.domains.claim(slug, &value).await {
                    Ok(check) => check.map(Check::MailDomain),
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
