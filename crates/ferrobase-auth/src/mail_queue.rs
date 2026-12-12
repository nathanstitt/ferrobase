//! The mail queue (spec 15.1; review 22, item 4): the work after a commit (each mail, and the lookup of R13) waits in
//! one queue of at most [`MAIL_QUEUE`] jobs, and [`MAIL_WORKERS`] threads do it, one job at a time each. A mailer that
//! hangs therefore holds at most the workers, never an unbounded count of threads. A job over the cap is refused (the
//! service drops it with the event `mail.dropped`). At the close, each job that still waits is dropped and logged.
//!
//! The workers hold the service only while a job runs (a `Weak`), so a queue that waits does not keep the service, and
//! its database, open.
use std::{
    collections::{HashMap, VecDeque},
    panic::AssertUnwindSafe,
    sync::{
        Arc, Condvar, Mutex, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use ipnet::IpNet;

use crate::{
    AuthError, AuthResult,
    mail::{MAIL_QUEUE, MAIL_WORKERS, MailKind, OTP_LOOKUPS, OTP_LOOKUPS_PER_CLIENT},
    service::Auth,
};

/// The work of a job.
pub(crate) type Work = Box<dyn FnOnce(&Auth) + Send>;

/// One job: its work, the kind of its mail (for a log line or an event), and the signal of its end.
struct Job {
    kind: MailKind,
    work: Work,
    done: tokio::sync::oneshot::Sender<()>,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    closed: bool,
}

/// Why [`MailQueue::push`] refused a job. The receiver has fired.
pub(crate) enum Refused {
    /// [`MAIL_QUEUE`] jobs wait already.
    Full(tokio::sync::oneshot::Receiver<()>),
    /// The queue is closed.
    Closed(tokio::sync::oneshot::Receiver<()>),
}

/// The queue and the counts of its jobs.
#[derive(Default)]
pub(crate) struct MailQueue {
    state: Mutex<State>,
    ready: Condvar,
    started: AtomicU64,
    ended: AtomicU64,
    changed: tokio::sync::Notify,
    events_started: AtomicU64,
    events_ended: AtomicU64,
    lookups_started: AtomicU64,
    lookups_ended: AtomicU64,
    /// The R22 requests that got no task because a bound of the lookups was reached (the ruling after Task 29).
    lookups_refused: AtomicU64,
    /// The permits of the R22 tasks that run now (the ruling after Task 29).
    lookups_running: Mutex<Permits>,
    /// The window of the log lines of refused R22 requests (review 30, item 4): its start, and the refusals after its
    /// first line.
    refusal_window: Mutex<Option<(i64, u64)>>,
    /// The log lines of refused R22 requests so far (a test seam).
    refusal_lines: AtomicU64,
}

/// The permits of a semaphore of at most [`OTP_LOOKUPS`] with a share of at most [`OTP_LOOKUPS_PER_CLIENT`] for each
/// client key. The map holds only the keys with a running task, so it has at most [`OTP_LOOKUPS`] entries.
#[derive(Default)]
struct Permits {
    total: usize,
    clients: HashMap<IpNet, usize>,
}

/// One lookup of R22 on the blocking pool, outside the queue (the ruling after Task 28): only a real send takes a place
/// in the queue. It holds one permit of the lookups (the ruling after Task 29). Its drop gives the permit back and counts
/// its end, also by a panic, so that [`MailQueue::lookups_settled`] never hangs.
pub(crate) struct Lookup {
    queue: Arc<MailQueue>,
    client: IpNet,
}

impl Drop for Lookup {
    fn drop(&mut self) {
        {
            let mut permits = self.queue.lookups_running.lock().unwrap_or_else(PoisonError::into_inner);
            permits.total = permits.total.saturating_sub(1);
            if let Some(count) = permits.clients.get_mut(&self.client) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    permits.clients.remove(&self.client);
                }
            }
        }
        self.queue.lookups_ended.fetch_add(1, Ordering::SeqCst);
        self.queue.changed.notify_waiters();
    }
}

/// One event write of a dropped job, on the blocking pool (review 23, item 2). Its drop counts its end, also by a
/// panic, so that [`MailQueue::events_settled`] never hangs.
pub(crate) struct EventWrite(Arc<MailQueue>);

impl Drop for EventWrite {
    fn drop(&mut self) {
        self.0.events_ended.fetch_add(1, Ordering::SeqCst);
        self.0.changed.notify_waiters();
    }
}

/// Counts the end of a job when it is dropped, also by a panic, so that [`MailQueue::settled`] never hangs.
struct JobEnd<'a> {
    queue: &'a MailQueue,
    done: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for JobEnd<'_> {
    fn drop(&mut self) {
        self.queue.end();
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
    }
}

impl MailQueue {
    /// Starts the [`MAIL_WORKERS`] threads of `queue` for the service `auth`. They stop when the queue is closed.
    ///
    /// # Errors
    ///
    /// `storage` when a thread cannot start.
    pub(crate) fn start_workers(queue: &Arc<MailQueue>, auth: &Weak<Auth>) -> AuthResult<()> {
        for n in 0..MAIL_WORKERS {
            let (queue, auth) = (queue.clone(), auth.clone());
            std::thread::Builder::new()
                .name(format!("ferrobase-mail-{n}"))
                .spawn(move || queue.work(&auth))
                .map_err(|error| AuthError::storage(format!("a mail worker cannot start: {error}")))?;
        }
        Ok(())
    }

    /// The loop of a worker.
    fn work(&self, auth: &Weak<Auth>) {
        while let Some(Job { kind, work, done }) = self.next() {
            let _end = JobEnd { queue: self, done: Some(done) };
            let Some(auth) = auth.upgrade() else {
                tracing::warn!(?kind, "a mail was dropped at shutdown");
                continue;
            };
            // A panic of one job does not stop the worker, and is the event `mail.failed` (review 23, item 3).
            if std::panic::catch_unwind(AssertUnwindSafe(|| work(&auth))).is_err() {
                tracing::warn!(?kind, "a mail job failed with a panic");
                auth.mail_event("mail.failed", kind);
            }
        }
    }

    /// The next job; `None` when the queue is closed.
    fn next(&self) -> Option<Job> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(job) = state.jobs.pop_front() {
                return Some(job);
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Puts `work` in the queue. The receiver fires when the job ends.
    pub(crate) fn push(&self, kind: MailKind, work: Work) -> Result<tokio::sync::oneshot::Receiver<()>, Refused> {
        let (done, receiver) = tokio::sync::oneshot::channel();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed || state.jobs.len() >= MAIL_QUEUE {
            let closed = state.closed;
            drop(state);
            let _ = done.send(());
            return Err(if closed { Refused::Closed(receiver) } else { Refused::Full(receiver) });
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        state.jobs.push_back(Job { kind, work, done });
        drop(state);
        self.ready.notify_one();
        Ok(receiver)
    }

    /// Closes the queue: each job that waits is dropped, with a log line for each; the workers stop after their job.
    /// Returns the count of the dropped jobs.
    pub(crate) fn close(&self) -> usize {
        let waiting: Vec<Job> = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            state.jobs.drain(..).collect()
        };
        self.ready.notify_all();
        let count = waiting.len();
        for Job { kind, done, .. } in waiting {
            tracing::warn!(?kind, "a mail was dropped at shutdown");
            let _end = JobEnd { queue: self, done: Some(done) };
        }
        count
    }

    /// Counts the start of an event write of a dropped job; the end is the drop of the value.
    pub(crate) fn event_write(queue: &Arc<MailQueue>) -> EventWrite {
        queue.events_started.fetch_add(1, Ordering::SeqCst);
        EventWrite(queue.clone())
    }

    /// Ends when each event write of [`MailQueue::event_write`] that started so far has ended.
    pub(crate) async fn events_settled(&self) {
        self.counts_settled(&self.events_started, &self.events_ended).await;
    }

    /// Takes a permit for a lookup of R22 of the client key `client` and counts its start; the end is the drop of the
    /// value. `None` when [`OTP_LOOKUPS`] lookups run, or [`OTP_LOOKUPS_PER_CLIENT`] of `client`: the request gets no
    /// task (the ruling after Task 29).
    pub(crate) fn lookup(queue: &Arc<MailQueue>, client: IpNet) -> Option<Lookup> {
        {
            let mut permits = queue.lookups_running.lock().unwrap_or_else(PoisonError::into_inner);
            let of_client = permits.clients.get(&client).copied().unwrap_or(0);
            if permits.total >= OTP_LOOKUPS || of_client >= OTP_LOOKUPS_PER_CLIENT {
                queue.lookups_refused.fetch_add(1, Ordering::SeqCst);
                return None;
            }
            permits.total += 1;
            permits.clients.insert(client, of_client + 1);
        }
        queue.lookups_started.fetch_add(1, Ordering::SeqCst);
        Some(Lookup { queue: queue.clone(), client })
    }

    /// Counts a refused R22 request at `now` (review 30, item 4): a flood must not flood the log. The first refusal of
    /// a window of `window_ms` gives `Some(n)`, with `n` the further refusals of the window before it: the caller writes
    /// one line. Each other refusal of the window is counted and gives `None`. A clock that went back starts a window.
    pub(crate) fn note_refusal(&self, now: i64, window_ms: i64) -> Option<u64> {
        let mut window = self.refusal_window.lock().unwrap_or_else(PoisonError::into_inner);
        match window.as_mut() {
            Some((start, count)) if now >= *start && now < start.saturating_add(window_ms) => {
                *count += 1;
                None
            }
            _ => {
                let before = window.map_or(0, |(_, count)| count);
                *window = Some((now, 0));
                self.refusal_lines.fetch_add(1, Ordering::SeqCst);
                Some(before)
            }
        }
    }

    /// The log lines of refused R22 requests so far.
    #[cfg(feature = "test-support")]
    pub(crate) fn refusal_lines(&self) -> u64 {
        self.refusal_lines.load(Ordering::SeqCst)
    }

    /// The lookups that started so far, and the requests that got no lookup task.
    #[cfg(feature = "test-support")]
    pub(crate) fn lookup_counts(&self) -> (u64, u64) {
        (self.lookups_started.load(Ordering::SeqCst), self.lookups_refused.load(Ordering::SeqCst))
    }

    /// Ends when each lookup of [`MailQueue::lookup`] that started so far has ended.
    pub(crate) async fn lookups_settled(&self) {
        self.counts_settled(&self.lookups_started, &self.lookups_ended).await;
    }

    /// Ends when `ended` reaches `started`, as it was at the call or later.
    async fn counts_settled(&self, started: &AtomicU64, ended: &AtomicU64) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            // Registered before the counts are read, so an end between the read and the wait is not lost.
            changed.as_mut().enable();
            if ended.load(Ordering::SeqCst) >= started.load(Ordering::SeqCst) {
                return;
            }
            changed.await;
        }
    }

    fn end(&self) {
        self.ended.fetch_add(1, Ordering::SeqCst);
        self.changed.notify_waiters();
    }

    /// Ends when each job that was put in the queue so far has ended.
    pub(crate) async fn settled(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            // Registered before the counts are read, so an end between the read and the wait is not lost.
            changed.as_mut().enable();
            if self.ended.load(Ordering::SeqCst) >= self.started.load(Ordering::SeqCst) {
                return;
            }
            changed.await;
        }
    }
}
