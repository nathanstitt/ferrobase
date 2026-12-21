//! The JS listeners of `serve` (plan 3c-2, Task 6; spec 8.2-8.12): one mail-1a `Listener`, in `TlsMode::Plain` (ruling
//! 22), that serves the sockets of all bound JS listener names, whose handler is the framed handler of the name of each
//! socket; the bridge from that handler to the pool of the live generation ([`LiveListenerCalls`]); and the check of a
//! bearer for `ctx.authenticate` ([`AuthListenerAuth`]).
//!
//! The rules that keep a peer inside its rights:
//! - The caps (`listeners.maxConnections`, `listeners.maxConnectionsPerAddress`, for all JS names together) and throttle
//!   class L are mail-1a's: a connection over them is closed with no byte before the framed handler or the pool sees it.
//! - A connection holds the generation of its accept; a generation that does not define the listener gets no call. At a
//!   swap, each connection of the old generation closes: an idle one at once, a busy one when its call ends (spec 8.9).
//! - The identity of a connection is in Rust (`ListenerSlot`), never in the state; each failed `ctx.authenticate`
//!   counts one failure in throttle class T for the address of the peer, and an address over the limit of class T gets
//!   no check of its token.
//! - The calls of one connection run one at a time, in the order of the frames: the framed handler waits for the end of
//!   a call before it reads the next frame.
//!
//! No `static` holds any of it: the service is a value of one start of `serve`.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_auth::http::address::limit_key;
use ferrobase_auth::throttle::{LimitClass, Throttle, ThrottleKey};
use ferrobase_data::Clock;
use ferrobase_js::listener_call::{AuthFuture, WriteFuture};
use ferrobase_js::{
    ConnIdentity, ListenerAuth, ListenerAuthError, ListenerCallFailure, ListenerCallInput, ListenerEntry, ListenerOutput, ListenerSlot,
    Pool, RouteHold,
};
use ferrobase_listen::framed::calls::CallFuture;
use ferrobase_listen::framed::{
    ByteBudget, CallEnd, CallFailure, CallResult, ConnInfo, FramedCounts, FramedHandler, FramedShared, HeldFrame, IdSource, ListenerCalls,
    ListenerConnection, ListenerSpec, StopKind, UlidIds, WriteError, Writer,
};
use ferrobase_listen::{
    Conn, ConnThrottle, DEFAULT_GRACE, FrameLimits, Handler, ListenError, ListenLimits, Listener, ListenerCounts, NextFrame, TlsMode,
};
use ferrobase_sync::auth::{AuthRefusal, Authenticator};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::listener_settings::ListenerSettings;
use crate::live::Live;
use crate::routes_http::{recheck_of, route_identity};

/// The handshake limit of a JS listener: no handshake runs in `TlsMode::Plain` (ruling 22).
const HANDSHAKE: Duration = Duration::from_secs(10);

/// The pool of the current code, or `None` when the server stops.
type CurrentPool = Arc<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>;

/// Where the service finds the code of a new connection: the pool of the current code, and the count of the swaps of the
/// code (spec 8.9). `serve` reads its live generation, which an operation or a reload replaces; a backend of `dev` has
/// one pool, and a change of the code starts a new backend with a new service, so it has no swaps.
#[derive(Clone)]
pub(crate) struct CodeSource {
    pool: CurrentPool,
    /// `None`: the code never changes under the service.
    swaps: Option<watch::Receiver<u64>>,
}

impl CodeSource {
    /// The live generation of `serve`: its watch of the replacements is the count of the swaps.
    pub(crate) fn live(live: &Arc<Live>) -> CodeSource {
        let weak = Arc::downgrade(live);
        CodeSource { pool: Arc::new(move || weak.upgrade().map(|live| live.current().pool.clone())), swaps: Some(live.replaced()) }
    }

    /// One pool, which never swaps (a backend of `dev`). The service does not keep the pool alive.
    pub(crate) fn pool(pool: &Arc<Pool>) -> CodeSource {
        let weak = Arc::downgrade(pool);
        CodeSource { pool: Arc::new(move || weak.upgrade()), swaps: None }
    }
}

/// What the service and its handles share.
struct Served {
    /// The one listener of all JS names, until the stop takes it; `None` when no JS name is bound.
    listener: Mutex<Option<Listener>>,
    /// The closes of the framed connections of each JS name, by full name.
    framed: BTreeMap<String, Arc<FramedCounts>>,
    /// The connections whose handler ended, on all names: each socket is closed and its cap place is free.
    ended: Arc<watch::Sender<u64>>,
    /// The connections whose handler runs now, on all names (an aborted handler counts as ended).
    live: Arc<watch::Sender<usize>>,
    /// The bridge to the pool.
    calls: Arc<LiveListenerCalls>,
}

impl Served {
    fn listener(&self) -> std::sync::MutexGuard<'_, Option<Listener>> {
        self.listener.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The JS listeners of one start of `serve`: one mail-1a `Listener` that serves the sockets of each bound JS name, so
/// that `listeners.maxConnections` and `listeners.maxConnectionsPerAddress` cap the connections of all JS listeners
/// together (spec 8.10, over plan ruling 22); its handler picks the name of a connection by its local address. The
/// counts, and the stop.
pub struct JsListeners {
    served: Arc<Served>,
    /// The stop watch of the listener (`FramedShared::stop`). Each connection of this service has the watch of its
    /// generation ([`Generations`]), so this one is only a second path of the stop.
    kind: watch::Sender<StopKind>,
    /// The task that watches the swaps ([`watch_swaps`]).
    swaps: Option<tokio::task::JoinHandle<()>>,
    /// The stop watch of the listener; it is never sent: [`JsListeners::stop`] stops the listener itself.
    _stop: watch::Sender<bool>,
}

/// A handle on the counts of the service, for the tests of the binary and for metrics.
#[derive(Clone)]
pub struct ListenerHandle(Arc<Served>);

impl ListenerHandle {
    /// The counts of the JS name `name` (its full name): the counts of mail-1a's layer, which are those of all JS names
    /// together (one cap, one listener), and the closes of the framed connections of the name. `None` for a name that is
    /// not bound, or after the stop.
    #[must_use]
    pub fn counts(&self, name: &str) -> Option<(ListenerCounts, Arc<FramedCounts>)> {
        let framed = self.0.framed.get(name)?.clone();
        let counts = self.0.listener().as_ref().map(Listener::counts)?;
        Some((counts, framed))
    }

    /// The connections that reached the server code: each one that the caps and the throttle admitted and whose
    /// generation defines the listener.
    #[must_use]
    pub fn connects(&self) -> u64 {
        self.0.calls.connects.load(Ordering::SeqCst)
    }

    /// A watch of the count of the connections whose handler ended: after a change, the socket of each of them is closed
    /// and its place of the caps is free.
    #[must_use]
    pub fn ended(&self) -> watch::Receiver<u64> {
        self.0.ended.subscribe()
    }
}

/// The handler of the one listener: the framed handler of the JS name whose socket took the connection (by its local
/// address), with the count of its ends: the connection (and its place of the caps) drops when that future ends.
struct ByName {
    handlers: HashMap<SocketAddr, FramedHandler>,
    ended: Arc<watch::Sender<u64>>,
    live: Arc<watch::Sender<usize>>,
}

/// One running handler in the count `live`; the drop takes it out, also when the layer aborts the task.
struct Running(Arc<watch::Sender<usize>>);

impl Running {
    fn new(live: &Arc<watch::Sender<usize>>) -> Running {
        live.send_modify(|count| *count += 1);
        Running(live.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

impl Handler for ByName {
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let ended = self.ended.clone();
        let running = Running::new(&self.live);
        let serving = self.handlers.get(&conn.local()).map(|framed| framed.serve(conn));
        Box::pin(async move {
            // A connection on a socket that no name has cannot come: each socket of the listener is the socket of a name.
            if let Some(serving) = serving {
                serving.await;
            }
            drop(running);
            ended.send_modify(|count| *count += 1);
        })
    }
}

impl JsListeners {
    /// Serves the sockets of each bound JS name of `sockets`: one mail-1a `Listener` in `TlsMode::Plain` (ruling 22) with
    /// the caps of `settings` for all names together (spec 8.10), the throttle `throttle` (class L), and the framed handler
    /// of each name over the pool of `code`. `auth` checks the bearers of `ctx.authenticate`; the time limits of the
    /// connections run on `clock`.
    ///
    /// # Errors
    /// A socket that the layer cannot use, or whose local address cannot be read (`ListenError::Socket`); no Tokio
    /// runtime (`ListenError::NoRuntime`).
    pub(crate) fn start(
        sockets: Vec<(ListenerEntry, Vec<TcpListener>)>,
        code: CodeSource,
        auth: Arc<dyn ListenerAuth>,
        throttle: Arc<dyn ConnThrottle>,
        settings: &ListenerSettings,
        clock: Arc<dyn Clock>,
    ) -> Result<JsListeners, ListenError> {
        // The task of the swaps and the listener need a runtime; without one `spawn` panics (also with no bound name).
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| ListenError::NoRuntime)?;
        let CodeSource { pool, swaps } = code;
        let calls = Arc::new(LiveListenerCalls {
            generations: Arc::new(Generations::new(pool.clone())),
            pool,
            auth,
            limit: settings.call_limit,
            wait: settings.wait,
            connects: AtomicU64::new(0),
        });
        let budget = ByteBudget::new(settings.buffer_bytes());
        let ids: Arc<dyn IdSource> = Arc::new(UlidIds::new(clock.clone()));
        let (kind, kinds) = watch::channel(StopKind::Run);
        let (stop, stops) = watch::channel(false);
        let ended = Arc::new(watch::channel(0).0);
        let live = Arc::new(watch::channel(0).0);
        let limits = ListenLimits {
            max_open: settings.max_connections,
            max_per_peer: settings.max_per_address,
            pending_handshakes: 1,
            handshake: HANDSHAKE,
            grace: DEFAULT_GRACE,
        };
        let mut all = Vec::new();
        let mut handlers = HashMap::new();
        let mut framed = BTreeMap::new();
        for (entry, sockets) in sockets {
            let counts = Arc::new(FramedCounts::new());
            let shared = Arc::new(FramedShared {
                calls: calls.clone(),
                budget: budget.clone(),
                clock: clock.clone(),
                counts: counts.clone(),
                frame_limit: settings.frame,
                stop: kinds.clone(),
                ids: ids.clone(),
            });
            let spec = ListenerSpec {
                name: entry.name.clone(),
                limits: FrameLimits { max_line: entry.options.max_line, max_frame: entry.options.max_frame },
                idle: entry.options.idle,
                close_reply: entry.options.close_reply.clone(),
            };
            for socket in sockets {
                let local = socket.local_addr().map_err(|_| ListenError::Socket)?;
                handlers.insert(local, FramedHandler { spec: spec.clone(), shared: shared.clone() });
                all.push(socket);
            }
            framed.insert(entry.name, counts);
        }
        let listener = if all.is_empty() {
            None
        } else {
            let handler = Arc::new(ByName { handlers, ended: ended.clone(), live: live.clone() });
            Some(Listener::serve(all, TlsMode::Plain, None, limits, throttle, handler, stops)?)
        };
        // The swaps (spec 8.9, fact B5): the task ends when the live value drops (its watch ends), or at the stop.
        let swaps = swaps.and_then(|replaced| {
            let defined = defined_names(&*(calls.pool)()?);
            let bound = framed.keys().cloned().collect();
            Some(ferrobase_log::spawn_on(&runtime, watch_swaps(calls.pool.clone(), replaced, calls.generations.clone(), bound, defined)))
        });
        let served = Arc::new(Served { listener: Mutex::new(listener), framed, ended, live, calls });
        Ok(JsListeners { served, kind, swaps, _stop: stop })
    }

    /// The counts of the listener `name` (see [`ListenerHandle::counts`]).
    #[must_use]
    pub fn counts(&self, name: &str) -> Option<(ListenerCounts, Arc<FramedCounts>)> {
        self.handle().counts(name)
    }

    /// A handle on the counts that outlives a move of the service.
    #[must_use]
    pub fn handle(&self) -> ListenerHandle {
        ListenerHandle(self.served.clone())
    }

    /// The stop of `serve` (spec 8.9): the listener stops accepting, each connection gets the close reply and closes,
    /// and a call in flight is cut at the grace time of mail-1a. One `info` line `listeners_stopped` gives the count of
    /// the connections that were open.
    pub async fn stop(self) {
        let listener = self.served.listener().take();
        let count = listener.as_ref().map_or(0, |listener| listener.counts().open);
        if let Some(swaps) = &self.swaps {
            swaps.abort();
        }
        self.served.calls.generations.stop();
        self.kind.send_replace(StopKind::Stop);
        if let Some(listener) = listener {
            listener.stop(DEFAULT_GRACE).await;
        }
        tracing::info!(event = "listeners_stopped", count, "listeners_stopped: the JS listeners stopped and closed {count} connections");
    }

    /// `listeners.callLimitMs`: the time limit of one listener call.
    #[must_use]
    pub fn call_limit(&self) -> Duration {
        self.served.calls.limit
    }

    /// The swap stop of a `dev` restart (spec 8.9, 8.13): the listener stops accepting (a peer that connects now waits in
    /// the backlog of the kept socket for the next backend), each connection gets `StopKind::Swap` (an idle one gets the
    /// close reply at once, a busy one closes when its call ends), and the wait ends when no connection is open, or when
    /// `cut` ends (the caller's bound). Then the stop of [`JsListeners::stop`] runs: a call that still runs is cut as at a
    /// stop. The swap is never refused because of listeners.
    pub async fn swap_stop(self, cut: impl Future<Output = ()>) {
        let listener = self.served.listener().take();
        if let Some(listener) = &listener {
            listener.stop_accepts().await;
        }
        let count = listener.as_ref().map_or(0, |listener| listener.counts().open);
        self.served.calls.generations.retire();
        let mut live = self.served.live.subscribe();
        let ended = tokio::select! {
            biased;
            // The sender lives in `served`, which `self` holds: the wait cannot fail.
            _ = live.wait_for(|running| *running == 0) => true,
            () = cut => false,
        };
        if ended {
            tracing::info!(
                event = "listeners_swapped",
                count,
                "listeners_swapped: the JS listeners closed {count} connections of the old code"
            );
        } else {
            let running = *live.borrow();
            tracing::warn!(
                event = "listeners_cut",
                count = running,
                "listeners_cut: {running} calls of the old code did not end in the wait of the restart; they are cut"
            );
        }
        *self.served.listener() = listener;
        self.stop().await;
    }
}

/// The full names of the listeners that the code of `pool` defines.
fn defined_names(pool: &Pool) -> BTreeSet<String> {
    pool.registrations().listeners.keys().cloned().collect()
}

/// The task of the swaps (spec 8.9, ruling 26, fact B5): after each replacement of the live generation, each connection
/// of an old generation gets `StopKind::Swap` ([`Generations::sweep`]); a bound listener (`bound`) that the new
/// generation drops gets one `warn` line `listener_not_defined`, and a listener that it adds and that has no socket one
/// `warn` line `listener_not_bound`. `defined` is what the generation before defines. It ends when the live value drops.
async fn watch_swaps(
    pool: CurrentPool,
    mut replaced: watch::Receiver<u64>,
    generations: Arc<Generations>,
    bound: BTreeSet<String>,
    mut defined: BTreeSet<String>,
) {
    while replaced.changed().await.is_ok() {
        generations.sweep();
        let Some(now) = pool().map(|pool| defined_names(&pool)) else { return };
        for name in bound.iter().filter(|name| defined.contains(*name) && !now.contains(*name)) {
            tracing::warn!(
                event = "listener_not_defined",
                listener = %name,
                "listener_not_defined: the new server code does not define the listener {name}; its socket stays open, and each new connection closes with no byte"
            );
        }
        for name in now.iter().filter(|name| !defined.contains(*name) && !bound.contains(*name)) {
            tracing::warn!(
                event = "listener_not_bound",
                listener = %name,
                "listener_not_bound: the new server code defines the listener {name}; it is not bound until a restart of serve"
            );
        }
        defined = now;
    }
}

/// The stop watches of the generations of the server code that the connections hold (spec 8.9, ruling 25): one watch
/// for each generation (a pool and the number of its code), for the connections of all names on it. A watch is `Run`
/// while its generation is current, `Swap` from the swap that makes it old, and `Stop` at the stop. One watch for all
/// generations does not do: its value stays `Swap` after a swap, so a connection of the new generation would read it and
/// close.
struct Generations {
    pool: CurrentPool,
    state: Mutex<GenerationState>,
}

#[derive(Default)]
struct GenerationState {
    watches: Vec<GenerationWatch>,
    stopped: bool,
    /// The code of the service is old as a whole (the swap stop of `dev`): each watch is `Swap`.
    retired: bool,
}

struct GenerationWatch {
    pool: Weak<Pool>,
    number: u64,
    kind: watch::Sender<StopKind>,
}

impl GenerationWatch {
    fn is(&self, pool: &Arc<Pool>, number: u64) -> bool {
        std::ptr::eq(self.pool.as_ptr(), Arc::as_ptr(pool)) && self.number == number
    }

    fn is_current(&self, current: Option<&(Arc<Pool>, u64)>) -> bool {
        current.is_some_and(|(pool, number)| self.is(pool, *number))
    }
}

impl Generations {
    fn new(pool: CurrentPool) -> Generations {
        Generations { pool, state: Mutex::new(GenerationState::default()) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, GenerationState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current pool and the number of its code; `None` when the server stops.
    fn current(&self) -> Option<(Arc<Pool>, u64)> {
        let pool = (self.pool)()?;
        let number = pool.generation().0;
        Some((pool, number))
    }

    /// The watch of the generation `number` of `pool`, for a connection that holds it. The current generation is read
    /// under the lock, as [`Generations::sweep`] reads it: a swap that the sweep did not see yet makes the watch `Swap`
    /// here, so no connection of an old generation keeps a watch that stays `Run`.
    fn watch(&self, pool: &Arc<Pool>, number: u64) -> watch::Receiver<StopKind> {
        let mut state = self.state();
        let current = self.current();
        state.watches.retain(|watch| watch.kind.receiver_count() > 0 || watch.is_current(current.as_ref()));
        if let Some(found) = state.watches.iter().find(|watch| watch.is(pool, number)) {
            return found.kind.subscribe();
        }
        let kind = if state.stopped {
            StopKind::Stop
        } else if state.retired {
            StopKind::Swap
        } else if current.as_ref().is_some_and(|(current, at)| Arc::ptr_eq(current, pool) && *at == number) {
            StopKind::Run
        } else {
            StopKind::Swap
        };
        let (sender, receiver) = watch::channel(kind);
        state.watches.push(GenerationWatch { pool: Arc::downgrade(pool), number, kind: sender });
        receiver
    }

    /// After a replacement of the live generation: each watch of a generation that is not current now gets `Swap`.
    fn sweep(&self) {
        let mut state = self.state();
        let current = self.current();
        for watch in &state.watches {
            if !watch.is_current(current.as_ref()) {
                watch.kind.send_if_modified(|kind| {
                    let run = *kind == StopKind::Run;
                    if run {
                        *kind = StopKind::Swap;
                    }
                    run
                });
            }
        }
        state.watches.retain(|watch| watch.kind.receiver_count() > 0 || watch.is_current(current.as_ref()));
    }

    /// The swap stop of `dev`: the code of each generation is old, so each watch that is `Run` gets `Swap`, and so does
    /// each watch made later.
    fn retire(&self) {
        let mut state = self.state();
        state.retired = true;
        for watch in &state.watches {
            watch.kind.send_if_modified(|kind| {
                let run = *kind == StopKind::Run;
                if run {
                    *kind = StopKind::Swap;
                }
                run
            });
        }
    }

    /// The stop: each watch gets `Stop`, and so does each watch made later.
    fn stop(&self) {
        let mut state = self.state();
        state.stopped = true;
        for watch in &state.watches {
            watch.kind.send_replace(StopKind::Stop);
        }
    }
}

/// The bridge from the framed handler to the pool of the current code (ruling 13).
pub struct LiveListenerCalls {
    pool: CurrentPool,
    /// The stop watch of each generation that a connection holds.
    generations: Arc<Generations>,
    auth: Arc<dyn ListenerAuth>,
    /// `listeners.callLimitMs`.
    limit: Duration,
    /// `listeners.waitMs`.
    wait: Duration,
    /// The connections that got a hold on a generation that defines their listener.
    connects: AtomicU64,
}

impl ListenerCalls for LiveListenerCalls {
    fn connect(&self, info: &ConnInfo) -> Option<Box<dyn ListenerConnection>> {
        let pool = (self.pool)()?;
        let (hold, entry) = pool.hold_listener(&info.listener)?;
        // After the hold: a swap after this point either is seen here or sends `Swap` on the watch.
        let stop = self.generations.watch(&pool, hold.generation());
        self.connects.fetch_add(1, Ordering::SeqCst);
        Some(Box::new(LiveConnection {
            pool,
            hold,
            stop,
            entry,
            // Spec 7 `peer.address`: the address of the peer, with no port (the key of its caps and of its throttle).
            peer: info.peer.ip().to_string(),
            connection: info.connection.clone(),
            state: None,
            slot: None,
            auth: self.auth.clone(),
            limit: self.limit,
            wait: self.wait,
        }))
    }
}

/// One connection on the generation of its accept: its state (JSON that Rust never reads) and its slot.
struct LiveConnection {
    pool: Arc<Pool>,
    /// The generation of the accept: each call of the connection runs on it (spec 8.9).
    hold: RouteHold,
    /// The stop watch of the generation of `hold`.
    stop: watch::Receiver<StopKind>,
    entry: ListenerEntry,
    peer: String,
    connection: String,
    state: Option<String>,
    /// The output and the identity of the connection; made at the first call, from the writer that the layer gives.
    slot: Option<Arc<ListenerSlot>>,
    auth: Arc<dyn ListenerAuth>,
    limit: Duration,
    wait: Duration,
}

impl LiveConnection {
    /// One call: `onConnect` with no frame, else `onFrame`. The `&mut self` of the call makes the calls of one
    /// connection run one at a time: the state that a call gives is the state of the next one.
    async fn call(&mut self, frame: Option<Bytes>, writer: Writer) -> CallEnd {
        let auth = self.auth.clone();
        let slot = self.slot.get_or_insert_with(|| Arc::new(ListenerSlot::new(Arc::new(WriterOutput(writer)), auth))).clone();
        let input = ListenerCallInput {
            listener: self.entry.name.clone(),
            connection: self.connection.clone(),
            peer: self.peer.clone(),
            state: self.state.clone(),
            frame,
        };
        // A failure is logged by the pool (`listener_busy`, `listener_result_invalid`, `listener_call_failed`), and
        // the connection closes with the close reply.
        match self.pool.listener_call(&self.hold, &self.entry, input, slot, self.limit, self.wait).await {
            Ok(answer) => {
                if let Some(state) = answer.state {
                    self.state = Some(state);
                }
                CallEnd::Done(CallResult { next: next_of(answer.next), close: answer.close })
            }
            Err(failure) => CallEnd::Close(failure_of(&failure)),
        }
    }
}

/// The reason of the close of a call that gave no answer (ruling 24).
fn failure_of(failure: &ListenerCallFailure) -> CallFailure {
    match failure {
        ListenerCallFailure::Busy => CallFailure::Busy,
        ListenerCallFailure::SessionEnded => CallFailure::SessionEnded,
        ListenerCallFailure::Invalid(_) | ListenerCallFailure::Failed(_) => CallFailure::Failed,
    }
}

impl ListenerConnection for LiveConnection {
    fn on_connect(&mut self, writer: Writer) -> Option<CallFuture<'_>> {
        if !self.entry.options.has_connect {
            return None;
        }
        Some(Box::pin(self.call(None, writer)))
    }

    fn on_frame(&mut self, frame: HeldFrame, writer: Writer) -> CallFuture<'_> {
        // The buffer owns the frame: its bytes stay in the byte budget until the engine copied them into the call and
        // dropped the buffer, before the handler runs.
        Box::pin(self.call(Some(Bytes::from_owner(frame)), writer))
    }

    fn stop(&self) -> Option<watch::Receiver<StopKind>> {
        Some(self.stop.clone())
    }
}

/// The form of the next frame, from the result of a call to the framer.
fn next_of(next: ferrobase_js::NextFrame) -> NextFrame {
    match next {
        ferrobase_js::NextFrame::Line => NextFrame::Line,
        ferrobase_js::NextFrame::Bytes(count) => NextFrame::Bytes(count),
        ferrobase_js::NextFrame::Until(text) => NextFrame::Until(text),
    }
}

/// The output buffer of a connection (the `Writer` of `ferrobase-listen`) as the output of a slot.
struct WriterOutput(Writer);

impl ListenerOutput for WriterOutput {
    fn write<'a>(&'a self, bytes: &'a [u8]) -> WriteFuture<'a> {
        Box::pin(async move { self.0.write(bytes).await.map_err(|WriteError::Gone| ferrobase_js::OutputGone) })
    }
}

/// The check of a bearer for `ctx.authenticate` (ruling 14): the `Authenticator` of 1c on a blocking thread, as a route
/// checks its bearer, and one failure in throttle class T for the address of the peer for each token that it refuses
/// (spec 8.8, 8.11).
pub struct AuthListenerAuth {
    authenticator: Arc<dyn Authenticator>,
    throttle: Arc<Throttle>,
}

impl AuthListenerAuth {
    /// The check over `authenticator`, which counts its failures in `throttle`.
    #[must_use]
    pub fn new(authenticator: Arc<dyn Authenticator>, throttle: Arc<Throttle>) -> AuthListenerAuth {
        AuthListenerAuth { authenticator, throttle }
    }
}

/// Counts one failure of `ctx.authenticate` in class T for the address `peer` (`limit_key`: /32, or /64 for IPv6).
fn fail(throttle: &Throttle, peer: IpAddr) {
    throttle.fail(LimitClass::T, &ThrottleKey::Address(limit_key(peer)));
}

impl ListenerAuth for AuthListenerAuth {
    fn authenticate(&self, token: Zeroizing<String>, peer: IpAddr) -> AuthFuture {
        let authenticator = self.authenticator.clone();
        let throttle = self.throttle.clone();
        Box::pin(async move {
            // An address over the limit of class T gets no check of its token, and the refusal does not count again (as
            // the auth routes do).
            if throttle.check(LimitClass::T, &ThrottleKey::Address(limit_key(peer))).is_err() {
                return Err(ListenerAuthError::Invalid);
            }
            let checked = token.clone();
            let check = authenticator.clone();
            let checked = ferrobase_log::spawn_blocking(move || check.authenticate(&checked)).await;
            if let Err(error) = &checked {
                // The payload of a panic can hold the text of the token (spec 8.12, 8.14): the line has only its kind.
                tracing::error!(
                    event = "listener_auth_not_ended",
                    panic = error.is_panic(),
                    cancelled = error.is_cancelled(),
                    "listener_auth_not_ended: the check of the token of a listener connection did not end"
                );
            }
            match checked {
                Ok(Ok(identity)) => {
                    // The connection reads its caller again before each call, as a route does before each write.
                    let identity = route_identity(identity, Some(recheck_of(authenticator, token)));
                    let recheck = identity.recheck.ok_or(ListenerAuthError::Unavailable)?;
                    Ok(ConnIdentity { user: identity.user, scopes: identity.scopes, recheck, mark: identity.mark })
                }
                // A read that failed says nothing of the token: it is not a failure of the peer.
                Ok(Err(AuthRefusal::Storage(_) | AuthRefusal::Busy)) | Err(_) => Err(ListenerAuthError::Unavailable),
                Ok(Err(AuthRefusal::InvalidToken | AuthRefusal::TokenExpired | AuthRefusal::SessionEnded | AuthRefusal::UserDisabled)) => {
                    fail(&throttle, peer);
                    Err(ListenerAuthError::Invalid)
                }
            }
        })
    }

    fn refused(&self, peer: IpAddr) {
        fail(&self.throttle, peer);
    }
}

/// The parts of the service that a test of the binary reads (feature `test-support`): the start fills them.
#[cfg(feature = "test-support")]
#[derive(Default)]
pub struct ListenerProbe {
    throttle: std::sync::OnceLock<Arc<Throttle>>,
    handle: std::sync::OnceLock<ListenerHandle>,
}

#[cfg(feature = "test-support")]
impl ListenerProbe {
    /// Keeps the auth throttle and the handle of the service of a start.
    pub(crate) fn fill(&self, throttle: Arc<Throttle>, handle: ListenerHandle) {
        let _ = self.throttle.set(throttle);
        let _ = self.handle.set(handle);
    }

    /// The throttle of the auth service of the start: class T of `ctx.authenticate`, class L of the listeners.
    #[must_use]
    pub fn throttle(&self) -> Option<Arc<Throttle>> {
        self.throttle.get().cloned()
    }

    /// The handle of the listener service of the start.
    #[must_use]
    pub fn handle(&self) -> Option<ListenerHandle> {
        self.handle.get().cloned()
    }
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use std::net::{IpAddr, SocketAddr};
    use std::sync::Arc;

    use ferrobase_js::listener_call::AuthFuture;
    use ferrobase_js::{CallError, ListenerAuth, ListenerAuthError, ListenerCallFailure};
    use ferrobase_listen::framed::{CallFailure, CloseReason};
    use ferrobase_listen::{ConnThrottle, ListenError};
    use zeroize::Zeroizing;

    use super::{CodeSource, JsListeners, failure_of};
    use crate::listener_settings::ListenerSettings;

    struct NoAuth;

    impl ListenerAuth for NoAuth {
        fn authenticate(&self, _token: Zeroizing<String>, _peer: IpAddr) -> AuthFuture {
            Box::pin(async { Err(ListenerAuthError::Invalid) })
        }

        fn refused(&self, _peer: IpAddr) {}
    }

    struct Admit;

    impl ConnThrottle for Admit {
        fn admit(&self, _peer: SocketAddr) -> bool {
            true
        }
    }

    fn start_with_no_socket() -> Result<JsListeners, ListenError> {
        let code = CodeSource { pool: Arc::new(|| None), swaps: None };
        let clock = Arc::new(ferrobase_data::SystemClock);
        JsListeners::start(Vec::new(), code, Arc::new(NoAuth), Arc::new(Admit), &ListenerSettings::default(), clock)
    }

    /// The start needs a Tokio runtime also when no JS name is bound (its doc says so): outside one it is
    /// `ListenError::NoRuntime`, not a panic of `tokio::spawn`. The twin: in a runtime it starts.
    #[test]
    fn the_start_needs_a_runtime() {
        assert!(matches!(start_with_no_socket(), Err(ListenError::NoRuntime)), "no runtime: refused");
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let started = runtime.block_on(async { start_with_no_socket().map(drop) });
        assert!(started.is_ok(), "in a runtime: {started:?}");
    }

    /// Ruling 24: each failure of a listener call closes with its own reason.
    #[test]
    fn each_failure_of_a_call_has_its_reason() {
        let cases = [
            (ListenerCallFailure::Busy, CallFailure::Busy, CloseReason::Busy),
            (ListenerCallFailure::SessionEnded, CallFailure::SessionEnded, CloseReason::SessionEnded),
            (ListenerCallFailure::Invalid("state".to_string()), CallFailure::Failed, CloseReason::CallFailed),
            (ListenerCallFailure::Failed(CallError::Recreated("thread_ended")), CallFailure::Failed, CloseReason::CallFailed),
        ];
        for (failure, wanted, reason) in cases {
            assert_eq!(failure_of(&failure), wanted, "{failure:?}");
            assert_eq!(wanted.reason(), reason, "{failure:?}");
        }
    }
}
