//! A listener: the accept loops of its sockets, the checks of each connection, the tasks of the handler, and the stop.
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::Clock;
use ferrobase_data::database::SystemClock;
use ferrobase_tls::conn_cap::{CapRefusal, ConnCap};
use ferrobase_tls::mail::MailTls;
use tokio::sync::{OwnedSemaphorePermit, watch};
use tokio::task::{AbortHandle, JoinHandle};

use tokio::net::TcpStream;

use crate::accept::{Accept, Accepted, tcp_of};
use crate::conn::{Conn, Parts};
use crate::counts::{Counters, ListenerCounts};
use crate::tls::Handshakes;
use crate::{ConnThrottle, Handler, ListenError, ListenLimits, TlsMode};

/// The wait after an accept error that is not an error of one connection (for example no free file descriptor), so the
/// loop does not spin.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_secs(1);

/// The time between two `warn` lines of the throttle summary of one listener (as the caps).
const LINE_SPACING_MS: i64 = 60_000;

/// The `warn` summary of the refusals of the throttle (class L) of one listener: at most one line a minute, with the
/// count since the last line and no address, as the summary of the caps (`ConnCap::logged`). Each refusal also has a
/// `debug` line with the peer address.
struct ThrottleLog {
    /// Spaces the lines.
    clock: Arc<dyn Clock>,
    /// The refusals since the last line, and the time of the last line.
    state: Mutex<(u64, Option<i64>)>,
}

impl ThrottleLog {
    fn new(clock: Arc<dyn Clock>) -> ThrottleLog {
        ThrottleLog { clock, state: Mutex::new((0, None)) }
    }

    /// Counts one refusal. When the last line is a minute old (or there is none), writes the line with the count since
    /// the last one and starts a new count.
    fn refused(&self) {
        let due = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.0 += 1;
            let now = self.clock.now_ms();
            if state.1.is_some_and(|last| now.saturating_sub(last) < LINE_SPACING_MS) {
                None
            } else {
                state.1 = Some(now);
                Some(std::mem::take(&mut state.0))
            }
        };
        if let Some(count) = due {
            tracing::warn!(
                event = "listen_conn_refused",
                reason = "throttle",
                count,
                "connections were refused by the throttle since the last line"
            );
        }
    }
}

/// What the accept loops and the connection tasks of one listener share.
struct Shared {
    mode: TlsMode,
    tls: Option<MailTls>,
    /// One cap for all the sockets of the listener (ruling 3).
    cap: ConnCap,
    /// The handshake places and the handshake limit, for all the sockets and each STARTTLS (ruling 7).
    handshakes: Arc<Handshakes>,
    throttle: Arc<dyn ConnThrottle>,
    /// The `warn` summary of the refusals of the throttle.
    throttle_log: ThrottleLog,
    handler: Arc<dyn Handler>,
    counters: Arc<Counters>,
    /// Turns true when the listener stops; each connection has a receiver.
    stopping: watch::Sender<bool>,
    /// The connection tasks that run, by their number.
    tasks: Mutex<HashMap<u64, AbortHandle>>,
    /// The number of the next connection task.
    next_task: AtomicU64,
    /// The count of the connection tasks that have not ended.
    running: watch::Sender<usize>,
    /// The accept loops, until a stop takes them.
    accepts: Mutex<Vec<JoinHandle<()>>>,
    /// Lets one stop run at a time: the stop watch of the owner and [`Listener::stop`] can both start one.
    stopping_lock: tokio::sync::Mutex<()>,
}

/// One listener name: its sockets, its counts and its stop.
pub struct Listener {
    shared: Arc<Shared>,
    /// The task that waits for the stop watch of the owner.
    watcher: JoinHandle<()>,
    local: Vec<SocketAddr>,
}

impl Listener {
    /// Serves each socket of one listener name with one cap for all of them (ruling 3). Call it inside a Tokio runtime.
    ///
    /// When `stop` turns true, the listener stops as [`Listener::stop`] with the grace time `limits.grace`: the accepts
    /// end, `stopping` of each connection turns true, the handlers get the grace time to end, and the layer aborts the
    /// rest. A dropped listener aborts its accepts and its connections at once.
    ///
    /// # Errors
    /// `Socket` when there is no runtime or a socket cannot be used; `NoTls` for an `Implicit` listener with no `MailTls`.
    pub fn serve(
        sockets: Vec<std::net::TcpListener>,
        mode: TlsMode,
        tls: Option<MailTls>,
        limits: ListenLimits,
        throttle: Arc<dyn ConnThrottle>,
        handler: Arc<dyn Handler>,
        stop: watch::Receiver<bool>,
    ) -> Result<Listener, ListenError> {
        if mode == TlsMode::Implicit && tls.is_none() {
            return Err(ListenError::NoTls);
        }
        // `TcpListener::from_std` and `tokio::spawn` need a runtime; without one they panic.
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(ListenError::Socket);
        }
        let accepts = sockets.into_iter().map(Listener::tcp_accept).collect::<Result<Vec<_>, _>>()?;
        Ok(Listener::serve_from(accepts, mode, tls, limits, throttle, handler, stop))
    }

    /// The source of connections of a bound TCP socket, for [`Listener::serve_from`]. Call it inside a Tokio runtime.
    ///
    /// # Errors
    /// `Socket` when there is no runtime or the socket cannot be made non-blocking.
    pub fn tcp_accept(socket: std::net::TcpListener) -> Result<Box<dyn Accept>, ListenError> {
        // `TcpListener::from_std` needs a runtime; without one it panics.
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(ListenError::Socket);
        }
        socket.set_nonblocking(true).map_err(|_| ListenError::Socket)?;
        Ok(Box::new(tokio::net::TcpListener::from_std(socket).map_err(|_| ListenError::Socket)?))
    }

    /// As [`Listener::serve`], over sources of connections that are made already.
    ///
    /// # Panics
    /// When it is called outside a Tokio runtime (`tokio::spawn`).
    #[must_use]
    pub fn serve_from(
        accepts: Vec<Box<dyn Accept>>,
        mode: TlsMode,
        tls: Option<MailTls>,
        limits: ListenLimits,
        throttle: Arc<dyn ConnThrottle>,
        handler: Arc<dyn Handler>,
        stop: watch::Receiver<bool>,
    ) -> Listener {
        let shared = Arc::new(Shared {
            mode,
            tls,
            cap: ConnCap::logged("listen", Arc::new(SystemClock), limits.max_open, limits.max_per_peer),
            handshakes: Arc::new(Handshakes::new(limits.pending_handshakes, limits.handshake)),
            throttle,
            throttle_log: ThrottleLog::new(Arc::new(SystemClock)),
            handler,
            counters: Arc::new(Counters::default()),
            stopping: watch::channel(false).0,
            tasks: Mutex::new(HashMap::new()),
            next_task: AtomicU64::new(0),
            running: watch::channel(0).0,
            accepts: Mutex::new(Vec::new()),
            stopping_lock: tokio::sync::Mutex::new(()),
        });
        let local = accepts.iter().filter_map(|accept| accept.local_addr().ok()).collect();
        let loops: Vec<JoinHandle<()>> =
            accepts.into_iter().map(|accept| ferrobase_spawn::spawn(accept_loop(accept, shared.clone()))).collect();
        *shared.accepts.lock().unwrap_or_else(PoisonError::into_inner) = loops;
        let watched = shared.clone();
        let grace = limits.grace;
        let watcher = ferrobase_spawn::spawn(async move {
            let mut stop = stop;
            stopped(&mut stop).await;
            watched.stop(grace).await;
        });
        Listener { shared, watcher, local }
    }

    /// The counts so far.
    #[must_use]
    pub fn counts(&self) -> ListenerCounts {
        self.shared.counters.snapshot(self.shared.cap.open())
    }

    /// The local address of each socket.
    #[must_use]
    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        self.local.clone()
    }

    /// A watch of the count of TLS handshakes that started, implicit and STARTTLS (feature `test-support`, ruling 24).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn handshakes_started(&self) -> watch::Receiver<usize> {
        self.shared.handshakes.probes().started.subscribe()
    }

    /// A watch of the count of the waits for a handshake place that have not ended (feature `test-support`, ruling 24):
    /// a count above 0 shows that each place is taken and that a waiting connection has no handshake yet.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn waiting_for_place(&self) -> watch::Receiver<usize> {
        self.shared.handshakes.probes().waiting.subscribe()
    }

    /// A free handshake place, held until the permit drops (feature `test-support`): a test takes each place with no
    /// handshake. `None` when each place is taken.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_handshake_place(&self) -> Option<OwnedSemaphorePermit> {
        self.shared.handshakes.try_place()
    }

    /// Stops the accepts only: the connections that are open go on, and `stopping` does not change. The sockets stay
    /// open while another holder keeps them, so a peer that connects now waits in the backlog for the next listener on
    /// those sockets. A later [`Listener::stop`] stops the connections.
    pub async fn stop_accepts(&self) {
        let _one = self.shared.stopping_lock.lock().await;
        self.shared.end_accepts().await;
    }

    /// Stops the accepts, sets `stopping` of each connection, waits `grace` for the handlers to end, then aborts the
    /// rest (each counted in `closed_stop`). It returns when each connection task has ended, with the last counts.
    pub async fn stop(self, grace: Duration) -> ListenerCounts {
        self.shared.stop(grace).await;
        self.counts()
    }
}

impl Drop for Listener {
    /// A dropped listener serves nothing: its accept loops and its connections end.
    fn drop(&mut self) {
        self.watcher.abort();
        for accept in self.shared.accepts.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
            accept.abort();
        }
        self.shared.stopping.send_replace(true);
        self.shared.abort_all();
    }
}

impl Shared {
    /// The stop of [`Listener::stop`] and of the stop watch of the owner: one path for both.
    async fn stop(&self, grace: Duration) {
        let _one = self.stopping_lock.lock().await;
        self.end_accepts().await;
        self.stopping.send_replace(true);
        let mut running = self.running.subscribe();
        if tokio::time::timeout(grace, running.wait_for(|count| *count == 0)).await.is_err() {
            let aborted = self.abort_all();
            tracing::info!(event = "listen_stopped", aborted, "the listener aborted the connections that did not end in the grace time");
            // An aborted task ends at its next poll and drops its connection; the sender lives in `self`, so the wait
            // ends.
            let _ = running.wait_for(|count| *count == 0).await;
        }
    }

    /// Aborts the accept loops and waits for their end. The caller holds `stopping_lock`.
    async fn end_accepts(&self) {
        let accepts = std::mem::take(&mut *self.accepts.lock().unwrap_or_else(PoisonError::into_inner));
        for accept in &accepts {
            accept.abort();
        }
        // An accept loop can spawn a connection task until its abort takes effect; after this no new task starts.
        for accept in accepts {
            let _ = accept.await;
        }
    }

    /// Aborts each connection task that has not ended, counts each in `closed_stop`, and gives their count.
    fn abort_all(&self) -> u64 {
        let tasks: Vec<AbortHandle> = self.tasks.lock().unwrap_or_else(PoisonError::into_inner).drain().map(|(_, task)| task).collect();
        let mut aborted = 0;
        for task in tasks.into_iter().filter(|task| !task.is_finished()) {
            task.abort();
            Counters::add(&self.counters.closed_stop);
            aborted += 1;
        }
        aborted
    }
}

/// Resolves when `stop` is true. A stop watch whose sender is gone never stops the listener.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|stopped| *stopped).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// True for the accept errors of one connection: the next accept can go on at once.
fn one_connection(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused)
}

/// Accepts connections until the stop aborts it. Each connection goes through the caps, then the throttle (ruling 9);
/// one that both admit gets a task of the handler. An `Implicit` loop takes a handshake place before each accept, as
/// `TlsListener` (ruling 7): while each place is taken, no connection is accepted and no handshake starts. The place
/// comes back when the handshake ends, or at once when a check refuses the connection.
async fn accept_loop(mut accept: Box<dyn Accept>, shared: Arc<Shared>) {
    loop {
        let place = if shared.mode == TlsMode::Implicit {
            match shared.handshakes.place().await {
                Some(place) => Some(place),
                None => return,
            }
        } else {
            None
        };
        let Accepted { stream, peer, front_tls } = match accept.accept().await {
            Ok(accepted) => accepted,
            Err(error) if one_connection(&error) => continue,
            Err(error) => {
                tracing::warn!(event = "listen_accept_failed", %error, "an accept failed; the listener waits and goes on");
                tokio::time::sleep(ACCEPT_ERROR_PAUSE).await;
                continue;
            }
        };
        // The caps first: a connection over a cap does not spend the throttle budget of its address. `ConnCap` writes
        // the `debug` line of its refusal.
        let permit = match shared.cap.try_admit(peer) {
            Ok(permit) => permit,
            Err(CapRefusal::Open) => {
                Counters::add(&shared.counters.refused_open);
                continue;
            }
            Err(CapRefusal::Peer) => {
                Counters::add(&shared.counters.refused_peer);
                continue;
            }
        };
        if !shared.throttle.admit(peer) {
            Counters::add(&shared.counters.refused_throttle);
            tracing::debug!(event = "listen_conn_refused", reason = "throttle", %peer, "the throttle refused a connection");
            shared.throttle_log.refused();
            continue;
        }
        Counters::add(&shared.counters.accepted);
        tracing::debug!(event = "listen_conn_accepted", %peer, "a connection was accepted");
        // A TCP stream has its own local address; another stream has the address of its source.
        let local = match tcp_of(stream.as_ref()).map_or_else(|| accept.local_addr(), TcpStream::local_addr) {
            Ok(local) => local,
            Err(error) => {
                tracing::debug!(%error, "cannot read the local address of a connection");
                continue;
            }
        };
        // A connection whose TLS a front ended has no handshake here: its place comes back at once.
        let place = place.filter(|_| front_tls.is_none());
        let conn = Conn::plain(Parts {
            stream,
            peer,
            local,
            front_tls,
            mode: shared.mode,
            tls: shared.tls.clone(),
            stopping: shared.stopping.subscribe(),
            counters: shared.counters.clone(),
            handshakes: shared.handshakes.clone(),
            permit,
        });
        spawn_conn(&shared, conn, place);
    }
}

/// Starts the task of `conn` and keeps its abort handle until it ends. With a handshake `place` (an `Implicit`
/// listener), the task runs the TLS handshake first, and the handler gets only a connection whose handshake passed.
fn spawn_conn(shared: &Arc<Shared>, conn: Conn, place: Option<OwnedSemaphorePermit>) {
    let id = shared.next_task.fetch_add(1, Ordering::Relaxed);
    shared.running.send_modify(|count| *count += 1);
    let guard = TaskGuard { shared: shared.clone(), id };
    let handler = shared.handler.clone();
    let tls = shared.tls.clone();
    let counters = shared.counters.clone();
    let serving = async move {
        let conn = match (place, tls) {
            (None, _) => conn,
            (Some(place), Some(tls)) => match conn.upgrade(&tls, place).await {
                Ok(conn) => conn,
                // `upgrade` counted the failure and wrote its line.
                Err(_) => return,
            },
            // `serve` refuses an `Implicit` listener with no TLS; `serve_from` takes one, and it has no handshake.
            (Some(_), None) => {
                Counters::add(&counters.closed_handshake);
                return;
            }
        };
        handler.serve(conn).await;
    };
    // The lock is held over the spawn: a task that ends at once removes its entry only after the entry is in.
    let mut tasks = shared.tasks.lock().unwrap_or_else(PoisonError::into_inner);
    let task = ferrobase_spawn::spawn(async move {
        let _guard = guard;
        serving.await;
    });
    tasks.insert(id, task.abort_handle());
}

/// Removes its task from the listener when the task ends or is aborted.
struct TaskGuard {
    shared: Arc<Shared>,
    id: u64,
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.shared.tasks.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.id);
        self.shared.running.send_modify(|count| *count = count.saturating_sub(1));
    }
}

#[cfg(test)]
mod tests {
    //! The summary of the throttle refusals, as the summary of the caps is tested (`ferrobase-tls/tests/conn_cap.rs`): one
    //! `warn` line a minute of the test clock, with the count and no address. No test sleeps.
    use std::sync::Arc;
    use std::time::Duration;

    use ferrobase_data::TestClock;
    use ferrobase_testlog::{Capturing, Event};

    use super::ThrottleLog;

    const MINUTE: Duration = Duration::from_secs(60);

    fn warns(log: &Capturing) -> Vec<Event> {
        log.all()
            .into_iter()
            .filter(|line| line.level == tracing::Level::WARN && line.field("event") == Some("listen_conn_refused"))
            .collect()
    }

    #[test]
    fn throttle_refusals_are_one_warn_line_a_minute_with_the_count_only() {
        ferrobase_testlog::keep_call_sites_open();
        let log = Capturing::start();
        let clock = TestClock::at(1_000_000);
        let summary = ThrottleLog::new(Arc::new(clock.clone()));

        // The first refusal writes its line at once; the next two in the same minute add to the count only.
        summary.refused();
        let lines = warns(&log);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].field("count"), Some("1"));
        assert_eq!(lines[0].field("reason"), Some("throttle"));
        summary.refused();
        summary.refused();
        assert_eq!(warns(&log).len(), 1, "no second line in the same minute");

        // A minute later, the next refusal writes the line with the count since the last one: the two and itself.
        clock.advance(MINUTE);
        summary.refused();
        let lines = warns(&log);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].field("count"), Some("3"));
        assert!(lines.iter().all(|line| line.field("peer").is_none()), "no address at warn: {lines:?}");
    }
}
