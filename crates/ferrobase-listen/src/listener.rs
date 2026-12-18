//! A listener: the accept loops of its sockets, the checks of each connection, the tasks of the handler, and the stop.
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::database::SystemClock;
use ferrobase_tls::conn_cap::{CapRefusal, ConnCap};
use ferrobase_tls::mail::MailTls;
use tokio::sync::{OwnedSemaphorePermit, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::accept::Accept;
use crate::conn::{Conn, Parts};
use crate::counts::{Counters, ListenerCounts};
use crate::tls::Handshakes;
use crate::{ConnThrottle, Handler, ListenError, ListenLimits, TlsMode};

/// The wait after an accept error that is not an error of one connection (for example no free file descriptor), so the
/// loop does not spin.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_secs(1);

/// What the accept loops and the connection tasks of one listener share.
struct Shared {
    mode: TlsMode,
    tls: Option<MailTls>,
    /// One cap for all the sockets of the listener (ruling 3).
    cap: ConnCap,
    /// The handshake places and the handshake limit, for all the sockets and each STARTTLS (ruling 7).
    handshakes: Arc<Handshakes>,
    throttle: Arc<dyn ConnThrottle>,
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
        let mut accepts: Vec<Box<dyn Accept>> = Vec::with_capacity(sockets.len());
        for socket in sockets {
            socket.set_nonblocking(true).map_err(|_| ListenError::Socket)?;
            accepts.push(Box::new(tokio::net::TcpListener::from_std(socket).map_err(|_| ListenError::Socket)?));
        }
        Ok(Listener::serve_from(accepts, mode, tls, limits, throttle, handler, stop))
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
        let loops: Vec<JoinHandle<()>> = accepts.into_iter().map(|accept| tokio::spawn(accept_loop(accept, shared.clone()))).collect();
        *shared.accepts.lock().unwrap_or_else(PoisonError::into_inner) = loops;
        let watched = shared.clone();
        let grace = limits.grace;
        let watcher = tokio::spawn(async move {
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
        let accepts = std::mem::take(&mut *self.accepts.lock().unwrap_or_else(PoisonError::into_inner));
        for accept in &accepts {
            accept.abort();
        }
        // An accept loop can spawn a connection task until its abort takes effect; after this no new task starts.
        for accept in accepts {
            let _ = accept.await;
        }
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
        let (stream, peer) = match accept.accept().await {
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
            continue;
        }
        Counters::add(&shared.counters.accepted);
        tracing::debug!(event = "listen_conn_accepted", %peer, "a connection was accepted");
        if let Err(error) = stream.set_nodelay(true) {
            tracing::debug!(%error, "cannot set TCP_NODELAY on a connection");
        }
        let local = match stream.local_addr() {
            Ok(local) => local,
            Err(error) => {
                tracing::debug!(%error, "cannot read the local address of a connection");
                continue;
            }
        };
        let conn = Conn::plain(Parts {
            stream,
            peer,
            local,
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
    let task = tokio::spawn(async move {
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
