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
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct State {
    digest: Option<[u8; 32]>,
    bound: bool,
}

/// Reads the DSN and makes the client for it, unless the DSN is the one of `state`. A DSN that is refused, a transport
/// that cannot be built and a read that fails are one `warn` line with a fixed name and no value (ruling 11); the
/// server goes on. A read that fails keeps the client that is bound: the next change reads again.
fn refresh(delivery: &Delivery, auth: &Auth, parts: &ClientParts, state: State) -> State {
    let Ok(found) = auth.secrets().get(auth, DSN_KEY) else {
        tracing::warn!(event = "sentry_dsn_unread", "the secret log.sentry.dsn cannot be read: Sentry keeps its client");
        return state;
    };
    let Some((dsn, _source)) = found else {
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

/// The watch of the DSN (ruling 12); its drop ends the task.
pub struct SentryWatch {
    task: tokio::task::JoinHandle<()>,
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
    let first = refresh(delivery, auth, &parts, State::default());
    let weak = Arc::downgrade(auth);
    let delivery = delivery.clone();
    let task = tokio::spawn(async move {
        let mut state = first;
        while changes.changed().await.is_ok() {
            let (delivery, weak, parts) = (delivery.clone(), weak.clone(), parts.clone());
            let next = tokio::task::spawn_blocking(move || {
                let auth = Weak::upgrade(&weak)?;
                let next = refresh(&delivery, &auth, &parts, state);
                if next != state {
                    tracing::info!(event = "sentry_client_changed", on = next.bound, "the Sentry client changed");
                }
                Some(next)
            })
            .await;
            match next {
                Ok(Some(next)) => state = next,
                // The auth service is gone or the read panicked: nothing more to watch.
                Ok(None) | Err(_) => break,
            }
        }
    });
    SentryWatch { task }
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

/// Stops `delivery`; blocking.
fn stop_delivery(delivery: &Delivery) {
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
        tokio::task::spawn_blocking(move || delivery.flush()).await.context("the flush of the log did not end")
    }

    /// The orderly stop, off the async worker. Call it after the last line of the stop is logged.
    ///
    /// # Errors
    ///
    /// The blocking task failed.
    pub async fn stop(mut self) -> anyhow::Result<()> {
        drop(self.watch.take());
        let delivery = self.delivery.clone();
        tokio::task::spawn_blocking(move || stop_delivery(&delivery)).await.context("the stop of the log did not end")?;
        self.stopped = true;
        Ok(())
    }
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        drop(self.watch.take());
        let delivery = self.delivery.clone();
        // A plain thread: the drop may run on an async worker, and the stop must end before the lock is released.
        match std::thread::Builder::new().name("ferrobase-log-stop".to_owned()).spawn(move || stop_delivery(&delivery)) {
            Ok(thread) => {
                let _ = thread.join();
            }
            Err(_) => stop_delivery(&self.delivery),
        }
    }
}
