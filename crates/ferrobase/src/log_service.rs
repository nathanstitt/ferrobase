//! Log delivery in `serve` (plan 1e-4, Task 8): the Sentry client that the secret `log.sentry.dsn` makes, the watch
//! that makes it again when the secret changes (ruling 12), and the guard that stops the delivery in order.
//!
//! The DSN holds the key of a Sentry project. It is read through the secret store only, kept in a `Zeroizing` text,
//! and never put in a log line, an error or a `Debug` text: a refusal names the fixed reason of `SentryError`.
use std::sync::{Arc, Weak};

use anyhow::Context as _;
use ferrobase_auth::Auth;
use ferrobase_log::layer::Delivery;
use ferrobase_log::sentry::{SentryClient, SentryConfig, default_transport};
use sha2::{Digest as _, Sha256};

use crate::log_settings::LogSettings;

/// The secret key of the DSN.
pub const DSN_KEY: &str = "log.sentry.dsn";

/// What a client needs besides the DSN.
#[derive(Clone)]
struct ClientParts {
    environment: String,
    sample_rate: f32,
}

/// The DSN that the current client was made from (its SHA-256, never the text) and whether a client is bound.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct State {
    digest: Option<[u8; 32]>,
    bound: bool,
}

/// What the read of the DSN gives: no secret, or the text. The error of a failed read is not kept: it is no part of a log
/// line.
type DsnRead = Result<Option<zeroize::Zeroizing<String>>, ()>;

/// Reads the DSN of `auth` through the secret store.
fn read_dsn(auth: &Auth) -> DsnRead {
    match auth.secrets().get(auth, DSN_KEY) {
        Ok(found) => Ok(found.map(|(dsn, _source)| dsn)),
        Err(_) => Err(()),
    }
}

/// Reads the DSN with `read` and makes the client for it, unless the DSN is the one of `state`. A DSN that is refused,
/// a transport that cannot be built and a read that fails are one `warn` line with a fixed name and no value
/// (ruling 11); the server goes on. A read that fails unbinds the client: Sentry is off until a read works.
fn refresh(delivery: &Delivery, read: impl FnOnce() -> DsnRead, parts: &ClientParts, state: State) -> State {
    let Ok(found) = read() else {
        tracing::warn!(event = "sentry_dsn_unread", "the secret log.sentry.dsn cannot be read: Sentry is off");
        if state.digest.is_some() {
            delivery.set_sentry(None);
        }
        return State::default();
    };
    let Some(dsn) = found else {
        if state.digest.is_some() {
            delivery.set_sentry(None);
        }
        return State::default();
    };
    let digest: [u8; 32] = Sha256::digest(dsn.as_bytes()).into();
    if state.digest == Some(digest) {
        return state;
    }
    let client = match default_transport() {
        Ok(transport) => {
            let config = SentryConfig { dsn, environment: parts.environment.clone(), sample_rate: parts.sample_rate, transport };
            match SentryClient::new(config) {
                Ok(client) => Some(client),
                Err(error) => {
                    tracing::warn!(event = "sentry_dsn_refused", reason = %error, "the secret log.sentry.dsn is refused: Sentry is off");
                    None
                }
            }
        }
        Err(error) => {
            tracing::warn!(event = "sentry_transport_failed", reason = %error, "the Sentry transport cannot be built: Sentry is off");
            None
        }
    };
    let bound = client.is_some();
    delivery.set_sentry(client);
    State { digest: Some(digest), bound }
}

/// Binds the Sentry client of the process delivery of a shard (plan 9-1, ruling 16): the lines with no org (a boot that
/// panicked, a stop that failed, a panic of a task of the shard) go to the Sentry of the shard. `dsn` is the value of
/// `FERROBASE_LOG_SENTRY_DSN` in the process environment of the shard; `None` leaves Sentry off. A DSN that is refused
/// and a transport that cannot be built are one `warn` line, as in `serve`. No watch: the process environment does not
/// change.
pub fn bind_process_sentry(delivery: &Delivery, dsn: Option<zeroize::Zeroizing<String>>, settings: &LogSettings) {
    let parts = ClientParts { environment: settings.sentry_environment.clone(), sample_rate: settings.sentry_sample_rate };
    let _ = refresh(delivery, || Ok(dsn), &parts, State::default());
}

/// True once the stop began. A refresh runs while it holds the lock, so a stop waits for a refresh in progress, and a
/// refresh after the stop does nothing: no client is bound or closed after `stop_delivery`, and no secret is read
/// after the database closed.
type Gate = Arc<std::sync::Mutex<bool>>;

/// Runs `work` unless the gate is closed, with the gate locked.
fn gated<T>(gate: &Gate, work: impl FnOnce() -> T) -> Option<T> {
    let closed = gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    (!*closed).then(work)
}

/// Closes the gate; returns when a refresh in progress ended.
fn close_gate(gate: &Gate) {
    *gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
}

/// The watch of the DSN (ruling 12); its drop ends the task.
pub struct SentryWatch {
    task: tokio::task::JoinHandle<()>,
    gate: Gate,
}

impl SentryWatch {
    /// Ends the task and waits for a refresh in progress; later refreshes do nothing. Blocking.
    fn close(&self) {
        self.task.abort();
        close_gate(&self.gate);
    }
}

impl Drop for SentryWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Reads the DSN once (synchronously: the start holds the lock), binds a client or none, and starts the watch.
///
/// The watch runs the read, the compare and the swap of the client in `spawn_blocking`: the close of the old client
/// can wait for its transport.
///
/// # Panics
///
/// Outside a Tokio runtime.
#[must_use]
pub fn start_sentry(delivery: &Delivery, auth: &Arc<Auth>, settings: &LogSettings) -> SentryWatch {
    let parts = ClientParts { environment: settings.sentry_environment.clone(), sample_rate: settings.sentry_sample_rate };
    // The receiver is made before the first read, so that a change in between is not lost.
    let mut changes = auth.secrets().changes();
    changes.borrow_and_update();
    let first = refresh(delivery, || read_dsn(auth), &parts, State::default());
    let weak = Arc::downgrade(auth);
    let delivery = delivery.clone();
    let gate: Gate = Arc::default();
    let task_gate = Arc::clone(&gate);
    let task = ferrobase_log::spawn(async move {
        let mut state = first;
        while changes.changed().await.is_ok() {
            let (delivery, weak, parts, gate) = (delivery.clone(), weak.clone(), parts.clone(), Arc::clone(&task_gate));
            let next = ferrobase_log::spawn_blocking(move || {
                let auth = Weak::upgrade(&weak)?;
                gated(&gate, || {
                    let next = refresh(&delivery, || read_dsn(&auth), &parts, state);
                    if next != state {
                        tracing::info!(event = "sentry_client_changed", on = next.bound, "the Sentry client changed");
                    }
                    next
                })
            })
            .await;
            match next {
                Ok(Some(next)) => state = next,
                // The auth service is gone or the read panicked: nothing more to watch.
                Ok(None) | Err(_) => break,
            }
        }
    });
    SentryWatch { task, gate }
}

/// The delivery of a `serve` that started it, and the watch of its DSN. It stops them in order: the watch first, then
/// the delivery (it writes the lines that wait and ends the writer, then the Sentry client closes within its own
/// deadline). [`LogGuard::stop`] is the orderly stop; the drop does the same on a plain thread, for each other exit
/// (an error or a signal during the start), because a drop cannot await.
pub struct LogGuard {
    delivery: Delivery,
    watch: Option<SentryWatch>,
    stopped: bool,
}

/// Stops the watch (it waits for a refresh in progress), then the delivery; blocking.
fn stop_delivery(delivery: &Delivery, watch: Option<SentryWatch>) {
    if let Some(watch) = &watch {
        watch.close();
    }
    delivery.stop();
    delivery.set_sentry(None);
}

impl LogGuard {
    /// A guard for `delivery`.
    #[must_use]
    pub fn new(delivery: Delivery) -> LogGuard {
        LogGuard { delivery, watch: None, stopped: false }
    }

    /// The delivery.
    #[must_use]
    pub fn delivery(&self) -> &Delivery {
        &self.delivery
    }

    /// Keeps the watch of the DSN, which ends with the guard.
    pub fn keep_watch(&mut self, watch: SentryWatch) {
        self.watch = Some(watch);
    }

    /// Writes each line that was queued up to now, off the async worker.
    ///
    /// # Errors
    ///
    /// The blocking task failed.
    pub async fn flush(&self) -> anyhow::Result<()> {
        let delivery = self.delivery.clone();
        ferrobase_log::spawn_blocking(move || delivery.flush()).await.context("the flush of the log did not end")
    }

    /// The orderly stop, off the async worker. Call it after the last line of the stop is logged.
    ///
    /// # Errors
    ///
    /// The blocking task failed.
    pub async fn stop(mut self) -> anyhow::Result<()> {
        let (delivery, watch) = (self.delivery.clone(), self.watch.take());
        ferrobase_log::spawn_blocking(move || stop_delivery(&delivery, watch)).await.context("the stop of the log did not end")?;
        self.stopped = true;
        Ok(())
    }
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        let (delivery, watch) = (self.delivery.clone(), self.watch.take());
        // A plain thread: the drop may run on an async worker, and the stop must end before the lock is released. If
        // the thread cannot start, its closure (and the watch in it) is lost: the delivery stops here without the watch.
        match ferrobase_log::thread("ferrobase-log-stop").spawn(move || stop_delivery(&delivery, watch)) {
            Ok(thread) => {
                let _ = thread.join();
            }
            Err(_) => stop_delivery(&self.delivery, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, mpsc};

    use ferrobase_data::SystemClock;
    use ferrobase_log::layer::Delivery;
    use zeroize::Zeroizing;

    use super::{ClientParts, Gate, State, close_gate, gated, refresh};

    fn parts() -> ClientParts {
        ClientParts { environment: "test".to_owned(), sample_rate: 1.0 }
    }

    /// A refresh that reads a DSN binds a client; a refresh whose read fails unbinds it and forgets the digest, so that
    /// the same DSN binds again when a read works.
    #[test]
    fn a_failed_read_unbinds_the_client() {
        let (delivery, _parts) = Delivery::new(Arc::new(SystemClock));
        let dsn = || Ok(Some(Zeroizing::new("https://key-u1@a.example/1".to_owned())));
        let bound = refresh(&delivery, dsn, &parts(), State::default());
        assert!(bound.bound && bound.digest.is_some());
        let failed = refresh(&delivery, || Err(()), &parts(), bound);
        assert_eq!(failed, State::default(), "a failed read leaves Sentry off");
        let again = refresh(&delivery, dsn, &parts(), failed);
        assert_eq!(again, bound, "the same DSN binds again after a read that works");
        let _ = refresh(&delivery, || Ok(None), &parts(), again);
    }

    /// After the gate closes no refresh runs; and the close waits for a refresh that is in progress.
    #[test]
    fn the_close_waits_for_a_refresh_in_progress() {
        let gate: Gate = Arc::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (inside, entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let running = {
            let (gate, order) = (Arc::clone(&gate), Arc::clone(&order));
            ferrobase_log::spawn_thread(move || {
                gated(&gate, || {
                    inside.send(()).unwrap();
                    released.recv().unwrap();
                    order.lock().unwrap().push("refresh ended");
                })
            })
        };
        entered.recv().unwrap();
        let closing = {
            let (gate, order) = (Arc::clone(&gate), Arc::clone(&order));
            ferrobase_log::spawn_thread(move || {
                close_gate(&gate);
                order.lock().unwrap().push("gate closed");
            })
        };
        release.send(()).unwrap();
        assert!(running.join().unwrap().is_some());
        closing.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["refresh ended", "gate closed"]);
        assert!(gated(&gate, || ()).is_none(), "a refresh after the close does nothing");
    }
}
