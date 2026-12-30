//! The dev session (spec 6): one loop from a change batch to the events and the frames of the pages.
//!
//! The loop takes the batches of the change source, the events of the dev sockets and the requests of the lazy path,
//! one at a time: a batch, a client event and a lazy compile never run at the same time. For one merged batch it runs
//! the web task (a new engine for a config change, a full build for a route change, else the changed files), reads
//! `public/` again, runs the styles step, and then sends one frame to each page by the table of spec 10, and one event.
//! The router of the session reads the site, the current backend and the sockets; it sends each lazy request to the
//! loop, which owns the engine.
mod native;

// Only the test hooks (feature `test-support`) name the gates outside the session.
#[cfg(feature = "test-support")]
pub(crate) use native::NativeGates;
use native::{NativeRoutes, NativeSide};

use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::Instant,
};

use anyhow::Context;
use axum::{
    Router,
    extract::{ConnectInfo, Query, RawQuery, Request, WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use ferrobase_build::{
    Diagnostic, Platform, ReactCompilerReport,
    dev::{
        ClientUpdate, DevOptions, DevOutput, DevStyles, DevStylesheet, DevWeb, ExternalIds, LazyError, PageChange, StyleStep, Task,
        payload_url,
    },
    process_environment,
};
use ferrobase_js::Pool;
use ferrobase_sync::limits::AllowedOrigin;
use ferrobase_sync::server::{Hub, upgrade_on};
use tokio::sync::{broadcast, mpsc, oneshot};

use super::change::{ChangeKind, ChangeSource, FileChange, Waiting, merge};
use super::classify::{Classes, ClientDirs, Layout, app_path, classify, fold};
use super::clients::{ClientEvent, Clients, DEV_SHELL, PageState, PageWait, is_client_id};
use super::events::{Address, BackendState, BuildState, CompilerCounts, Event, NativeState};
use super::frames::{ClientPlatform, CssUpdate, ErrorBody, ErrorKind, JsUpdate, ServerFrame, page_errors};
use super::guard::{self, Lists};
use super::lan::Lan;
use super::missing::{self, CaseRule};
use super::native_sockets::{MessageQuery, StockSockets};
use super::rules::{Action, Decision, Facts, PageUpdate, decide};
use super::secret::SessionSecret;
use super::site::DevSite;
use super::symbolicate::NativeMaps;
use super::watcher::{WatchControl, WatchRoots, companion_roots};
use crate::backend::{
    AuthInputs, Backend, BackendInputs, Control, STOP_LIMIT, SharedWork, StartFailure, Stop, StopError, schema_pending,
    start_backend_control, start_backend_with,
};
#[cfg(feature = "test-support")]
use crate::test_hooks::NativeHooks;
use crate::{
    DataDirLock, Settings,
    build_command::{printable, printable_lines},
    files_http, lock_data_dir, push_http, routes_http,
    rust_runtime::{RoutesSource, RustRoutes, TopLevel},
};
use ferrobase_data::files::Files;
/// What a dev session is made from.
pub struct SessionOptions {
    /// The app directory.
    pub app: PathBuf,
    /// The data directory: the database, and the React Compiler cache in `cache`.
    pub data: PathBuf,
    /// Whether the build prepares React Fast Refresh (`--no-fast-refresh` turns it off).
    pub fast_refresh: bool,
    /// The control of the file watcher that gave the change source: the session adds and removes the roots that a new
    /// package set needs (ruling 17).
    pub watch: Arc<dyn WatchControl>,
    /// The settings of the backend.
    pub settings: Settings,
    /// The port of the listener, which the caller bound before the start: the request checks need it
    /// (`guard::check`).
    pub port: u16,
    /// The threads of the backend that a stop cancelled. A caller that cancels [`DevSession::start`] waits for them with
    /// [`BackendThreads::end`]; [`DevSession::run_until`] waits for them itself.
    pub threads: BackendThreads,
    /// The platforms that get a native engine (`--native`, spec 6 of 5e), sorted, with no duplicate.
    pub native: Vec<Platform>,
    /// The LAN listener (`--lan` and `--device`, spec 13 of 5e), or none. The caller binds it on the same port.
    pub lan: Option<Lan>,
    /// The port of the LAN listener when a test binds it on a port of its own (a second loopback port): the sync origins
    /// of the hub name this port for the LAN address. `None`: the port of the loopback listener.
    #[cfg(feature = "test-support")]
    pub lan_port: Option<u16>,
    /// The HTTPS listeners of `--tls` (spec 14 of 5e), or none. The caller binds them before the start.
    pub tls: Option<SessionTls>,
    /// `--seed`: `Some(env)` seeds at the start; the name is the one that `--env` gave, if any (plan 4d, ruling 21).
    pub seed: Option<Option<String>>,
}

/// The HTTPS listeners of a session (`--tls`): one beside each HTTP listener, on one port.
#[derive(Debug, Clone)]
pub struct SessionTls {
    /// The port of each HTTPS listener (bound already, so never 0).
    pub port: u16,
    /// The certificate of the development CA, as PEM text (never the key): the answer of [`super::tls::CA_PATH`].
    pub ca_pem: String,
}

/// The threads of the backend of one session (rulings after Task 29): a start or a stop of a backend whose future a stop
/// of the session dropped goes on, on its own thread. [`BackendThreads::end`] waits for each of them; until then each
/// keeps the lock of the data directory, so a migration commits or rolls back, and a database stops, before the process
/// can exit. A clone shares them.
#[derive(Clone, Default)]
pub struct BackendThreads {
    cancelled: Arc<std::sync::Mutex<std::collections::VecDeque<Cancelled>>>,
    /// The databases that the starts opened, as weak references: the last close of a second signal reaches a start that
    /// still runs (review 29).
    starting: Arc<std::sync::Mutex<Vec<std::sync::Weak<ferrobase_data::Database>>>>,
    #[cfg(feature = "test-support")]
    hooks: ThreadHooks,
}

/// A thread of the backend whose future was dropped, with the lock of the data directory.
struct Cancelled {
    thread: BackendThread,
    _lock: Arc<DataDirLock>,
}

/// The handle of a thread of the backend.
enum BackendThread {
    Start(tokio::task::JoinHandle<Result<Backend, StartFailure>>),
    Stop(tokio::task::JoinHandle<Result<(), StopError>>),
}

/// The test hooks of the starts of a backend: they exist before the first start.
#[cfg(feature = "test-support")]
#[derive(Clone)]
struct ThreadHooks {
    /// What the next starts of a backend do in place of a start.
    starts: Arc<std::sync::Mutex<std::collections::VecDeque<StartHook>>>,
    /// The number of the starts that a hook took, for their messages.
    hooked_starts: Arc<std::sync::atomic::AtomicU64>,
    /// The number of cancelled threads that an end waited for.
    awaited: tokio::sync::watch::Sender<u64>,
    /// A hold of the session before its first web build: the test is told, and the start waits for the release.
    first_build: Arc<std::sync::Mutex<Option<FirstBuildHold>>>,
    /// The lock of the data directory of the session, weakly: a test counts its holders in this process.
    lock: Arc<std::sync::Mutex<std::sync::Weak<DataDirLock>>>,
    /// The trim tasks that the session started, to see that each one ended.
    trims: Arc<std::sync::Mutex<Vec<tokio::task::AbortHandle>>>,
}

/// The hold of [`BackendThreads::hold_first_build`]: the sender that tells the test, the receiver of the release.
#[cfg(feature = "test-support")]
type FirstBuildHold = (oneshot::Sender<()>, oneshot::Receiver<()>);

#[cfg(feature = "test-support")]
impl Default for ThreadHooks {
    fn default() -> ThreadHooks {
        ThreadHooks {
            starts: Arc::default(),
            hooked_starts: Arc::default(),
            awaited: tokio::sync::watch::Sender::new(0),
            first_build: Arc::default(),
            lock: Arc::default(),
            trims: Arc::default(),
        }
    }
}

impl BackendThreads {
    /// Waits for each thread of the backend that a stop cancelled, with no time limit; a start that gave a backend stops
    /// it as the final stop, within `STOP_LIMIT`. The lock of the data directory is free after it (when the session
    /// holds it no more).
    ///
    /// # Errors
    ///
    /// A cancelled stop failed, or a backend of a cancelled start did not stop.
    pub async fn end(&self) -> anyhow::Result<()> {
        self.end_until(&Limit::default()).await.context("a backend that the stop cancelled did not stop")
    }

    /// [`BackendThreads::end`] with the limit `limit` for each stop. The first error of a stop is the result.
    async fn end_until(&self, limit: &Limit) -> Result<(), StopError> {
        let mut result = Ok(());
        loop {
            let next = self.cancelled.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
            let Some(Cancelled { thread, _lock: lock }) = next else { return result };
            #[cfg(feature = "test-support")]
            self.hooks.awaited.send_modify(|awaited| *awaited += 1);
            let ended = match thread {
                BackendThread::Start(handle) => {
                    tracing::info!("stopping: waiting for a start of the backend that the stop cancelled");
                    match handle.await {
                        Ok(Ok(backend)) => backend.stop_until(Stop::Final, limit.start()).await,
                        Ok(Err(failure)) => {
                            // The text log format quotes and escapes each text field (`log_format.rs`).
                            let text = format!("{:#}", failure.into_error());
                            tracing::warn!(error = %text, "a cancelled start of the backend failed");
                            Ok(())
                        }
                        Err(error) => {
                            tracing::warn!(error = %start_panic_text(error), "a cancelled start of the backend did not end");
                            Ok(())
                        }
                    }
                }
                BackendThread::Stop(handle) => {
                    tracing::info!("stopping: waiting for a stop of the backend that the stop cancelled");
                    handle.await.unwrap_or(Err(StopError::Panicked))
                }
            };
            if let Err(error) = ended
                && result.is_ok()
            {
                result = Err(error);
            }
            drop(lock);
        }
    }

    /// The thread of the next start of a backend fails before its migrations (after the starts that hooks hold already).
    #[cfg(feature = "test-support")]
    pub fn fail_start(&self) {
        self.hooks.starts.lock().unwrap_or_else(PoisonError::into_inner).push_back(StartHook::Fail);
    }

    /// The thread of the next start of a backend panics (after the starts that hooks hold already).
    #[cfg(feature = "test-support")]
    pub fn panic_start(&self) {
        self.hooks.starts.lock().unwrap_or_else(PoisonError::into_inner).push_back(StartHook::Panic);
    }

    /// The thread of the next start of a backend (after the starts that hooks hold already) waits before
    /// `start_backend`. The receiver ends when the thread waits; the start goes on when the test drops the sender.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_start(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (held, entered, release) = Held::new();
        self.hooks.starts.lock().unwrap_or_else(PoisonError::into_inner).push_back(StartHook::Hold(held));
        (entered, release)
    }

    /// As [`BackendThreads::hold_start`], after the database of the start opened, before its migrations.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_start_after_open(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (held, entered, release) = Held::new();
        self.hooks.starts.lock().unwrap_or_else(PoisonError::into_inner).push_back(StartHook::HoldAfterOpen(held));
        (entered, release)
    }

    /// The last close of a second signal for the starts of a backend that run: the writer thread of each database that a
    /// start opened and that is still alive stops, and its readers close (`Database::shutdown`), each on a thread of its
    /// own; this waits for them at most `limit`. The number of the databases that closed within the limit.
    pub async fn close_starting_within(&self, limit: std::time::Duration) -> usize {
        let databases: Vec<_> =
            self.starting.lock().unwrap_or_else(PoisonError::into_inner).iter().filter_map(std::sync::Weak::upgrade).collect();
        let closes: Vec<_> = databases
            .into_iter()
            .map(|database| {
                let (closed, on_closed) = oneshot::channel();
                ferrobase_log::spawn_thread(move || {
                    // The writer thread can have panicked: the process exits all the same.
                    let _ = database.shutdown();
                    let _ = closed.send(());
                });
                on_closed
            })
            .collect();
        let mut closed = 0;
        // The closes run at the same time, each on its thread; at the limit they go on, with no one to wait for them.
        let _ = tokio::time::timeout(limit, async {
            for close in closes {
                if close.await.is_ok() {
                    closed += 1;
                }
            }
        })
        .await;
        closed
    }

    /// The start of the session waits before its first web build, after the backend started. The receiver ends when it
    /// waits; it goes on when the test drops the sender.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_first_build(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, on_entered) = oneshot::channel();
        let (release, on_release) = oneshot::channel();
        *self.hooks.first_build.lock().unwrap_or_else(PoisonError::into_inner) = Some((entered, on_release));
        (on_entered, release)
    }

    /// The hold of [`BackendThreads::hold_first_build`], when the test asked for one.
    #[cfg(feature = "test-support")]
    async fn before_first_build(&self) {
        let hold = self.hooks.first_build.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some((entered, release)) = hold {
            // A test that is gone has no one to tell, and a dropped sender releases the start.
            let _ = entered.send(());
            let _ = release.await;
        }
    }

    /// The number of holders of the lock of the data directory in this process (the session, and each thread that it
    /// cancelled). Zero means the process let go of it: the drop of the last holder unlocks the flock (`DataDirLock`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn lock_holders(&self) -> usize {
        std::sync::Weak::strong_count(&self.hooks.lock.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The trim tasks that the session started and the ones of them that are finished (a stop ends the task it stops).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn trims(&self) -> (usize, usize) {
        let trims = self.hooks.trims.lock().unwrap_or_else(PoisonError::into_inner);
        (trims.len(), trims.iter().filter(|trim| trim.is_finished()).count())
    }

    /// Ends when an end waits for a thread of the backend that a stop cancelled.
    #[cfg(feature = "test-support")]
    pub async fn until_cancelled_awaited(&self) {
        // The sender lives as long as the threads.
        let _ = self.hooks.awaited.subscribe().wait_for(|awaited| *awaited > 0).await;
    }

    /// What the next start does: `Ok` for a real start.
    #[cfg(feature = "test-support")]
    fn next_start(&self) -> Result<(), StartHookRun> {
        let hook = self.hooks.starts.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
        match hook {
            None => Ok(()),
            Some(StartHook::Fail) => {
                let number = self.hooks.hooked_starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                Err(StartHookRun::Fail(number))
            }
            Some(StartHook::Panic) => Err(StartHookRun::Panic),
            Some(StartHook::Hold(held)) => Err(StartHookRun::Hold(held)),
            Some(StartHook::HoldAfterOpen(held)) => Err(StartHookRun::HoldAfterOpen(held)),
        }
    }
}

/// A thread of the backend that runs on when its future is dropped: the handle then goes to the cancelled threads, with
/// the lock of the data directory.
struct OnItsThread<T> {
    handle: Option<tokio::task::JoinHandle<T>>,
    threads: BackendThreads,
    lock: Arc<DataDirLock>,
    kind: fn(tokio::task::JoinHandle<T>) -> BackendThread,
}

impl<T> OnItsThread<T> {
    /// The end of the thread; `None` never happens (the handle is taken only here and in the drop).
    async fn join(mut self) -> Option<Result<T, tokio::task::JoinError>> {
        let joined = match self.handle.as_mut() {
            Some(handle) => Some(handle.await),
            None => None,
        };
        // The thread ended: nothing is left to wait for.
        drop(self.handle.take());
        joined
    }
}

impl<T> Drop for OnItsThread<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let cancelled = Cancelled { thread: (self.kind)(handle), _lock: self.lock.clone() };
            self.threads.cancelled.lock().unwrap_or_else(PoisonError::into_inner).push_back(cancelled);
        }
    }
}

/// The limit of a stop of a backend: [`STOP_LIMIT`] from the call of [`Limit::start`], or the test hook of the session.
#[derive(Clone, Default)]
struct Limit {
    #[cfg(feature = "test-support")]
    hook: tokio::sync::watch::Sender<StopLimit>,
    /// The test hooks [`BackendHooks::take_listener_cut`] and [`BackendHooks::fire_listener_cut`] of the wait of a
    /// restart for the JS calls.
    #[cfg(feature = "test-support")]
    cut: tokio::sync::watch::Sender<StopLimit>,
}

/// Ends when the test fires `hook`, or after `time` when the hook is `Time` at the first poll (a hook that the test took
/// has no time limit).
#[cfg(feature = "test-support")]
async fn hooked_limit(mut hook: tokio::sync::watch::Receiver<StopLimit>, time: std::time::Duration) {
    let timed = *hook.borrow() == StopLimit::Time;
    let fired = async move {
        // A sender that is gone (the session was dropped, and its stop runs on) fires nothing.
        if hook.wait_for(|limit| *limit == StopLimit::Fired).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = tokio::time::sleep(time), if timed => {}
        () = fired => {}
    }
}

impl Limit {
    /// The end of the wait of a restart for the JS calls ([`Backend::stop_with_cut`]): its bound from now, or the test
    /// hooks of the session.
    #[cfg(feature = "test-support")]
    fn listener_cut(&self) -> impl FnOnce(std::time::Duration) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> + Send + 'static {
        let hook = self.cut.subscribe();
        move |bound| Box::pin(hooked_limit(hook, bound))
    }

    /// The end of the wait of a restart for the JS calls: its bound from now.
    #[cfg(not(feature = "test-support"))]
    fn listener_cut(&self) -> impl FnOnce(std::time::Duration) -> tokio::time::Sleep + Send + 'static {
        tokio::time::sleep
    }

    /// The end of [`STOP_LIMIT`] from now, or the test hook [`BackendHooks::fire_stop_limit`]. The future holds no
    /// borrow (see `start_with`).
    #[cfg(feature = "test-support")]
    fn start(&self) -> impl Future<Output = ()> + Send + 'static {
        hooked_limit(self.hook.subscribe(), STOP_LIMIT)
    }

    /// The end of [`STOP_LIMIT`] from now.
    #[cfg(not(feature = "test-support"))]
    fn start(&self) -> impl Future<Output = ()> + Send + 'static {
        tokio::time::sleep(STOP_LIMIT)
    }
}

/// The capacity of the event channel: a receiver that falls behind by more loses the oldest events.
const EVENTS: usize = 1024;

/// The reason of the reload of a page that joined while the task ran: the engine gave it no update.
const JOINED_DURING_A_BUILD: &str = "joined during a build";

/// The reason of the reload of a page that comes back after a build in which the engine dropped its state.
const AWAY_DURING_A_BUILD: &str = "a build happened while the page was away";

/// The reason of the reload of a page whose route did not open, after the next good build.
const ROUTE_FAILED: &str = "a route of the page did not open";

/// What one turn of the loop did. The test hook `DevSession::turns` (feature `test-support`) records them: the order of
/// the turns shows that a batch that waits is not held off by client events and lazy requests (review of Task 23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// A change batch.
    Batch,
    /// An event of a dev socket.
    Client,
    /// A lazy request that the loop compiled.
    Lazy,
    /// A lazy request whose connection had closed: the loop dropped it.
    LazyDropped,
}

/// One entry of the turn log (`DevSession::turns`, a test hook): the turn, and whether a batch of the change source
/// waited when the loop recorded it. A turn records at its end, before the loop takes its next work: the entries from
/// the first one that saw a batch wait are the turns that ended after the batch came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnRecord {
    /// What the turn did.
    pub turn: Turn,
    /// A batch waited at the record.
    pub batch_waits: bool,
}

/// The test hooks of the backend procedure (feature `test-support`): the running database, the limit of a stop, and
/// the layout of the classes after each batch.
#[cfg(feature = "test-support")]
#[derive(Clone)]
pub struct BackendHooks {
    database: Arc<std::sync::Mutex<Option<Arc<ferrobase_data::Database>>>>,
    /// The auth service of the backend that runs, weak: a stopped backend is not kept alive.
    auth: Arc<std::sync::Mutex<std::sync::Weak<ferrobase_auth::Auth>>>,
    stop_limit: tokio::sync::watch::Sender<StopLimit>,
    listener_cut: tokio::sync::watch::Sender<StopLimit>,
    layout: Arc<std::sync::Mutex<Layout>>,
    /// The threads of the backend: the start hooks, and the waits for cancelled threads.
    threads: BackendThreads,
    /// The number of checks of the tables (step 3) that started.
    checks: tokio::sync::watch::Sender<u64>,
    /// The number of stops of a running backend for a restart (step 4) that started.
    stops: tokio::sync::watch::Sender<u64>,
    /// The hub of `/ws`, for the count of the upgrades that waited for a restart.
    hub: Arc<HubSlot>,
}

/// What a start of a backend does under the test hooks.
#[cfg(feature = "test-support")]
enum StartHook {
    /// It fails before the migrations (`StartFailure::Unchanged`), with the message `test hook: start <n> failed`.
    Fail,
    /// Its thread panics with the message `test hook: the start panicked`.
    Panic,
    /// Its thread tells the test that it runs, waits until the test releases it, then starts the backend (review 27).
    Hold(Held),
    /// As `Hold`, after the database of the start opened (review 29).
    HoldAfterOpen(Held),
}

/// A start that a test holds: the thread tells the test, and waits until the test releases it.
#[cfg(feature = "test-support")]
struct Held {
    entered: oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[cfg(feature = "test-support")]
impl Held {
    fn new() -> (Held, oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, on_entered) = oneshot::channel();
        let (release, on_release) = std::sync::mpsc::channel();
        (Held { entered, release: on_release }, on_entered, release)
    }

    fn wait(self) {
        // A test that is gone has no one to tell, and a dropped sender releases the start.
        let _ = self.entered.send(());
        let _ = self.release.recv();
    }
}

/// A start hook that the next start runs on its thread.
#[cfg(feature = "test-support")]
enum StartHookRun {
    /// Fail as start number `n` of the hooks.
    Fail(u64),
    Panic,
    Hold(Held),
    HoldAfterOpen(Held),
}

#[cfg(feature = "test-support")]
impl StartHookRun {
    /// Runs on the thread of the start, before `start_backend`: `Err` is the failure of the start in place of
    /// `start_backend`; `Ok` goes on to `start_backend`, with the hold to run after the database opened.
    fn run(self) -> Result<Option<Held>, StartFailure> {
        match self {
            StartHookRun::Fail(number) => Err(StartFailure::Unchanged(anyhow::anyhow!("test hook: start {number} failed"))),
            StartHookRun::Panic => std::panic::panic_any("test hook: the start panicked"),
            StartHookRun::Hold(held) => {
                held.wait();
                Ok(None)
            }
            StartHookRun::HoldAfterOpen(held) => Ok(Some(held)),
        }
    }
}

/// The limit of a stop, or of the wait of a restart for the JS calls, under the test hooks.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum StopLimit {
    /// The product's limit: [`STOP_LIMIT`], or the bound of the wait.
    #[default]
    Time,
    /// The test took the limit: a stop waits until the test fires it, with no time limit.
    Taken,
    /// The test fired the limit: each stop that cannot end fails at once.
    Fired,
}

#[cfg(feature = "test-support")]
impl BackendHooks {
    fn new(layout: Layout, threads: BackendThreads, limit: &Limit, hub: Arc<HubSlot>) -> BackendHooks {
        BackendHooks {
            database: Arc::default(),
            auth: Arc::default(),
            stop_limit: limit.hook.clone(),
            listener_cut: limit.cut.clone(),
            layout: Arc::new(std::sync::Mutex::new(layout)),
            threads,
            checks: tokio::sync::watch::Sender::new(0),
            stops: tokio::sync::watch::Sender::new(0),
            hub,
        }
    }

    /// Ends when an upgrade of `/ws` has waited for the hub of a restart.
    pub async fn until_upgrade_waits(&self) {
        // The sender lives as long as the hooks.
        let _ = self.hub.waited.subscribe().wait_for(|waited| *waited > 0).await;
    }

    /// Ends when each mail that the auth service of the running backend queued so far has been sent (or has failed). It
    /// waits for an event of the mail queue, not for a time.
    ///
    /// # Panics
    ///
    /// When no backend runs.
    pub async fn mails_settled(&self) {
        let auth = self.auth.lock().unwrap_or_else(PoisonError::into_inner).upgrade().expect("a backend runs");
        auth.mails_settled().await;
    }

    /// The next start of a backend fails before its migrations (after the starts that hooks hold already).
    pub fn fail_start(&self) {
        self.threads.fail_start();
    }

    /// The thread of the next start of a backend panics (after the starts that hooks hold already).
    pub fn panic_start(&self) {
        self.threads.panic_start();
    }

    /// The thread of the next start of a backend (after the starts that hooks hold already) waits before
    /// `start_backend`. The receiver ends when the thread waits; the start goes on when the test drops the sender.
    #[must_use]
    pub fn hold_start(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        self.threads.hold_start()
    }

    /// [`BackendThreads::trims`].
    #[must_use]
    pub fn trims(&self) -> (usize, usize) {
        self.threads.trims()
    }

    /// [`BackendThreads::lock_holders`].
    #[must_use]
    pub fn lock_holders(&self) -> usize {
        self.threads.lock_holders()
    }

    /// Ends when the end of the loop waits for a start or a stop of a backend that the stop cancelled (review 27).
    pub async fn until_cancelled_awaited(&self) {
        self.threads.until_cancelled_awaited().await;
    }

    /// Ends when a check of the tables (step 3 of the backend procedure) has started.
    pub async fn until_check_started(&self) {
        // The sender lives as long as the hooks.
        let _ = self.checks.subscribe().wait_for(|checks| *checks > 0).await;
    }

    /// Ends when a stop of the running backend for a restart (step 4 of the backend procedure) has started.
    pub async fn until_stop_started(&self) {
        // The sender lives as long as the hooks.
        let _ = self.stops.subscribe().wait_for(|stops| *stops > 0).await;
    }

    /// Holds a write of the running database: the writer runs a job that ends when the returned sender is dropped.
    /// Returns when the writer has taken the job.
    ///
    /// # Panics
    ///
    /// When no backend runs, or the writer does not take the job.
    #[must_use]
    pub fn hold_write(&self) -> std::sync::mpsc::Sender<()> {
        let database = self.database.lock().unwrap_or_else(PoisonError::into_inner).clone().expect("a backend runs");
        let (entered, on_entered) = std::sync::mpsc::channel();
        let (release, on_release) = std::sync::mpsc::channel::<()>();
        ferrobase_log::spawn_thread(move || {
            database.with_writer(move |_| {
                let _ = entered.send(());
                // The job ends when the test drops the sender.
                let _ = on_release.recv();
            })
        });
        on_entered.recv().expect("the writer took the held job");
        release
    }

    /// Writes a stray file in the running database, as a migration or a data step can leave one: a row of `_files` with its
    /// hash in no blob, a replace mark of it that no commit settled, and a row of the trash of a hash that no row
    /// names. The write bypasses the checks of a record write, as a step does.
    ///
    /// # Panics
    ///
    /// When no backend runs, or the writer fails.
    pub fn leave_a_stray_file(&self) {
        let database = self.database.lock().unwrap_or_else(PoisonError::into_inner).clone().expect("a backend runs");
        let hash = "a".repeat(64);
        let trash = "b".repeat(64);
        let id = ferrobase_data::test_id("stray");
        database
            .with_writer(move |connection| {
                connection.execute(
                    "INSERT INTO _files (id, hash, size, type, name, owner, public, created_at, attached_at) \
                     VALUES (?1, ?2, 0, 'text/plain', 'stray', NULL, 1, 0, 1)",
                    rusqlite::params![id, hash],
                )?;
                connection.execute(
                    // A replace mark that no commit settled: the sweep frees it whatever the schema names.
                    "INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, 'notes/notes', 'nothere', '!cover:' || ?1)",
                    rusqlite::params![id],
                )?;
                connection.execute("INSERT INTO _file_trash (hash, at) VALUES (?1, 0)", rusqlite::params![trash])
            })
            .expect("the writer ran the job")
            .expect("the stray rows were written");
    }

    /// The counts of the rows of `_files`, `_file_refs` and `_file_trash` of the running database.
    ///
    /// # Panics
    ///
    /// When no backend runs, or the read fails.
    #[must_use]
    pub fn file_table_counts(&self) -> (i64, i64, i64) {
        let database = self.database.lock().unwrap_or_else(PoisonError::into_inner).clone().expect("a backend runs");
        database
            .read_for_tests(|connection| {
                let count = |sql: &str| connection.query_row(sql, [], |row| row.get::<_, i64>(0));
                Ok((
                    count("SELECT count(*) FROM _files")?,
                    count("SELECT count(*) FROM _file_refs")?,
                    count("SELECT count(*) FROM _file_trash")?,
                ))
            })
            .expect("the counts were read")
    }

    /// Takes the limit of each stop of a backend from the clock: a stop that cannot end waits until
    /// [`BackendHooks::fire_stop_limit`], with no time limit.
    pub fn take_stop_limit(&self) {
        self.stop_limit.send_if_modified(|limit| {
            let take = *limit == StopLimit::Time;
            if take {
                *limit = StopLimit::Taken;
            }
            take
        });
    }

    /// Fires the limit of each stop of a backend, now and later: a stop that cannot end fails at once.
    pub fn fire_stop_limit(&self) {
        self.stop_limit.send_replace(StopLimit::Fired);
    }

    /// Ends the wait of each restart for the JS calls of the old code, now and later, as the end of its bound would: the
    /// calls that still run are cut, and the restart goes on.
    pub fn fire_listener_cut(&self) {
        self.listener_cut.send_replace(StopLimit::Fired);
    }

    /// Takes the bound of the wait of each restart for the JS calls of the old code from the clock: the wait ends when no
    /// connection of the old code is open, or at [`BackendHooks::fire_listener_cut`], with no time limit.
    pub fn take_listener_cut(&self) {
        self.listener_cut.send_if_modified(|cut| {
            let take = *cut == StopLimit::Time;
            if take {
                *cut = StopLimit::Taken;
            }
            take
        });
    }

    /// The layout of the classes after the last batch.
    #[must_use]
    pub fn layout(&self) -> Layout {
        self.layout.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// What the loop takes next.
enum Work {
    Client(ClientEvent),
    Lazy(LazyRequest),
    Batch(Option<Waiting>),
}

/// The most lazy requests that wait for the loop; a request after them waits for a place (review of Task 23).
const LAZY_QUEUE: usize = 64;

/// The answer of the loop to a lazy request.
enum LazyAnswer {
    /// The code of the chunk.
    Code(String),
    /// No such route, or no such page.
    NotFound,
    /// The compile failed: the page got an `error` frame.
    Failed,
}

/// A request of `/__ferrobase/dev/lazy`, for the loop.
struct LazyRequest {
    id: String,
    client: String,
    answer: oneshot::Sender<LazyAnswer>,
}

/// The query of `/__ferrobase/dev/lazy`.
#[derive(serde::Deserialize)]
struct LazyQuery {
    id: String,
    client: String,
}

/// What the router shares with the loop.
#[derive(Clone)]
struct Shared {
    /// What the listener accepts (spec 13 of 5e). Stage 1 has the loopback listener only.
    lists: Arc<Lists>,
    /// The session secret (spec 9 of 5e): a payload of a native engine needs it.
    secret: Arc<SessionSecret>,
    clients: Arc<Clients>,
    site: Arc<RwLock<DevSite>>,
    /// The hub of the backend that runs (`/ws`).
    hub: Arc<HubSlot>,
    /// The pool of the backend that runs, for the routes of the app; `None` while no backend runs (no route is found). It
    /// changes with the hub, at the same places.
    pool: Arc<RwLock<Option<Arc<Pool>>>>,
    /// The files service of the backend that runs, for the file routes; `None` while no backend runs (no file is found).
    /// It changes with the pool, at the same places.
    files: Arc<RwLock<Option<Arc<Files>>>>,
    /// The one thumbnail work of the session: the file routes of each listener and each backend share it.
    thumbs: Arc<crate::thumbs_http::ThumbWork>,
    /// What the v1 data API of the backend that runs works on; `None` while no backend runs (the answer is 503). It
    /// changes with the pool, at the same places.
    data: Arc<RwLock<Option<crate::data_http::ApiBackend>>>,
    /// The routes of the Rust packages of the backend that runs: empty while no backend runs. A getter reads it at each
    /// request, as the pool, so that a restart of the backend does not leave the routers of the old database in service.
    /// It is a field of this session, not a static.
    rust: Arc<RwLock<RustRoutes>>,
    /// The values of `GET /api/packages/help-values` from the last good load of the backend (ruling 36). It is a field
    /// of this session, not a static.
    help_values: Arc<RwLock<Arc<crate::help_values::HelpValues>>>,
    /// The router of `/api/` of the auth service of the backend that runs (part 1c); `None` while no backend runs
    /// (`/api/` is 503).
    api: Arc<tokio::sync::RwLock<Option<Router>>>,
    /// Who the bearer of a route request is, by the auth service of the backend that runs (part 3b, Task 17). It changes
    /// with `api`, at the same places.
    callers: Arc<DevCallers>,
    /// The peers that a request to `/api/auth` over plain HTTP may come from (part 5e, Task 35): the loopback host, and
    /// the devices of `--lan` for a native client. Each router of `/api/` has it.
    plain_http: ferrobase_auth::http::PlainHttpPeers,
    lazy: mpsc::Sender<LazyRequest>,
    /// The native engines and the stock React Native paths (5e).
    native: NativeRoutes,
    /// The CA certificate (PEM) of `--tls`; `None`: [`super::tls::CA_PATH`] is 404.
    ca_pem: Option<Arc<str>>,
    /// The port of the HTTPS listeners of `--tls`; `None`: [`super::tls::TLS_PORT_PATH`] is 404.
    tls_port: Option<u16>,
    /// The top-level paths and the claimed paths of the Rust packages, one value for the session: each listener's router
    /// gets a clone, so the listeners share one claim cache and a refused claim is logged one time for each generation
    /// (plan dav-1c, rulings 7 and 8).
    top_level: TopLevel,
}

/// What the v1 data API of `backend` works on: its database, its pool as the server code, and the call service of its
/// hub.
fn api_backend_of(backend: &Backend) -> crate::data_http::ApiBackend {
    let code: Arc<dyn ferrobase_data::ServerCode> = backend.pool.clone();
    let build = backend.pool.current_build();
    crate::data_http::ApiBackend { database: backend.database.clone(), code, calls: backend.calls.clone(), build }
}

/// The routes of the Rust packages in `rust` at each call.
fn routes_source(rust: &Arc<RwLock<RustRoutes>>) -> RoutesSource {
    let rust = rust.clone();
    Arc::new(move || rust.read().unwrap_or_else(PoisonError::into_inner).clone())
}

/// The pool in `pool` at each call: the pool of the backend that runs.
fn pool_source(pool: &Arc<RwLock<Option<Arc<Pool>>>>) -> ferrobase_packages::rust_package::PoolSource {
    let pool = pool.clone();
    Arc::new(move || pool.read().unwrap_or_else(PoisonError::into_inner).clone())
}

impl Shared {
    fn set_pool(&self, pool: Option<Arc<Pool>>) {
        *self.pool.write().unwrap_or_else(PoisonError::into_inner) = pool;
    }

    fn set_files(&self, files: Option<Arc<Files>>) {
        *self.files.write().unwrap_or_else(PoisonError::into_inner) = files;
    }

    fn set_data(&self, backend: Option<&Backend>) {
        *self.data.write().unwrap_or_else(PoisonError::into_inner) = backend.map(api_backend_of);
    }

    /// The backend of the v1 data API now.
    fn data_source(&self) -> crate::data_http::BackendSource {
        let data = self.data.clone();
        Arc::new(move || data.read().unwrap_or_else(PoisonError::into_inner).clone())
    }

    fn set_rust(&self, routes: RustRoutes) {
        *self.rust.write().unwrap_or_else(PoisonError::into_inner) = routes;
    }

    fn set_help_values(&self, values: Arc<crate::help_values::HelpValues>) {
        *self.help_values.write().unwrap_or_else(PoisonError::into_inner) = values;
    }

    /// The help values of the backend that runs now.
    fn help_source(&self) -> crate::help_values::HelpSource {
        let values = self.help_values.clone();
        Arc::new(move || values.read().unwrap_or_else(PoisonError::into_inner).clone())
    }

    /// The routes of the Rust packages of the backend that runs now.
    fn rust_source(&self) -> RoutesSource {
        routes_source(&self.rust)
    }
}

/// The caller source of the route requests of a dev session: the one of the auth service of the backend that runs. While
/// no backend runs, no route is found (the pool is `None`), so a bearer is never read then.
#[derive(Default)]
struct DevCallers(RwLock<Option<Arc<routes_http::AuthRouteCaller>>>, RwLock<std::sync::Weak<ferrobase_auth::service::Auth>>);

impl DevCallers {
    fn set(&self, auth: Option<&Arc<ferrobase_auth::service::Auth>>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = auth.map(|auth| Arc::new(routes_http::AuthRouteCaller::of(auth)));
        *self.1.write().unwrap_or_else(PoisonError::into_inner) = auth.map_or_else(std::sync::Weak::new, Arc::downgrade);
    }

    /// The auth service of the backend that runs: the push routes read the devices from it. Weak, as the pool is: it keeps
    /// no stopped service alive.
    fn auth(&self) -> Option<Arc<ferrobase_auth::service::Auth>> {
        self.1.read().unwrap_or_else(PoisonError::into_inner).upgrade()
    }

    fn current(&self) -> Option<Arc<routes_http::AuthRouteCaller>> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl routes_http::RouteCaller for DevCallers {
    fn client_address(&self, peer: std::net::IpAddr, forwarded_for: Option<&str>) -> std::net::IpAddr {
        self.current().map_or_else(|| peer.to_canonical(), |caller| caller.client_address(peer, forwarded_for))
    }

    fn admit(&self, client: std::net::IpAddr) -> Result<(), routes_http::CallerRefusal> {
        self.current().map_or(Ok(()), |caller| caller.admit(client))
    }

    fn caller<'a>(
        &'a self,
        token: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ferrobase_js::RouteIdentity, routes_http::CallerRefusal>> + Send + 'a>> {
        Box::pin(async move {
            match self.current() {
                Some(caller) => caller.caller(token).await,
                None => Err(no_backend()),
            }
        })
    }

    fn identity<'a>(
        &'a self,
        token: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ferrobase_sync::auth::Identity, routes_http::CallerRefusal>> + Send + 'a>> {
        Box::pin(async move {
            match self.current() {
                Some(caller) => caller.identity(token).await,
                None => Err(no_backend()),
            }
        })
    }
}

/// The refusal of a bearer while no backend runs: the client sends the request again.
fn no_backend() -> routes_http::CallerRefusal {
    routes_http::CallerRefusal {
        code: "server_busy",
        status: 503,
        message: "the server is busy; send the request again".to_string(),
        retry_after: Some(1),
    }
}

/// The database of the backend that runs, as a weak reference: it keeps no stopped database alive. A clone shares it.
#[derive(Debug, Clone, Default)]
pub struct RunningDatabase(Arc<std::sync::Mutex<std::sync::Weak<ferrobase_data::Database>>>);

impl RunningDatabase {
    fn set(&self, database: Option<&Arc<ferrobase_data::Database>>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = database.map_or_else(std::sync::Weak::new, Arc::downgrade);
    }

    /// Stops the writer thread of the running database and closes its readers (`Database::shutdown`), on a thread of its
    /// own, and waits for it at most `limit`: a last close when the process must exit at once. A database that is gone
    /// has nothing to close. At the limit the thread goes on, with no one to wait for it.
    pub async fn close_within(&self, limit: std::time::Duration) {
        let Some(database) = self.0.lock().unwrap_or_else(PoisonError::into_inner).upgrade() else { return };
        let (closed, on_closed) = oneshot::channel();
        ferrobase_log::spawn_thread(move || {
            // The writer thread can have panicked: the process exits all the same.
            let _ = database.shutdown();
            let _ = closed.send(());
        });
        let _ = tokio::time::timeout(limit, on_closed).await;
    }
}

/// One dev session: the parts of spec 6.
pub struct DevSession {
    /// The hourly trim of the files of the backend that runs.
    trim: Option<files_http::TrimGuard>,
    app: PathBuf,
    fast_refresh: bool,
    data: PathBuf,
    source: Box<dyn ChangeSource>,
    /// The lock of the data directory, held until the session ends; each thread of the backend that a stop cancelled
    /// holds it too, until the end waited for it.
    lock: Arc<DataDirLock>,
    /// The starts and the stops of a backend that a stop cancelled (review 27, rulings after Task 29).
    threads: BackendThreads,
    /// The engine counts of the session: the pool and the seed pools of each backend start get them (ruling 6 of plan
    /// 9-0), as the pools of one start of `serve` share one value.
    counts: Arc<ferrobase_js::EngineCounts>,
    /// The limit of each stop of a backend.
    stop_limit: Limit,
    /// The database of the backend that runs, for a last close at a second signal.
    running_database: RunningDatabase,
    events: broadcast::Sender<Event>,
    shared: Shared,
    client_events: mpsc::Receiver<ClientEvent>,
    lazy_requests: mpsc::Receiver<LazyRequest>,
    /// The backend that runs; `None` after a start that failed (spec 15 step 6) or a stop that failed.
    backend: Option<Backend>,
    /// The inputs of the last backend that started (the backend procedure compares a new load with them, and starts
    /// them again when a new start fails before its migrations).
    inputs: Arc<BackendInputs>,
    /// The watch that every engine of the session gets: it carries the `server` of the compiled manifest of each package,
    /// which the guard of server code in a web or native build starts from.
    watch: ferrobase_build::CompileWatch,
    /// Set when a manifest change moved a server entry: the guard of a running engine was made with the old entries, so
    /// the batch starts new engines.
    entries_moved: bool,
    /// Set when a load of the backend gave other client packages than the watch had: the batch is a Routes batch (a full
    /// build reads the new set, and its route table, owners and `ferrobase:packages` come from it).
    client_moved: bool,
    /// The control of the file watcher (ruling 17).
    watch_control: Arc<dyn WatchControl>,
    /// The directories that the watcher watches besides the app: the linked packages and the companions that are roots.
    held: BTreeSet<PathBuf>,
    /// A wanted directory is not in `held` (its `add_root` failed): the next batch scans the roots again.
    roots_pending: bool,
    /// The schema version of the last backend that started (it stays when no backend runs after a failure): a new
    /// backend with another version is rule 3 of spec 10 (review of Task 24).
    last_version: String,
    /// The settings of each start of a backend, and the inputs of its auth service (part 1c).
    settings: Settings,
    /// The one convert service and thumbnail work of the session: each backend start shares them.
    work: SharedWork,
    auth: Arc<AuthInputs>,
    /// The layers of the start (the flags, the env, the file): each backend start resolves the settings of the packages
    /// from them again, so a package or a setting key that the session adds gets its value and its checks.
    package_layers: ferrobase_config::Layers,
    /// The sockets of the listeners of the Rust packages (`listeners.bind`) and of the JS listeners (a value, or the
    /// default of plan 3c-2, ruling 5): kept across the restarts of the backend.
    listeners: Arc<Mutex<crate::listener_settings::KeptListeners>>,
    /// The secret keys of the packages that the auth service of the start knows. Auth keeps no later key, so a change of
    /// this set needs a restart of dev.
    package_secrets: std::collections::BTreeSet<String>,
    /// The set of secret keys that the last warning of a change named, so that one change warns one time.
    warned_secrets: Mutex<Option<std::collections::BTreeSet<String>>>,
    /// The control socket of the auth service of the backend that runs (1c spec 26.2): the CLI reaches it while dev
    /// runs. It stops before its backend.
    control: Option<Control>,
    /// The error of the backend procedure that the pages show (the kind `backend` or `schema`), until a procedure
    /// clears it.
    backend_error: Option<ErrorBody>,
    /// The failure of a stop, or of a start that panicked: the old database can still be open and commit, so the session
    /// opens no backend on the data directory again; each later Server batch gives this failure.
    stop_failed: Option<String>,
    /// The `backend` event of the procedure of the batch that runs; it goes out after the batch's `built` or `failed`.
    backend_event: Option<Event>,
    /// The `seq` of the database at the start.
    seq: u64,
    web: Option<DevWeb>,
    /// The state of React Compiler in the engine (`on`, `off (…)`), from its first task: a `built` event with no task
    /// gives it.
    compiler_state: String,
    /// The last number of an engine of the session: each `DevWeb::start` and each native engine adds 1.
    engine: u64,
    /// The number of the web engine that runs (the `payload_url` of its patches has it; native engines take numbers of
    /// the same sequence, so `engine` is not it).
    web_engine: u64,
    external: ExternalIds,
    /// The errors of the last start of an engine that failed; the batches give them again until a config change.
    start_errors: Vec<Diagnostic>,
    styles: DevStyles,
    sheet: Option<DevStylesheet>,
    /// The output of the last web task that built (also when the styles step of its batch failed).
    output: Option<DevOutput>,
    css_files: Vec<PathBuf>,
    layout: Layout,
    build: u64,
    /// The errors of the last batch, when it failed.
    error: Option<Vec<Diagnostic>>,
    /// The state of the first build.
    first: BuildState,
    /// The clients that the engine has, and whether their socket is open (spec D34: a page that connects again keeps
    /// its state until the next build).
    pages: BTreeMap<String, bool>,
    /// The clients that the engine dropped while their socket was closed: a page that comes back with such an id
    /// reloads.
    stale: BTreeSet<String>,
    /// The pages whose route did not open, with the error of the route: they reload after the next good build. The entry
    /// stays when the socket of the page closes, so a page that connects again shows the error again (D34, review 26).
    lazy_failed: BTreeMap<String, ErrorBody>,
    /// The native engines of the `--native` platforms (5e), in their worker.
    natives: NativeSide,
    /// The debug fingerprint of the app for each native platform (spec 20, F3): the `hello` of a native client is
    /// compared with it. Computed at the start and again after each Config batch.
    fingerprints: BTreeMap<ClientPlatform, String>,
    /// The port of the listener, for the addresses of the `ready` event.
    port: u16,
    /// The URL of the LAN listener, for the `ready` event.
    lan_url: Option<String>,
    /// The port of the HTTPS listeners (`--tls`), for the `ready` event.
    tls_port: Option<u16>,
    /// The SHA-256 fingerprint of the development CA (`--tls`), for the `ready` event.
    ca_fingerprint: Option<String>,
    /// The host of the LAN listener (an IP literal, in brackets for IPv6), for the HTTPS address of the LAN.
    lan_host: Option<String>,
    /// Each turn of the loop, in order (a test hook).
    #[cfg(feature = "test-support")]
    turns: Arc<std::sync::Mutex<Vec<TurnRecord>>>,
    /// The count of `pages` after the last turn (a test hook).
    #[cfg(feature = "test-support")]
    kept_pages: Arc<std::sync::atomic::AtomicUsize>,
    /// What the engine kept when the session sent its last event (a test hook).
    #[cfg(feature = "test-support")]
    kept_engine: Arc<std::sync::Mutex<Option<ferrobase_build::dev::Kept>>>,
    /// The test hooks of the backend procedure.
    #[cfg(feature = "test-support")]
    hooks: BackendHooks,
    /// The test hooks of the native engines.
    #[cfg(feature = "test-support")]
    native_hooks: NativeHooks,
}

/// What a session keeps for its pages, counted (a test hook, final review, item 1).
#[cfg(feature = "test-support")]
#[derive(Clone)]
pub struct KeptCounts {
    site: Arc<RwLock<DevSite>>,
    pages: Arc<std::sync::atomic::AtomicUsize>,
    engine: Arc<std::sync::Mutex<Option<ferrobase_build::dev::Kept>>>,
}

#[cfg(feature = "test-support")]
impl KeptCounts {
    /// The lazy chunks that the site serves.
    #[must_use]
    pub fn lazy_chunks(&self) -> usize {
        read_site(&self.site).lazy_chunk_count()
    }

    /// The bytes of the code and the maps of the lazy chunks that the site serves.
    #[must_use]
    pub fn lazy_chunk_bytes(&self) -> usize {
        read_site(&self.site).lazy_chunk_bytes()
    }

    /// What the engine kept when the session sent its last event; `None` with no engine.
    #[must_use]
    pub fn engine(&self) -> Option<ferrobase_build::dev::Kept> {
        *self.engine.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The clients that the engine has (open pages, and pages away that can come back), after the last turn.
    #[must_use]
    pub fn pages(&self) -> usize {
        self.pages.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for DevSession {
    /// A session that is dropped with a backend (a stop during the first web build of `DevSession::start`, which `dev`
    /// cancels at the first signal) gives the backend its orderly stop on a task of its own; `BackendThreads::end` waits
    /// for it with the lock of the data directory held. `run_until` stops the backend itself, so then there is none.
    fn drop(&mut self) {
        let Some(backend) = self.backend.take() else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            // No runtime to stop it on: the drop of the database shuts it down.
            return;
        };
        let stop = ferrobase_log::spawn_on(&runtime, backend.stop_until(Stop::Final, self.stop_limit.start()));
        let cancelled = Cancelled { thread: BackendThread::Stop(stop), _lock: self.lock.clone() };
        self.threads.cancelled.lock().unwrap_or_else(PoisonError::into_inner).push_back(cancelled);
    }
}

/// The hourly trim of `files`, on the system clock (the clock of the database in `dev`).
fn begin_trim(threads: &BackendThreads, files: &Arc<Files>) -> files_http::TrimGuard {
    let handle = files_http::start_trim(files, Arc::new(ferrobase_data::SystemClock));
    #[cfg(feature = "test-support")]
    threads.hooks.trims.lock().unwrap_or_else(PoisonError::into_inner).push(handle.abort_handle());
    #[cfg(not(feature = "test-support"))]
    let _ = threads;
    files_http::TrimGuard::new(handle)
}

/// The router of `/api/` of the auth service of `backend` (part 1c).
fn api_router(backend: &Backend, plain_http: &ferrobase_auth::http::PlainHttpPeers) -> Router {
    let state = ferrobase_auth::http::HttpState::new(backend.auth.clone(), backend.hub.clone());
    ferrobase_auth::http::api(state.with_plain_http(plain_http.clone()))
}

/// Starts the Rust packages of `inputs` on `backend`: the backend start is synchronous and a package starts with an `async`
/// call, so `dev` does it after the backend start. The settings come from the layers of this start of the backend, as the
/// pool's (the keys are known after the app loads). The routers hold this backend's database, and `Backend::stop_until`
/// ends the services before it.
///
/// # Errors
/// The layers do not resolve, or `package_start_failed`.
async fn start_rust(
    inputs: &BackendInputs,
    backend: &mut Backend,
    layers: &ferrobase_config::Layers,
    listeners: &Mutex<crate::listener_settings::KeptListeners>,
    limits: &crate::listener_settings::ListenerSettings,
) -> anyhow::Result<()> {
    let mut registry = crate::serve_settings::dev_registry()?;
    crate::package_settings::resolve_package_settings(&inputs.app.packages, layers, &mut registry)?;
    let states = crate::rust_runtime::package_states(&inputs.app, layers, &registry, &backend.auth)?;
    // The JS listeners of the bundle of this backend (plan 3c-2, ruling 5): each one that no value names has a default
    // socket. The lock is not held across an `await`: the sockets are clones, taken here.
    let defined = backend.pool.registrations().listeners.clone();
    let (sockets, js_sockets) = listeners.lock().unwrap_or_else(PoisonError::into_inner).sockets(&inputs.app, &states, &defined)?;
    let throttle = Arc::new(crate::listen_throttle::AuthConnThrottle::new(backend.auth.throttle().clone()));
    // A change of the code starts a new backend, so the service has the one pool of this backend; the stop of the backend
    // stops it first, which closes each connection of the old code with its close reply (spec 8.9, 8.13). The time limits
    // run on the system clock (ruling 17). Before the Rust packages, as in `serve`: a package that fails to start stops
    // the backend, and so the listeners.
    let listener_auth = Arc::new(crate::listener_service::AuthListenerAuth::new(
        Arc::new(ferrobase_auth::AuthAuthenticator::new(backend.auth.clone())),
        backend.auth.throttle().clone(),
    ));
    let js_listeners = crate::listener_service::JsListeners::start(
        js_sockets,
        crate::listener_service::CodeSource::pool(&backend.pool),
        listener_auth,
        throttle.clone(),
        limits,
        Arc::new(ferrobase_data::SystemClock),
    )
    .map_err(|error| anyhow::anyhow!("listener_bind: the JS listeners cannot serve their sockets: {error}"))?;
    backend.js_listeners = Some(js_listeners);
    let pool = Arc::downgrade(&backend.pool);
    let code_pool = pool.clone();
    let running = crate::rust_runtime::start_rust_packages(crate::rust_runtime::RustStart {
        app: &inputs.app,
        layers,
        registry: &registry,
        auth: &backend.auth,
        database: &backend.database,
        pool: Arc::new(move || pool.upgrade()),
        config: &inputs.package_config,
        secrets: Arc::new(crate::package_secrets::AuthPackageSecrets::new(&backend.auth, &inputs.app)),
        listeners: sockets,
        // The pool of this backend, as its hub has it: `dev` installs no other generation while a backend runs (a change
        // starts a new backend), so a write names no generation.
        code: Arc::new(move || code_pool.upgrade().map(|pool| pool as Arc<dyn ferrobase_data::ServerCode>)),
        files: Some(backend.files.clone()),
        // `dev` has no TLS service (ruling 22): `KeptListeners` binds each listener with a TLS mode in the `/plain` form.
        tls: None,
        push: Some(backend.push.clone() as Arc<dyn ferrobase_js::push::AppPush>),
        throttle,
        functions: backend.rust_functions.clone(),
        channels: backend.rust_channels.clone(),
        started: backend.started_packages.clone(),
        publisher: backend.channels.clone(),
        convert: backend.convert.clone(),
        convert_background: backend.convert_background.clone(),
        supervised: None,
        yjs: crate::rust_runtime::RustYjs {
            service: Some(crate::yjs_service::service_of(&backend.hub, &backend.database, backend.yjs_triggers.clone())),
            triggers: backend.yjs_triggers.clone(),
        },
    })
    .await?;
    backend.rust = Some(running);
    // The start-up scan of the backend ran before the Rust packages started: their triggers are on now.
    backend.hub.enqueue_pending_triggers();
    Ok(())
}

/// The handler of each `/api/` path: the request goes to the router of the auth service of the backend that runs, with
/// only the extensions that it reads (the peer address of `ConnectInfo`, the TLS mark) and without the parameters of the outer
/// route `/api/auth/{*rest}` ([`crate::outer_route::without_outer_route`]); 503 while no backend runs.
fn api_answer(
    api: Arc<tokio::sync::RwLock<Option<Router>>>,
) -> impl Fn(Request) -> std::pin::Pin<Box<dyn Future<Output = Response> + Send>> + Clone + Send + Sync + 'static {
    move |request: Request| {
        let api = api.clone();
        Box::pin(async move {
            let current = api.read().await.clone();
            match current {
                Some(router) => crate::outer_route::forward(router, crate::outer_route::without_outer_route(request)).await,
                None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        })
    }
}

fn write_site(site: &RwLock<DevSite>) -> std::sync::RwLockWriteGuard<'_, DevSite> {
    site.write().unwrap_or_else(PoisonError::into_inner)
}

fn read_site(site: &RwLock<DevSite>) -> std::sync::RwLockReadGuard<'_, DevSite> {
    site.read().unwrap_or_else(PoisonError::into_inner)
}

/// What the layer of the dev router needs to answer a request of another site with a file of `public/` (G117).
struct OpenFiles {
    site: Arc<RwLock<DevSite>>,
    secret: Arc<SessionSecret>,
    top_level: TopLevel,
}

impl OpenFiles {
    /// The answer for a request that [`guard::check`] refused: a file of `public/` from the site, as `serve` answers
    /// it, when the request is a GET or a HEAD, passes [`guard::check_open`] and has no path of a package (`serve` gives
    /// a package path to the package first, and a package path keeps both checks). `None`: the refusal stands. The
    /// router never runs, so no route gets the request. An answer of the site with no mark of a file of `public/` is
    /// 403 (fail closed; the one read lock makes it a case that does not occur).
    ///
    /// A path of a route of the dev router or of a native engine (`/api/<package>/x`, `/message`, a bundle) gets the
    /// file here, where a request of the dev page gets the route. This difference is accepted: no route runs for another
    /// site, and the bytes are public. A check of each route here would be a second list of the routes.
    fn public_file(&self, request: &Request, lists: &Lists, peer: std::net::IpAddr) -> Option<Response> {
        let (method, uri, headers) = (request.method(), request.uri(), request.headers());
        if method != Method::GET && method != Method::HEAD {
            return None;
        }
        if guard::check_open(headers, lists, peer).is_err() || self.top_level.owns(method, headers, uri.path()) {
            return None;
        }
        let site = read_site(&self.site);
        if !site.is_public_file(uri.path()) {
            return None;
        }
        let response = site.respond(method, uri, headers, &self.secret);
        if response.extensions().get::<guard::PublicFile>().is_none() {
            return Some(StatusCode::FORBIDDEN.into_response());
        }
        Some(response)
    }
}

/// What `--seed` seeds (plan 4d, ruling 21): the environment from `--env`, else `seed.env`, else `dev`. An app that no
/// package seeds gets one `warn` line and no seeding.
fn seed_on_start(
    flag: Option<&Option<String>>,
    loaded: &crate::app::App,
    app: &std::path::Path,
    layers: &ferrobase_config::Layers,
    registry: &ferrobase_config::Registry,
) -> anyhow::Result<Option<crate::seed_snapshot::SeedOnStart>> {
    let Some(name) = flag else { return Ok(None) };
    if !crate::seed_snapshot::has_seed(loaded) {
        tracing::warn!(event = "seed_none", "seed_none: no package of the app has a seed; nothing is seeded");
        return Ok(None);
    }
    crate::seed_snapshot::on_start_of(name.as_deref(), app, layers, registry, "dev").map(Some)
}

/// What the op `seed.run` of a backend of this session starts with (plan 4d, ruling 29).
fn seed_setup(
    inputs: &Arc<BackendInputs>,
    layers: &ferrobase_config::Layers,
    server_code: &crate::ServerCodeSettings,
    counts: &Arc<ferrobase_js::EngineCounts>,
) -> anyhow::Result<crate::server_ops::SeedSetup> {
    let registry = crate::serve_settings::dev_registry()?;
    Ok(crate::server_ops::SeedSetup::new(inputs.clone(), layers.clone(), registry, server_code.clone(), counts.clone()))
}

/// A random session id: 16 bytes as hex.
fn session_id() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("cannot make a session id: {e}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// `start_backend` with `inputs` on a blocking thread (it opens the database, runs the migrations and waits for the
/// writer). When the future is dropped before the start ended, the thread goes on, and `threads` waits for it with
/// `lock` held. A blocking task that did not end (a panic) is `Panicked`, with the text of the panic.
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the start; a struct would only rename them")]
fn spawn_start(
    inputs: Arc<BackendInputs>,
    data: &Path,
    auth: &Arc<AuthInputs>,
    settings: &Settings,
    work: &SharedWork,
    threads: &BackendThreads,
    lock: &Arc<DataDirLock>,
    counts: &Arc<ferrobase_js::EngineCounts>,
) -> impl Future<Output = Result<Backend, StartFailure>> + Send + 'static {
    #[cfg(feature = "test-support")]
    let hook = threads.next_start();
    let (data, auth, settings, work, counts) = (data.to_path_buf(), auth.clone(), settings.clone(), work.clone(), counts.clone());
    let starting = threads.starting.clone();
    let started = ferrobase_log::spawn_blocking(move || {
        // The same `info` event of the settings of server code as the start of `serve` and `test-server`, at each backend
        // start of `dev`. Not in `start_backend_with`: its other callers (an in-place seed of the tests) start it with
        // defaults that are not the settings of their pool.
        crate::log_server_code_settings(&settings.server_code);
        #[cfg(feature = "test-support")]
        let after_open = match hook {
            Ok(()) => None,
            Err(hook) => hook.run()?,
        };
        start_backend_with(&inputs, &data, &auth, &settings, &counts, &work, |database| {
            let mut starting = starting.lock().unwrap_or_else(PoisonError::into_inner);
            starting.retain(|known| known.strong_count() > 0);
            starting.push(Arc::downgrade(database));
            drop(starting);
            #[cfg(feature = "test-support")]
            if let Some(held) = after_open {
                held.wait();
            }
        })
    });
    let thread = OnItsThread { handle: Some(started), threads: threads.clone(), lock: lock.clone(), kind: BackendThread::Start };
    async move {
        // A thread that panicked can have committed migrations, or left the database open and in any state: it is not
        // `Unchanged` (whose answer starts the last inputs again) (review of Task 24), and the data directory does not
        // open again in the process (ruling, Task 26).
        match thread.join().await {
            Some(Ok(started)) => started,
            Some(Err(error)) => Err(StartFailure::Panicked(anyhow::anyhow!("{}", start_panic_text(error)))),
            None => Err(StartFailure::Panicked(anyhow::anyhow!("the start of the backend has no thread"))),
        }
    }
}

/// The message of a start of a backend whose blocking task did not end: the text of its panic, when it has one.
fn start_panic_text(error: tokio::task::JoinError) -> String {
    if !error.is_panic() {
        return format!("the start of the backend did not end: {error}");
    }
    let payload = error.into_panic();
    let text = payload
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no text".to_string());
    format!("the start of the backend panicked: {text}")
}

/// One `warning:` line on stderr for each warning of a build (spec 14: a warning is in the log), with its code.
/// One `error:` line on stderr for each error (README, "Develop").
fn log_errors(errors: &[Diagnostic]) {
    for error in errors {
        tracing::error!(code = %printable(&error.code), "error: {}", printable(&error.to_string()));
    }
}

fn log_warnings(warnings: &[Diagnostic]) {
    for warning in warnings {
        tracing::warn!(code = %printable(&warning.code), "warning: {}", printable(&warning.to_string()));
    }
}

/// The layout of `app` for the classes: its linked packages, the client directories of `client`, and the files of the last
/// loads.
fn layout_of(app: &Path, client: &ferrobase_build::ClientPackages, imports: &ferrobase_build::PackageImports) -> anyhow::Result<Layout> {
    let mut layout = Layout { app: app.to_path_buf(), ..Layout::default() };
    layout.set_links(app)?;
    layout.client = client_dirs_of(client, imports);
    layout.companions = companion_roots(app, client);
    layout.fallback_targets = fallback_targets_of(app, imports);
    Ok(layout)
}

/// The targets of each key with more than one target (`Layout::fallback_targets`): of the `exports` of each package of
/// `imports`, relative to its directory, and of the tsconfig `paths` of `app` (canonical), relative to the app.
fn fallback_targets_of(app: &Path, imports: &ferrobase_build::PackageImports) -> Vec<(PathBuf, String)> {
    let mut targets: Vec<(PathBuf, String)> = imports
        .packages()
        .iter()
        .flat_map(|package| {
            let several = package.exports.entries.iter().filter(|(_, targets)| targets.len() > 1);
            several.flat_map(move |(_, targets)| targets.iter().map(move |target| (package.dir.clone(), target.clone())))
        })
        .collect();
    let paths = match ferrobase_build::app_tsconfig_paths(app) {
        Ok(paths) => paths,
        Err(error) => {
            // The builds read the same tsconfig and report the error; a tsconfig change is a Server and a Config path.
            tracing::debug!(error = %printable(&error.to_string()), "the tsconfig paths are not read for the classes");
            Vec::new()
        }
    };
    for (_, several) in paths.into_iter().filter(|(_, targets)| targets.len() > 1) {
        for target in several {
            // A target outside the app is refused at the load of the tsconfig.
            if let Ok(relative) = target.strip_prefix(app) {
                targets.push((app.to_path_buf(), relative.to_string_lossy().replace('\\', "/")));
            }
        }
    }
    targets
}

/// The client directories of each package of `client` (ruling 16), with the targets of its `exports` in `imports`
/// (spec 14.4.7).
fn client_dirs_of(client: &ferrobase_build::ClientPackages, imports: &ferrobase_build::PackageImports) -> Vec<ClientDirs> {
    client
        .iter()
        .map(|package| ClientDirs {
            package: package.name.clone(),
            routes: package.routes.clone(),
            public_routes: package.public_routes.clone(),
            help: package.help.clone(),
            components: package
                .settings
                .iter()
                .map(|screen| screen.component.clone())
                .chain(package.slots.iter().map(|entry| entry.module.clone()))
                .collect(),
            exports: imports
                .packages()
                .iter()
                .filter(|known| known.name == package.name)
                .flat_map(|known| known.exports.entries.iter().flat_map(|(_, targets)| targets.iter().cloned()))
                .collect(),
        })
        .collect()
}

impl Layout {
    /// Reads the packages that are links again: those to a place outside the app (`linked`) and those to a place inside it
    /// (`inside`).
    fn set_links(&mut self, app: &Path) -> anyhow::Result<()> {
        self.linked.clear();
        self.inside.clear();
        for package in crate::app::packages(app)? {
            let is_link = std::fs::symlink_metadata(&package.dir).is_ok_and(|meta| meta.file_type().is_symlink());
            if !is_link {
                continue;
            }
            let real = package.dir.canonicalize().with_context(|| format!("the linked package {}", package.dir.display()))?;
            if real.starts_with(app) {
                self.inside.push((real, package.name.to_string()));
            } else {
                self.linked.push((real, package.name.to_string()));
            }
        }
        Ok(())
    }
}

impl DevSession {
    /// Locks the data directory, starts the backend and the first web build, and reads `public/`. `Err` is a failure
    /// that is no build error of the app. A web build error is a session with `BuildState::Failed`.
    ///
    /// # Errors
    ///
    /// The app directory or the data directory cannot be used, the data directory is locked, the backend does not
    /// load or start, or no session id can be made.
    pub async fn start(options: SessionOptions, source: Box<dyn ChangeSource>) -> anyhow::Result<DevSession> {
        let SessionOptions {
            app,
            data,
            fast_refresh,
            watch: watch_control,
            mut settings,
            port,
            threads,
            native,
            lan,
            #[cfg(feature = "test-support")]
            lan_port,
            tls,
            seed,
        } = options;
        #[cfg(feature = "test-support")]
        let lan_listen_port = lan_port.unwrap_or(port);
        #[cfg(not(feature = "test-support"))]
        let lan_listen_port = port;
        let app = app.canonicalize().with_context(|| format!("the app directory {}", app.display()))?;
        let platforms = native::platforms(&native)?;
        crate::check_data_dir(&data, settings.allow_acl)?;
        let lock = Arc::new(lock_data_dir(&data)?);
        #[cfg(feature = "test-support")]
        {
            *threads.hooks.lock.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&lock);
        }
        tracing::info!(data = %data.display(), "data directory locked");
        // The public URL of dev is its own address unless `--public-url` gave one (1c spec 24: the origin of the cookie
        // and of the checks of the auth routes). `ferrobase dev` binds its listener before the session starts, so `port` is
        // the bound port also for `--port 0`, and the URLs of files carry it. Only a caller that passes port 0 here gets a
        // URL with no port.
        if !settings.auth.flags.iter().chain(&settings.auth.set).any(|(key, _)| key == "http.publicUrl") {
            let url = if port == 0 { "http://127.0.0.1".to_string() } else { format!("http://127.0.0.1:{port}") };
            settings.auth.flags.push(("http.publicUrl".to_string(), url));
        }
        let timer: Arc<dyn ferrobase_sync::time::Timer> = Arc::new(ferrobase_sync::time::SystemTimer);
        let mut registry = crate::serve_settings::dev_registry()?;
        let layers = crate::serve_settings::layers(&data, Some(&app), None, &settings.auth)?;
        let mut package_layers = layers.clone();
        let mut auth_inputs = crate::auth_start(&data, layers, &registry, timer, &mut settings.sync.allowed_origins)?;
        settings.server_code.public_url = Some(auth_inputs.settings.public_url.clone());
        settings.server_code.development = true;
        // A stored value that does not pass the checks of a start is dropped, as for `serve`.
        crate::stored_settings::fall_back_core(&mut package_layers, &registry, &data, auth_inputs.settings.public_url.host_str());
        // `dev` runs no schedule: it reads the keys so that a wrong value stops it as it stops `serve`.
        settings.upgrades = crate::upgrade_settings::UpgradeSettings::resolve(&package_layers, &registry)?;
        settings.upgrades.warn_at_start(&package_layers, &registry);
        crate::upgrades::warn_not_here(&settings.upgrades, "dev");
        let rust = crate::rust_packages_of(&settings)?;
        // The operator packages of the data directory are in the set (ruling 36 of plan 4c). The npm ones load from the tree
        // of the lock: an operation with no server that died can leave another tree, which is made again here (the session
        // holds the lock of the directory).
        crate::seed_run::off_the_workers(|| crate::operation::steps::tree_of_the_lock(&data, &app))?;
        let operator = crate::seed_run::off_the_workers(|| crate::operation::record::operator_rows(&data))?;
        // The one key of server code that `dev` takes from the layers (G148): an app that `serve` loads with a raised value
        // loads here too. The check load and each pool of the session have it.
        settings.server_code.loaded_memory_max_mb = crate::serve_settings::loaded_memory_max_mb_of(&package_layers, &registry)?;
        settings.server_code.check_place(&Default::default())?;
        let mut loaded = BackendInputs::load(
            &app,
            &crate::core_package::ManagerRoles::of(&auth_inputs.settings),
            rust,
            Arc::default(),
            &operator,
            Some(&data),
            settings.server_code.pool().runtime.loaded_memory_max_bytes,
        )
        .await?;
        crate::rust_runtime::check_paths(&loaded.app)?;
        let binds = crate::listener_settings::resolve(&package_layers, &registry)?;
        // The limits of the JS listeners, from the layers as for `serve` (plan 3c-2, ruling 4): the pool takes
        // `listeners.calls` at each start of the backend.
        settings.server_code.listeners =
            crate::listener_settings::ListenerSettings::resolve(&package_layers, &registry, settings.server_code.places())?;
        let kept_listeners = Arc::new(Mutex::new(crate::listener_settings::KeptListeners::new(binds, port, settings.js_listener_defaults)));
        kept_listeners.lock().unwrap_or_else(PoisonError::into_inner).check(&loaded.app)?;
        crate::stored_settings::settle_packages(&mut package_layers, &registry, &data, &loaded.app.packages)?;
        let package_settings = crate::package_settings::resolve_package_settings(&loaded.app.packages, &package_layers, &mut registry)?;
        for warning in &package_settings.warnings {
            tracing::warn!(code = warning.code, "{}: {}", warning.code, warning.message);
        }
        let package_secrets = package_settings.secret_keys.iter().cloned().collect();
        auth_inputs.add_package_keys(package_settings.secret_keys, package_settings.restart_keys);
        loaded.package_config = package_settings.config;
        // A local of this start, not a setting: the backend restarts of the session do not seed again.
        let seed_on = seed_on_start(seed.as_ref(), &loaded.app, &app, &package_layers, &registry)?;
        let auth = Arc::new(auth_inputs);
        let inputs = Arc::new(loaded);
        let help_values = Arc::new(crate::help_values::help_values_for(&inputs.app, &inputs.package_config).await);
        // Each step that can fail comes before the backend start, so an error here leaves no backend that has no stop
        // (review 30).
        let session = session_id()?;
        let secret = SessionSecret::new().context("cannot make the session secret")?;
        let mut layout = layout_of(&app, &inputs.app.client_packages(), &inputs.app.package_imports())?;
        layout.server_read.clone_from(&inputs.read);
        let held = layout.linked.iter().map(|(dir, _)| dir.clone()).collect();
        let lists = Lists::loopback(port, platforms.iter().any(|(platform, _)| *platform == ClientPlatform::Android));
        // The sync socket accepts the origins of the listeners only (spec 13 of 5e): no loopback name with another port.
        // The hub has one list, so it gets the union of the lists of the listeners (Task 17); the guard of each listener
        // applies its own list first. Each start of a backend, also a restart of the backend procedure, takes these
        // settings, so each new hub has the list. `dev` has no `--allow-origin`: the list replaces the settings' own.
        let lan_lists = lan.as_ref().map(|lan| lan.lists(lan_listen_port));
        // The HTTPS listeners have the lists of their HTTP twins with the TLS port (spec 13 of 5e).
        let tls_lists = tls.iter().flat_map(|tls| {
            let loopback = Lists { port: tls.port, ..lists.clone() };
            std::iter::once(loopback).chain(lan.as_ref().map(|lan| lan.tls_lists(tls.port)))
        });
        let listeners: Vec<Lists> = std::iter::once(lists.clone()).chain(lan_lists.clone()).chain(tls_lists).collect();
        settings.sync.allowed_origins = guard::sync_origins_of(&listeners)
            .iter()
            .map(|origin| AllowedOrigin::parse(origin).with_context(|| format!("the sync origin {origin}")))
            .collect::<anyhow::Result<_>>()?;
        settings.sync.local_origins = false;
        // A caller that drops this future during the start waits for the start's thread with `threads` (ruling 1 after
        // Task 29): the thread keeps the lock.
        // `--seed`: an empty database gets the snapshot now; a database with data gets an in-place run after the packages
        // start (plan 4d, ruling 21).
        let counts = ferrobase_js::EngineCounts::new();
        let in_place_env = match &seed_on {
            Some(on) => {
                let timer = crate::hook_timer(&settings);
                crate::seed_snapshot::seed_at_start(&inputs, &data, on, &auth, &settings.server_code, &counts, &timer).await?.in_place
            }
            None => None,
        };
        // One convert service for the whole session: a reload of the backend keeps its places. `dev` reads no `convert.*`
        // key (`dev_registry` ignores them), so it has the settings of `Settings`, the defaults.
        let convert = Arc::new(crate::convert_settings::service_of(settings.convert)?);
        let work = SharedWork { convert, thumbs: Arc::new(crate::thumbs_http::ThumbWork::new()) };
        let mut backend = spawn_start(inputs.clone(), &data, &auth, &settings, &work, &threads, &lock, &counts)
            .await
            .map_err(StartFailure::into_error)?;
        // While no superuser exists: the setup token of this start (1c spec 16.2), on stderr directly and never through the
        // logger.
        if let Ok(Some(line)) = backend.auth.setup_token_line() {
            eprintln!("{line}");
        }
        // The packages start first: the op `package.list` of the control socket answers their states.
        if let Err(error) = start_rust(&inputs, &mut backend, &package_layers, &kept_listeners, &settings.server_code.listeners).await {
            let _ = backend.stop_until(Stop::Final, Limit::default().start()).await;
            return Err(error);
        }
        // The seeds run on the live database, before the ready line: a failure stops the backend (and its packages first) and
        // the start.
        if let (Some(env), Some(on)) = (in_place_env, &seed_on) {
            let kind = crate::seed_run::RunKind::InPlace(backend.live_handles());
            let run = crate::seed_run::SeedRun {
                inputs: &inputs,
                kind,
                env,
                start_ms: on.start_ms,
                utc_offset_minutes: on.utc_offset_minutes,
                limit: crate::seed_run::SeedLimit::timer(on.limit),
                server_code: settings.server_code.clone(),
                counts: counts.clone(),
            };
            if let Err(error) = crate::seed_run::run_seeds(run).await {
                let _ = backend.stop_until(Stop::Final, Limit::default().start()).await;
                return Err(error);
            }
        }
        let setup = seed_setup(&inputs, &package_layers, &settings.server_code, &counts)?;
        let control = match start_backend_control(&backend, &data, setup).await {
            Ok(control) => control,
            Err(error) => {
                // No backend may stay with no stop (review 30): it stops in order before the error goes out.
                let _ = backend.stop_until(Stop::Final, Limit::default().start()).await;
                return Err(error);
            }
        };
        let stop_limit = Limit::default();
        let secret = Arc::new(secret);
        let (clients, client_events) = Clients::new(session.clone(), secret.clone());
        let (lazy, lazy_requests) = mpsc::channel(LAZY_QUEUE);
        let events = broadcast::channel(EVENTS).0;
        #[cfg(feature = "test-support")]
        let native_hooks = NativeHooks::default();
        let gates = native::gates(&platforms);
        let fingerprints = native::debug_fingerprints(&app, &platforms.iter().map(|(client, _)| *client).collect::<Vec<_>>()).await;
        #[cfg(feature = "test-support")]
        native_hooks.set_gates(gates.clone());
        let maps = Arc::new(Mutex::new(NativeMaps::default()));
        #[cfg(feature = "test-support")]
        native_hooks.set_maps(maps.clone());
        let stock = StockSockets::new();
        // The app's native ids filter the reloads by `/message` from the first build, before a bundle request names the
        // app (Review 16, item 2).
        if !platforms.is_empty() {
            for (platform, id) in super::app_ids::native_app_ids(&app) {
                tracing::info!(id = %id, "the {platform} id of the app", platform = platform.as_str());
                stock.bundle_asked(platform, &id);
            }
        }
        let native = NativeRoutes {
            gates,
            session: session.clone(),
            secret: secret.clone(),
            app: Arc::new(app.clone()),
            events: events.clone(),
            warned: Arc::default(),
            stock,
            maps,
            symbolicate_gates: super::symbolicate::SymbolicateGates::default(),
            #[cfg(feature = "test-support")]
            hooks: native_hooks.clone(),
        };
        let plain_http = ferrobase_auth::http::PlainHttpPeers::LoopbackAnd(lan.map_or_default(|lan| lan.devices));
        let pool = Arc::new(RwLock::new(Some(backend.pool.clone())));
        let rust = Arc::new(RwLock::new(backend.rust.as_ref().map_or_default(|running| running.routes.clone())));
        let callers = {
            let callers = DevCallers::default();
            callers.set(Some(&backend.auth));
            Arc::new(callers)
        };
        // The top-level paths of the Rust packages: the same throttle and rule of plain HTTP as their routes. The claimed
        // paths follow the pool of the backend that runs now (plan dav-1c, ruling 8).
        let top_level = TopLevel::new(routes_source(&rust), callers.clone(), plain_http.clone()).with_claims(pool_source(&pool));
        let shared = Shared {
            lists: Arc::new(lists),
            secret,
            clients,
            site: Arc::new(RwLock::new(DevSite::new(&session))),
            hub: Arc::new(HubSlot::new(HubState::Running(backend.hub.clone()), stop_limit.clone())),
            pool,
            files: Arc::new(RwLock::new(Some(backend.files.clone()))),
            thumbs: work.thumbs.clone(),
            data: Arc::new(RwLock::new(Some(api_backend_of(&backend)))),
            rust,
            help_values: Arc::new(RwLock::new(help_values)),
            api: Arc::new(tokio::sync::RwLock::new(Some(api_router(&backend, &plain_http)))),
            callers,
            plain_http,
            lazy,
            native,
            ca_pem: tls.as_ref().map(|tls| Arc::from(tls.ca_pem.as_str())),
            tls_port: tls.as_ref().map(|tls| tls.port),
            top_level,
        };
        let mut dev = DevSession {
            trim: Some(begin_trim(&threads, &backend.files)),
            app,
            fast_refresh,
            data,
            source,
            lock,
            #[cfg(feature = "test-support")]
            hooks: BackendHooks::new(Layout::default(), threads.clone(), &stop_limit, shared.hub.clone()),
            threads,
            counts,
            stop_limit,
            running_database: RunningDatabase::default(),
            events,
            shared,
            client_events,
            lazy_requests,
            seq: backend.seq,
            last_version: backend.schema_version.clone(),
            backend: Some(backend),
            watch: {
                let watch = ferrobase_build::CompileWatch::default();
                crate::backend::set_watch_packages(&watch, &inputs.app);
                watch
            },
            entries_moved: false,
            client_moved: false,
            watch_control,
            held,
            roots_pending: false,
            inputs,
            settings,
            work,
            auth,
            package_layers,
            listeners: kept_listeners,
            package_secrets,
            warned_secrets: Mutex::new(None),
            control: Some(control),
            backend_error: None,
            stop_failed: None,
            backend_event: None,
            web: None,
            compiler_state: String::new(),
            engine: 0,
            web_engine: 0,
            external: ExternalIds::default(),
            start_errors: Vec::new(),
            styles: DevStyles::default(),
            sheet: None,
            output: None,
            css_files: Vec::new(),
            layout,
            build: 1,
            error: None,
            first: BuildState::Ok,
            pages: BTreeMap::new(),
            stale: BTreeSet::new(),
            lazy_failed: BTreeMap::new(),
            natives: NativeSide::default(),
            fingerprints,
            port,
            lan_url: lan_lists.as_ref().and_then(|lists| lists.hosts.first().map(|host| format!("http://{host}:{}", lists.port))),
            tls_port: tls.as_ref().map(|tls| tls.port),
            ca_fingerprint: tls.as_ref().and_then(|tls| super::ca::fingerprint_of_pem(&tls.ca_pem)),
            lan_host: lan_lists.as_ref().and_then(|lists| lists.hosts.first().cloned()),
            #[cfg(feature = "test-support")]
            turns: Arc::default(),
            #[cfg(feature = "test-support")]
            native_hooks,
            #[cfg(feature = "test-support")]
            kept_pages: Arc::default(),
            #[cfg(feature = "test-support")]
            kept_engine: Arc::default(),
        };
        // The watcher started with the app and its linked packages, before the manifests were read: a companion that is a
        // link to a directory outside `node_modules` is a root too (ruling 17).
        dev.rescan_roots().map_err(anyhow::Error::msg)?;
        dev.hooks_after_batch();
        #[cfg(feature = "test-support")]
        dev.threads.clone().before_first_build().await;
        match dev.first_build().await {
            Ok(()) => dev.publish(),
            Err(errors) => {
                dev.first = BuildState::Failed;
                dev.build = 0;
                dev.fail(Vec::new(), errors);
            }
        }
        dev.start_native(&platforms).await?;
        Ok(dev)
    }

    /// The events of the session (spec 5), from now on.
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// The dev sockets of the session (their test hooks).
    #[must_use]
    pub fn clients(&self) -> Arc<Clients> {
        self.shared.clients.clone()
    }

    /// The `/message` and `/hot` sockets of the stock binaries (their test hooks).
    #[must_use]
    pub fn stock_sockets(&self) -> Arc<StockSockets> {
        self.shared.native.stock.clone()
    }

    /// The thumbnail work of the file routes: a test reads its counters to see that server code shares it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn thumb_work_for_tests(&self) -> Arc<crate::thumbs_http::ThumbWork> {
        self.shared.thumbs.clone()
    }

    /// The turns of the loop, in order. A test hook.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn turns(&self) -> Arc<std::sync::Mutex<Vec<TurnRecord>>> {
        self.turns.clone()
    }

    /// The counts of what the session keeps for its pages. A test hook.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn kept(&self) -> KeptCounts {
        KeptCounts { site: self.shared.site.clone(), pages: self.kept_pages.clone(), engine: self.kept_engine.clone() }
    }

    /// The kept sockets of the listeners of the Rust packages and of the JS listeners (their ports). A test hook.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn listener_hook(&self) -> Arc<Mutex<crate::listener_settings::KeptListeners>> {
        self.listeners.clone()
    }

    /// The test hooks of the backend procedure.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn backend_hooks(&self) -> BackendHooks {
        self.hooks.clone()
    }

    /// The test hooks of the native engines.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn native_hooks(&self) -> NativeHooks {
        self.native_hooks.clone()
    }

    /// The database of the backend that runs, for a last close when the process exits at once (a second signal).
    #[must_use]
    pub fn running_database(&self) -> RunningDatabase {
        self.running_database.clone()
    }

    /// Gives the running database to [`RunningDatabase`], and the running database and the layout to the test hooks.
    fn hooks_after_batch(&self) {
        self.running_database.set(self.backend.as_ref().map(|backend| &backend.database));
        #[cfg(feature = "test-support")]
        {
            *self.hooks.database.lock().unwrap_or_else(PoisonError::into_inner) =
                self.backend.as_ref().map(|backend| backend.database.clone());
            *self.hooks.auth.lock().unwrap_or_else(PoisonError::into_inner) =
                self.backend.as_ref().map_or_else(std::sync::Weak::new, |backend| Arc::downgrade(&backend.auth));
            self.hooks.layout.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&self.layout);
        }
    }

    /// Records one turn of the loop (a test hook; nothing in the product).
    fn record(&self, turn: Turn) {
        #[cfg(feature = "test-support")]
        {
            self.kept_pages.store(self.pages.len(), std::sync::atomic::Ordering::SeqCst);
            let batch_waits = self.source.waiting();
            self.turns.lock().unwrap_or_else(PoisonError::into_inner).push(TurnRecord { turn, batch_waits });
        }
        #[cfg(not(feature = "test-support"))]
        let _ = turn;
    }

    /// The router: the guard for each request (`guard::check` with the lists of the listener and the peer, and
    /// `guard::protect` on each answer), `/ws` on the current backend, the dev paths of spec 13, then the site.
    ///
    /// The router needs the peer of each connection: serve it with
    /// `into_make_service_with_connect_info::<SocketAddr>()`. A request with no peer is refused with 500 (a server that
    /// was not made so), never let in.
    pub fn router(&self) -> Router {
        self.router_for((*self.shared.lists).clone())
    }

    /// The router of `/api/` of the backend that runs, with no guard of a listener before it (a test hook: the tests of
    /// the rule of a native sign-in call the auth router alone, so the rule does not depend on the guard).
    #[cfg(feature = "test-support")]
    pub async fn api_router_for_tests(&self) -> Option<Router> {
        self.shared.api.read().await.clone()
    }

    /// The router of one listener whose lists are `lists`: the guard of that listener applies its own peers, hosts and
    /// origins to each request, also to the dev socket and to `/ws` (spec 13 of 5e). The routers of the listeners share
    /// the session.
    pub fn router_for(&self, lists: Lists) -> Router {
        self.router_on(lists, false)
    }

    /// [`DevSession::router_for`] for a listener of TLS: each request has the [`ferrobase_auth::http::TlsTransport`]
    /// marker, which the auth router reads (a router with no marker is plain HTTP).
    pub fn router_for_tls(&self, lists: Lists) -> Router {
        self.router_on(lists, true)
    }

    fn router_on(&self, lists: Lists, tls: bool) -> Router {
        let shared = self.shared.clone();
        let port = shared.lists.port;
        // The rule of plain HTTP of `/api/auth` holds for a bearer of a route too.
        let routes = routes_http::router(Arc::new(
            routes_http::RouteService::new(
                Box::new({
                    let pool = shared.pool.clone();
                    move || pool.read().unwrap_or_else(PoisonError::into_inner).clone()
                }),
                shared.callers.clone(),
                self.settings.server_code.routes(),
                format!("http://127.0.0.1:{port}"),
                Arc::new(ferrobase_data::SystemClock),
            )
            .with_plain_http(shared.plain_http.clone())
            .with_rust(shared.rust_source())
            // A browser start of a route needs an origin of this listener, the list that its guard applies.
            .with_origins({
                let lists = lists.clone();
                Box::new(move |origin| lists.origin(origin))
            }),
        ));
        // The one value of the session: the listeners share its claim cache.
        let top_level = shared.top_level.clone();
        // The rule of plain HTTP of `/api/auth` holds for the file routes too.
        // The v1 data API serves its two file paths with the same service.
        let file_service = Arc::new(
            files_http::FileService::new(
                Box::new({
                    let files = shared.files.clone();
                    move || files.read().unwrap_or_else(PoisonError::into_inner).clone()
                }),
                shared.callers.clone(),
                &self.settings.files,
                Arc::new(ferrobase_data::SystemClock),
            )
            .with_thumbs(shared.thumbs.clone())
            .with_plain_http(shared.plain_http.clone()),
        );
        let file_routes = files_http::router(file_service.clone());
        // The push device routes: the rule of plain HTTP holds for them too. `dev` has no topic (it captures only).
        let push_routes = push_http::router(Arc::new(push_http::PushRoutes {
            auth: Box::new({
                let callers = shared.callers.clone();
                move || callers.auth()
            }),
            caller: shared.callers.clone(),
            clock: Arc::new(ferrobase_data::SystemClock),
            apns_topic: None,
            plain_http: shared.plain_http.clone(),
            next_request: std::sync::atomic::AtomicU64::new(1),
        }));
        // The help values: signed-in users only, with the rule of plain HTTP of the other core routes.
        let help_routes = crate::help_values::router(Arc::new(crate::help_values::HelpRoutes {
            values: shared.help_source(),
            caller: shared.callers.clone(),
            plain_http: shared.plain_http.clone(),
        }));
        // The v1 data API: the backend that runs, the same caller source and rule of plain HTTP as the other routes. The
        // operator routes read the auth service of the backend that runs, as the push routes do.
        let operator_auth: crate::operator_http::AuthSource = {
            let callers = shared.callers.clone();
            Arc::new(move || callers.auth())
        };
        let data_routes = crate::data_http::router(Arc::new(
            crate::data_http::DataApi::new(
                shared.data_source(),
                shared.callers.clone(),
                shared.plain_http.clone(),
                Arc::new(ferrobase_data::SystemClock),
            )
            .with_files(file_service)
            // `dev` runs no long work, so it has a notifier and no marking of runs.
            .with_operator(Arc::new(crate::operator_http::OperatorService::new(operator_auth))),
        ));
        let lists = Arc::new(lists);
        let open = Arc::new(OpenFiles { site: shared.site.clone(), secret: shared.secret.clone(), top_level: top_level.clone() });
        let router = Router::new()
            .merge(routes)
            .merge(file_routes)
            .merge(push_routes)
            .merge(help_routes)
            .merge(data_routes)
            .route(
                "/ws",
                any({
                    let (hub, callers) = (shared.hub.clone(), shared.callers.clone());
                    move |request: Request| {
                        let (hub, callers) = (hub.clone(), callers.clone());
                        async move { sync_socket(&hub, callers.as_ref(), request).await }
                    }
                }),
            )
            .route(
                "/__ferrobase/dev/ws",
                get({
                    let clients = shared.clients.clone();
                    let lists = lists.clone();
                    move |ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, upgrade: WebSocketUpgrade| {
                        let clients = clients.clone();
                        let lists = lists.clone();
                        async move { clients.upgrade(&lists, headers, peer.ip(), upgrade).await }
                    }
                }),
            )
            // The sockets of the stock binary (spec 7 and 16 of 5e). They pass the guard as each path does; they cannot
            // carry the secret.
            .route(
                "/message",
                get({
                    let stock = shared.native.stock.clone();
                    move |RawQuery(query): RawQuery, upgrade: WebSocketUpgrade| {
                        let stock = stock.clone();
                        async move { stock.message(MessageQuery::parse(query.as_deref()), upgrade).await }
                    }
                }),
            )
            .route(
                "/hot",
                get({
                    let stock = shared.native.stock.clone();
                    move |upgrade: WebSocketUpgrade| {
                        let stock = stock.clone();
                        async move { stock.hot(upgrade).await }
                    }
                }),
            )
            .route(
                "/symbolicate",
                any({
                    let native = shared.native.clone();
                    move |ConnectInfo(peer): ConnectInfo<SocketAddr>, method: Method, body: axum::body::Body| {
                        let native = native.clone();
                        async move { native.symbolicate(&method, peer.ip(), body).await }
                    }
                }),
            )
            .route("/api", any(api_answer(shared.api.clone())))
            .route("/api/", any(api_answer(shared.api.clone())))
            // The route `/api/{*rest}` is in `routes`: it answers a package and the 404 JSON of each other path.
            .route("/api/auth", any(api_answer(shared.api.clone())))
            .route("/api/auth/", any(api_answer(shared.api.clone())))
            .route("/api/auth/{*rest}", any(api_answer(shared.api.clone())))
            .route("/__ferrobase/dev/client.js", get(shell))
            .route(
                super::tls::CA_PATH,
                get({
                    let ca_pem = shared.ca_pem.clone();
                    move || {
                        let ca_pem = ca_pem.clone();
                        async move { ca_certificate(ca_pem.as_deref()) }
                    }
                }),
            )
            .route(
                super::tls::TLS_PORT_PATH,
                get({
                    let tls_port = shared.tls_port;
                    move || async move { tls_port_answer(tls_port) }
                }),
            )
            .route(
                "/__ferrobase/dev/lazy",
                get({
                    let lazy = shared.lazy.clone();
                    let clients = shared.clients.clone();
                    move |Query(query): Query<LazyQuery>| {
                        let lazy = lazy.clone();
                        let clients = clients.clone();
                        async move { lazy_chunk(&clients, &lazy, query).await }
                    }
                }),
            )
            .fallback({
                let site = shared.site.clone();
                let secret = shared.secret.clone();
                let native = shared.native.clone();
                let phones_only = lists.phones_only;
                move |ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request| {
                    let site = site.clone();
                    let secret = secret.clone();
                    let native = native.clone();
                    let top_level = top_level.clone();
                    async move {
                        // A declared top-level path of a Rust package is not a path of the web app or of a native engine.
                        let request = match top_level.dispatch_declared(request).await {
                            Ok(response) => return response,
                            Err(request) => request,
                        };
                        let (method, uri, headers) = (request.method().clone(), request.uri().clone(), request.headers().clone());
                        if phones_only && read_site(&site).is_web_payload(uri.path()) {
                            return StatusCode::FORBIDDEN.into_response();
                        }
                        // The stock React Native paths first (spec 7 of 5e), then the claimed paths, then the site. The native
                        // paths must come before the claims: a bundle path is known by its last segment only, so
                        // `/<claimed>/x.bundle` is the native client's, not the package's.
                        if let Some(answer) = native.answer(&method, &uri, &headers, peer.ip()).await {
                            return answer;
                        }
                        let request = match top_level.dispatch_claimed(*request).await {
                            Ok(response) => return response,
                            Err(request) => request,
                        };
                        read_site(&site).respond(request.method(), request.uri(), request.headers(), &secret)
                    }
                }
            })
            .layer(middleware::from_fn(move |request: Request, next: Next| {
                let lists = lists.clone();
                let open = open.clone();
                async move {
                    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(peer)| peer.ip());
                    // A file download answers as `serve` does (G117): another site may load it.
                    let file_route = guard::is_file_route(request.method(), request.uri().path());
                    let check = if file_route { guard::check_open } else { guard::check };
                    let mut response = match peer {
                        Some(peer) => match check(request.headers(), &lists, peer) {
                            Ok(()) => next.run(request).await,
                            // The router never gets a request of another site that is not a file route: a file of
                            // `public/` answers it from the site, or it is refused.
                            Err(status) => open.public_file(&request, &lists, peer).unwrap_or_else(|| status.into_response()),
                        },
                        None => {
                            tracing::error!("a request of the dev server has no peer address: it is refused");
                            StatusCode::INTERNAL_SERVER_ERROR.into_response()
                        }
                    };
                    // A package or a native answer keeps the resource policy; only the site marks a file of `public/`.
                    // A file download keeps its own policy: only a file of `public/` gets the frame headers.
                    if response.extensions().get::<guard::PublicFile>().is_some() {
                        guard::protect_public(response.headers_mut());
                    } else if file_route {
                        guard::protect_open(response.headers_mut());
                    } else {
                        guard::protect(response.headers_mut());
                    }
                    response
                }
            }));
        if tls {
            router.layer(middleware::map_request(|mut request: Request| async move {
                request.extensions_mut().insert(ferrobase_auth::http::TlsTransport);
                request
            }))
        } else {
            router
        }
    }

    /// Serves the router of `lists` on `tcp` (a second listener of a test, spec 13 of 5e). A test hook.
    #[cfg(feature = "test-support")]
    pub fn serve_on(&self, tcp: tokio::net::TcpListener, lists: Lists) -> tokio::task::JoinHandle<()> {
        let router = ferrobase_tls::linger::lingering(self.router_for(lists));
        ferrobase_log::spawn(async move {
            let _ = axum::serve(tcp, router.into_make_service_with_connect_info::<SocketAddr>()).await;
        })
    }

    /// The lists of the loopback listener with the port `port`: the lists of its HTTPS twin (spec 13 of 5e).
    #[must_use]
    pub fn loopback_lists_on(&self, port: u16) -> Lists {
        Lists { port, ..(*self.shared.lists).clone() }
    }

    /// Serves the router of `lists` on an HTTPS listener on `tcp` with `config` and the same lists, as `dev --tls` does
    /// (a test hook).
    #[cfg(feature = "test-support")]
    pub fn serve_tls_on(
        &self,
        tcp: tokio::net::TcpListener,
        config: Arc<rustls::ServerConfig>,
        lists: Lists,
    ) -> tokio::task::JoinHandle<()> {
        let listener = super::tls::TlsListener::with_config(tcp, config, lists.clone());
        let router = ferrobase_tls::linger::lingering(self.router_for_tls(lists));
        let listener = axum::serve::ListenerExt::tap_io(listener, |_| {});
        ferrobase_log::spawn(async move {
            let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
        })
    }

    /// The `ready` event for the address `url`.
    #[must_use]
    pub fn ready(&self, url: &str) -> Event {
        Event::Ready {
            url: url.to_string(),
            seq: self.seq,
            mode: "dev",
            session: self.shared.clients.session().to_string(),
            build: self.build,
            state: self.first,
            native: self.native_ready(),
            addresses: self.addresses(),
            lan_url: self.lan_url.clone(),
            tls_url: self.tls_port.map(|port| format!("https://127.0.0.1:{port}")),
            ca_url: self.tls_port.map(|_| format!("{url}{}", super::tls::CA_PATH)),
            ca_fingerprint: self.ca_fingerprint.clone(),
        }
    }

    /// The address of the server for each kind of device that a native engine serves (spec 12 of 5e). The emulator
    /// and the USB phone are two targets of Android: the first needs no `adb reverse` when the binary has the port.
    fn addresses(&self) -> Vec<Address> {
        let port = self.port;
        let mut addresses = Vec::new();
        for ready in self.native_ready() {
            match ready.platform {
                ClientPlatform::Ios => addresses.push(Address { target: "ios-simulator", url: format!("http://localhost:{port}") }),
                ClientPlatform::Android => {
                    addresses.push(Address { target: "android-emulator", url: format!("http://10.0.2.2:{port}") });
                    addresses.push(Address { target: "android-usb", url: format!("http://localhost:{port}") });
                }
                ClientPlatform::Web => {}
            }
        }
        if let Some(url) = &self.lan_url {
            addresses.push(Address { target: "lan", url: url.clone() });
        }
        // The HTTPS twins (spec 14 of 5e): the loopback one and the LAN one.
        if let Some(tls_port) = self.tls_port {
            addresses.push(Address { target: "tls", url: format!("https://127.0.0.1:{tls_port}") });
            if let Some(host) = &self.lan_host {
                addresses.push(Address { target: "lan-tls", url: format!("https://{host}:{tls_port}") });
            }
        }
        addresses
    }

    /// The loop. Ends with `Ok` when the change source ended; then it closes the engine and stops the backend.
    ///
    /// # Errors
    ///
    /// The backend did not stop.
    pub async fn run(self) -> anyhow::Result<()> {
        self.run_until(std::future::pending(), async {}).await
    }

    /// The loop, until the change source ends or `stop` ends. `stop` cancels the turn that runs (a batch, a lazy
    /// compile or an event of a socket, review 26): a build that does not end cannot hold the stop. Then
    /// `close_listener` runs (the caller stops taking new connections, so no client gets in after the sockets closed),
    /// the dev sockets close, the engine closes, and the backend stops.
    ///
    /// A cancelled batch can leave a step half done; the stop that follows does not need it. A build of the engine that
    /// the cancel left running ends before the engine closes. A start or a stop of a backend that the stop cancelled goes
    /// on, on its thread: the loop waits for it, with the lock of the data directory held, so a migration commits or
    /// rolls back and a database stops before this returns; a backend that such a start gave stops as the final stop
    /// (review 27, ruling 2 after Task 29). This wait has no time limit: a second signal of `ferrobase dev` exits at once.
    ///
    /// # Errors
    ///
    /// The backend did not stop, or a backend of a cancelled start did not stop.
    pub async fn run_until(mut self, stop: impl Future<Output = ()>, close_listener: impl Future<Output = ()>) -> anyhow::Result<()> {
        tokio::pin!(stop);
        if let Some(errors) = self.error.clone() {
            // The `failed` event of the first build, after `ready`.
            self.emit(Event::failed(ClientPlatform::Web, Vec::new(), errors));
        }
        self.native_first_failures();
        // A batch that waits goes next after each turn that was no batch (review of Task 23): the events of the sockets
        // and the lazy requests go first otherwise, but they cannot hold off the batches.
        let mut batch_first = false;
        loop {
            let next = if batch_first {
                tokio::select! {
                    biased;
                    () = &mut stop => break,
                    waiting = self.source.next() => Work::Batch(waiting),
                    Some(event) = self.client_events.recv() => Work::Client(event),
                    Some(request) = self.lazy_requests.recv() => Work::Lazy(request),
                }
            } else {
                tokio::select! {
                    biased;
                    () = &mut stop => break,
                    Some(event) = self.client_events.recv() => Work::Client(event),
                    Some(request) = self.lazy_requests.recv() => Work::Lazy(request),
                    waiting = self.source.next() => Work::Batch(waiting),
                }
            };
            batch_first = !matches!(next, Work::Batch(_));
            if matches!(next, Work::Batch(None)) {
                break;
            }
            let cancelled = tokio::select! {
                biased;
                () = &mut stop => true,
                () = self.turn(next) => false,
            };
            if cancelled {
                tracing::info!("the stop cancelled the running turn");
                break;
            }
        }
        close_listener.await;
        self.shared.clients.close_all();
        self.shared.native.stock.close_all();
        if let Some(web) = self.web.take()
            && let Err(error) = web.close().await
        {
            tracing::warn!(error = %error, "the web engine did not close cleanly");
        }
        self.close_native().await;
        // No upgrade reaches the old hub after this, and an upgrade that waits for a restart gets 503.
        self.shared.hub.set(HubState::Down);
        self.shared.set_pool(None);
        self.shared.set_files(None);
        self.shared.set_data(None);
        self.shared.set_rust(RustRoutes::default());
        self.close_auth().await;
        let stopped = match self.backend.take() {
            Some(backend) => self.stop_backend(backend, Stop::Final).await,
            None => Ok(()),
        };
        // Also after a stop that failed: the lock stays held until the cancelled threads ended. Clones: the future must
        // be `Send`, and the session is not `Sync`.
        let (threads, limit) = (self.threads.clone(), self.stop_limit.clone());
        let cancelled = threads.end_until(&limit).await;
        stopped.with_context(|| format!("the backend on {} did not stop", self.data.display()))?;
        cancelled.with_context(|| format!("a backend that the stop cancelled on {} did not stop", self.data.display()))?;
        Ok(())
    }

    /// One turn of the loop for `work` (never the end of the change source).
    async fn turn(&mut self, work: Work) {
        match work {
            Work::Client(event) => self.client_turn(event).await,
            Work::Lazy(request) => self.lazy_turn(request).await,
            Work::Batch(Some(waiting)) => {
                // Recorded when the turn starts: the batch's events go out before it ends, and a test that reads the
                // log at its `built` event must find the batch there.
                self.record(Turn::Batch);
                self.batch(waiting).await;
            }
            Work::Batch(None) => {}
        }
    }

    /// One turn for an event of a dev socket.
    async fn client_turn(&mut self, event: ClientEvent) {
        self.client_event(event).await;
        self.record(Turn::Client);
    }

    /// One turn for a lazy request.
    async fn lazy_turn(&mut self, request: LazyRequest) {
        // The page went away before the loop took its request: nothing to compile.
        if request.answer.is_closed() {
            self.record(Turn::LazyDropped);
            return;
        }
        let answer = self.lazy(&request.id, &request.client).await;
        // A request whose connection closed has no one to answer.
        let _ = request.answer.send(answer);
        self.record(Turn::Lazy);
    }

    fn emit(&self, event: Event) {
        // A test that got the event reads what the engine kept then.
        #[cfg(feature = "test-support")]
        {
            *self.kept_engine.lock().unwrap_or_else(PoisonError::into_inner) = self.web.as_ref().map(DevWeb::kept);
        }
        // No receiver is no error: the command or a test subscribes when it wants the events.
        let _ = self.events.send(event);
    }

    /// The options of a new engine.
    fn dev_options(&self) -> DevOptions {
        DevOptions {
            env: process_environment(),
            fast_refresh: self.fast_refresh,
            cache: Some(self.data.join("cache")),
            engine: self.engine,
            external_ids: self.external.clone(),
            watch: self.watch.clone(),
            ..DevOptions::default()
        }
    }

    /// Closes the engine and starts a new one (spec 8, "A new engine"). Each page that is open is a client of the new
    /// engine; a page whose socket is closed comes back to a reload.
    async fn new_engine(&mut self) -> Result<Task, Vec<Diagnostic>> {
        if let Some(web) = self.web.take()
            && let Err(error) = web.close().await
        {
            tracing::warn!(error = %error, "the web engine did not close cleanly");
        }
        self.engine += 1;
        self.web_engine = self.engine;
        write_site(&self.shared.site).set_engine(ClientPlatform::Web, self.engine);
        let pages = std::mem::take(&mut self.pages);
        match DevWeb::start(&self.app, self.dev_options()).await {
            Ok((web, task)) => {
                // The page of the next good build runs the refresh script of this engine before its entry (spec 22).
                write_site(&self.shared.site).set_refresh_script(web.refresh_script().as_deref());
                // The stale ids are those of the last engine only (review of Task 23): a config batch always gives a new
                // build number, so a page of an older engine comes back with an older build, which the sockets refuse.
                self.stale.clear();
                for (client, connected) in pages {
                    if connected {
                        web.register_client(&client).await;
                        self.pages.insert(client, true);
                    } else {
                        self.lazy_failed.remove(&client);
                        self.stale.insert(client);
                    }
                }
                self.web = Some(web);
                self.start_errors.clear();
                self.compiler_state.clone_from(&task.react_compiler.state);
                Ok(task)
            }
            Err(error) => {
                // No engine runs. A page that is connected stays a page: the engine of the fix registers it, and it
                // gets that batch's frame. Only a page that is away when the engine goes cannot come back to its
                // state (review of Task 23).
                for (client, connected) in pages {
                    if connected {
                        self.pages.insert(client, true);
                    } else {
                        self.lazy_failed.remove(&client);
                        self.stale.insert(client);
                    }
                }
                self.start_errors = error.diagnostics();
                Err(self.start_errors.clone())
            }
        }
    }

    /// Reads `public/` again.
    fn read_public(&mut self) -> Result<(), Vec<Diagnostic>> {
        write_site(&self.shared.site).read_public(&self.app).map_err(|error| error.diagnostics())
    }

    /// The first engine, its build, `public/` and the stylesheet.
    async fn first_build(&mut self) -> Result<(), Vec<Diagnostic>> {
        let task = self.new_engine().await?;
        // The first build has no `built` event: the log is the only place of its warnings (as `ferrobase build` prints
        // them).
        log_warnings(&task.warnings);
        let output = task.build?;
        self.css_files.clone_from(&output.css_files);
        self.output = Some(output);
        self.read_public()?;
        self.run_styles().await.map(|_| ())
    }

    /// The styles step for the CSS files of the last output: `true` when the stylesheet changed.
    async fn run_styles(&mut self) -> Result<bool, Vec<Diagnostic>> {
        let css_files = self.css_files.clone();
        let step = self.styles.run(&self.app, &css_files).await;
        self.styles_result(step)
    }

    fn styles_result(&mut self, step: Result<StyleStep, ferrobase_build::BuildError>) -> Result<bool, Vec<Diagnostic>> {
        match step {
            Ok(StyleStep::Unchanged) => Ok(false),
            Ok(StyleStep::Changed(sheet)) => {
                self.layout.style_read = sheet.iter().flat_map(|sheet| sheet.read.iter().cloned()).collect();
                self.layout.scan_dirs = sheet.iter().flat_map(|sheet| sheet.scan_dirs.iter().cloned()).collect();
                self.sheet = sheet;
                Ok(true)
            }
            Err(error) => Err(error.diagnostics()),
        }
    }

    /// The site, the sockets and the page agree on the build (review of Task 22): the page of the site has `build`, and
    /// a page that loads it says `hello` with the build of the sockets.
    fn publish(&mut self) {
        let mut site = write_site(&self.shared.site);
        match &self.output {
            Some(output) => site.set_build(output, self.sheet.as_ref(), self.build),
            None => site.set_stylesheet(self.sheet.as_ref(), self.build),
        }
        // A build error covers the page first; else the error of the backend procedure shows.
        let error = self
            .error
            .as_ref()
            .map(|errors| ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, errors) })
            .or_else(|| self.backend_error.clone());
        self.shared
            .clients
            .set_state(ClientPlatform::Web, PageState { build: site.build(), error, route_errors: self.lazy_failed.clone() });
    }

    /// A failed batch (rule 1 of spec 10): the site keeps its files, each page gets the error, and the `failed` event.
    fn fail(&mut self, changed: Vec<String>, errors: Vec<Diagnostic>) {
        log_errors(&errors);
        self.error = Some(errors.clone());
        self.publish();
        let body = ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, &errors) };
        for client in self.shared.clients.ids_of(ClientPlatform::Web) {
            self.shared.clients.send(&client, ServerFrame::Error(body.clone()));
        }
        self.emit(Event::failed(ClientPlatform::Web, changed, errors));
    }

    /// The paths that the session knows, for the merge: the modules of the engine and the files of the classes.
    fn known(&self) -> BTreeSet<PathBuf> {
        let mut known = self.web.as_ref().map_or_default(DevWeb::module_files);
        known.extend(self.layout.server_read.iter().cloned());
        known.extend(self.layout.style_read.iter().cloned());
        known.extend(self.native_modules());
        known
    }

    /// One merged batch: steps 1 to 9 of the loop.
    async fn batch(&mut self, waiting: Waiting) {
        #[cfg(feature = "test-support")]
        crate::test_hooks::hold_batch_on_stdin();
        let started = Instant::now();
        // Before the merge: the merge turns the `Delete` of a link to a package into the `Delete` of each module below
        // it, and the link itself is the change that the re-scan needs.
        // A directory that the watcher could not watch is tried again by the next batch, whatever its change.
        let rescan = self.roots_pending || self.rescan_wanted(waiting.iter().flatten());
        let changes = merge(waiting, &self.known());
        let classified: Vec<(FileChange, Classes)> = changes
            .into_iter()
            .map(|change| {
                let classes = classify(&self.layout, &change);
                (change, classes)
            })
            .filter(|(_, classes)| !classes.is_empty())
            .collect();
        if classified.is_empty() {
            return;
        }
        let mut classes = classified.iter().fold(Classes::default(), |all, (_, classes)| all.union(*classes));
        let changed: Vec<String> = classified.iter().filter_map(|(change, _)| app_path(&self.layout, &change.path)).collect();
        // Step 9, the backend procedure (spec 15). Its steps 1 to 3 go first: the check of step 3 waits for the writer,
        // and while it waits the loop serves the dev sockets and the lazy requests, before the web task of the batch
        // (review of Task 24). Its steps 4 to 7 run after the web task and before the frames of the pages: a new schema
        // version is rule 3 of spec 10.
        // The backend procedure reads the manifests of the new package set (the client packages of the full build of this
        // batch), so a change that asks for the re-scan is a Server change too (ruling 17).
        classes.server |= rescan;
        let restart = if classes.server { self.backend_procedure().await } else { None };
        // A moved server entry changes the guard of each engine, so each engine starts again, as for a config file.
        classes.config |= std::mem::take(&mut self.entries_moved);
        classes.routes |= std::mem::take(&mut self.client_moved);
        // Ruling 17: a change of the package set (a new or a removed package directory, `package.json`, the lockfile) can
        // change the directories that the watcher needs. The batch is a Routes batch: the full build reads the new set.
        let mut watch_failure = None;
        if rescan {
            classes.routes = true;
            watch_failure = self.rescan_roots().err();
        }
        let web = self.work(&classified, classes).await;
        let schema_changed = match restart {
            Some(new) => self.restart(new).await,
            None => false,
        };
        // The batch is a batch error of the kind `backend` that names the directory. The event of the restart (if any) is
        // kept: both are emitted, the failure last. The directory is not held, so the next batch tries it again.
        let mut watch_event = None;
        if let Some(message) = watch_failure {
            let restart_event = self.backend_event.take();
            self.backend_failed_with(message);
            watch_event = self.backend_event.take();
            self.backend_event = restart_event;
        }
        match web {
            Ok((task, css_changed)) => self.good(changed.clone(), classes, task.as_ref(), css_changed, schema_changed, started).await,
            Err(errors) => self.fail(changed.clone(), errors),
        }
        // The event of the web task first, then that of the backend procedure (the order of the steps of spec 15).
        if let Some(event) = self.backend_event.take() {
            self.emit(event);
        }
        if let Some(event) = watch_event {
            self.emit(event);
        }
        // The tasks of the native engines (5e) run in their worker, after the web frames and the backend procedure
        // (Review 15, item 3): the next turn of the loop (a lazy request, a socket event, the next batch's web task)
        // does not wait for them.
        // A config file (a `package.json`, a lockfile) can change the native set, so the next `hello` is compared with the
        // new debug fingerprint. It is computed before the native job, so the events of the job come after it.
        if classes.config {
            self.refresh_fingerprints().await;
        }
        self.native_job(classified, classes, changed, schema_changed, started);
        self.hooks_after_batch();
    }

    /// Whether a change of `classified` asks for the re-scan of the watched roots (ruling 17): a new or a removed entry
    /// directly under `packages/`, `package.json`, or the lockfile. Nothing under `node_modules` is watched (ruling 42), so
    /// a link that a person makes there by hand shows only through `package.json`.
    fn rescan_wanted<'a>(&self, mut changes: impl Iterator<Item = &'a FileChange>) -> bool {
        changes.any(|change| {
            let Some(path) = app_path(&self.layout, &change.path) else { return false };
            let parts: Vec<String> = path.split('/').filter(|part| !part.is_empty()).map(fold).collect();
            match parts.as_slice() {
                [name] => name == "package.json" || name == "pnpm-lock.yaml",
                [top, _] => top == "packages" && matches!(change.kind, ChangeKind::Create | ChangeKind::Delete),
                _ => false,
            }
        })
    }

    /// The re-scan of ruling 17: the roots of the package set now (`WatchRoots::of_set` over the client packages of the
    /// last good load), the difference with the roots that the watcher holds, and the layout of the classes. One `info`
    /// line `linked_packages_changed` for a scan that changed the roots. A directory that cannot be watched is an error
    /// that names it; it is not held, so the next batch (of any kind) tries it again.
    ///
    /// A companion that cannot be watched when the session starts fails the start of `dev` (the first re-scan returns the
    /// error): there is no running session whose error screen could say it, and the person fixes the directory and starts
    /// again. In a running session the same failure is a batch error and the session goes on.
    ///
    /// # Errors
    ///
    /// The text of the first failure.
    fn rescan_roots(&mut self) -> Result<(), String> {
        let client = self.watch.client_packages();
        let roots = WatchRoots::of_set(&self.app, &self.data, &client).map_err(|error| format!("{error:#}"))?;
        let wanted = roots.held();
        let removed: Vec<PathBuf> = self.held.difference(&wanted).cloned().collect();
        let added: Vec<PathBuf> = wanted.difference(&self.held).cloned().collect();
        let mut failure = None;
        for dir in &removed {
            if let Err(error) = self.watch_control.remove_root(dir) {
                tracing::warn!(dir = %dir.display(), error = %printable(&format!("{error:#}")), "the file watcher did not stop watching a directory");
            }
            self.held.remove(dir);
        }
        let mut watching = Vec::new();
        for dir in &added {
            match self.watch_control.add_root(dir) {
                Ok(()) => {
                    self.held.insert(dir.clone());
                    watching.push(dir.clone());
                }
                Err(error) => {
                    failure.get_or_insert_with(|| format!("the directory {} cannot be watched: {error:#}", dir.display()));
                }
            }
        }
        if let Err(error) = self.layout.set_links(&self.app) {
            failure.get_or_insert_with(|| format!("{error:#}"));
        }
        self.layout.client = client_dirs_of(&client, &self.watch.package_imports());
        self.layout.companions = companion_roots(&self.layout.app, &client);
        if !removed.is_empty() || !watching.is_empty() {
            let shown = |dirs: &[PathBuf]| dirs.iter().map(|dir| dir.display().to_string()).collect::<Vec<_>>().join(", ");
            tracing::info!(
                added = %printable(&shown(&watching)),
                removed = %printable(&shown(&removed)),
                "linked_packages_changed: the watched package directories changed"
            );
        }
        self.roots_pending = failure.is_some();
        failure.map_or(Ok(()), Err)
    }

    /// Steps 1 to 3 of the backend procedure of spec 15 for a batch with a Server path: the new inputs when the backend
    /// must start again with them (steps 4 to 7, [`DevSession::restart`]), else `None`, with the `backend` event and the
    /// frames `error` and `clear` of the kinds `backend` and `schema` made.
    /// The settings of the packages of `app`, from the layers of the start. A secret key that the start did not know
    /// cannot reach auth now, so it is a warning.
    fn resolve_package_settings(&self, app: &crate::app::App) -> anyhow::Result<Arc<ferrobase_js::PackageConfig>> {
        let mut registry = crate::serve_settings::dev_registry()?;
        let resolved = crate::package_settings::resolve_package_settings(&app.packages, &self.package_layers, &mut registry)?;
        for warning in &resolved.warnings {
            tracing::warn!(code = warning.code, "{}: {}", warning.code, warning.message);
        }
        let secrets: std::collections::BTreeSet<String> = resolved.secret_keys.iter().cloned().collect();
        // One warning for each change: the set that was warned about is kept, so a later batch with the same set is quiet,
        // and a return to the set of the start clears it.
        let mut warned = self.warned_secrets.lock().unwrap_or_else(PoisonError::into_inner);
        if secrets == self.package_secrets {
            *warned = None;
        } else if warned.as_ref() != Some(&secrets) {
            tracing::warn!(
                code = "secret_keys_changed",
                "secret_keys_changed: the secret keys of the packages changed: restart dev to apply them (the auth service keeps the keys of the start)"
            );
            *warned = Some(secrets);
        }
        Ok(resolved.config)
    }

    async fn backend_procedure(&mut self) -> Option<Arc<BackendInputs>> {
        if let Some(message) = self.stop_failed.clone() {
            self.backend_failed_with(message);
            return None;
        }
        // Step 1: the schemas, the server bundle (built and loaded once), the migration files.
        let mut read = BTreeSet::new();
        let (rust, config) = (self.inputs.app.rust.clone(), self.inputs.package_config.clone());
        // The operator packages of the data directory are in the set (ruling 36 of plan 4c). `dev` runs no operation, and the
        // session holds the lock of the directory until it ends, so no operation with no server runs (or dies) on it: the
        // tree of the lock that the start of the session made is not made again here.
        let loaded = match crate::seed_run::off_the_workers(|| crate::operation::record::operator_rows(&self.data)) {
            Ok(operator) => {
                BackendInputs::load_reading(
                    &self.app,
                    &mut read,
                    &crate::core_package::ManagerRoles::of(&self.auth.settings),
                    rust,
                    config,
                    &operator,
                    Some(&self.data),
                    self.settings.server_code.pool().runtime.loaded_memory_max_bytes,
                )
                .await
            }
            Err(error) => Err(error),
        };
        let loaded = loaded.and_then(|mut new| {
            crate::rust_runtime::check_paths(&new.app)?;
            self.listeners.lock().unwrap_or_else(PoisonError::into_inner).check(&new.app)?;
            new.package_config = self.resolve_package_settings(&new.app)?;
            Ok(new)
        });
        let new = match loaded {
            Ok(new) => new,
            Err(error) => {
                // The files of the failed load are added: the load stops at the first package that fails, so the
                // files of the last good load stay for the packages after it (and for the fix of a missing import).
                self.layout.server_read.extend(read);
                self.layout.backend_failed = true;
                self.backend_failed_with(format!("{error:#}"));
                return None;
            }
        };
        self.layout.server_read.clone_from(&new.read);
        self.layout.backend_failed = false;
        self.layout.fallback_targets = fallback_targets_of(&self.layout.app, &new.app.package_imports());
        let entries = crate::backend::server_entries_of(&new.app);
        if entries != self.watch.server_entries() {
            self.watch.set_server_entries(entries);
            self.entries_moved = true;
        }
        // A change of the client packages is a Routes batch: the full build reads the new set (its route table, its
        // owners and `ferrobase:packages` are made again from the watch). The backend procedure runs before the web task of
        // the batch, so that build is the one of this batch (B5).
        // Spec 14.4.7: a change of the map (a `name` or the `exports` of a `package.json`, or the package set) is a Routes
        // batch too: the full build reads the new map from the watch, and the classes the new targets.
        let client_packages = new.app.client_packages();
        let package_imports = new.app.package_imports();
        let client_changed = client_packages != self.watch.client_packages();
        let imports_changed = package_imports != self.watch.package_imports();
        if client_changed || imports_changed {
            self.layout.client = client_dirs_of(&client_packages, &package_imports);
            self.client_moved = true;
        }
        if client_changed {
            self.watch.set_client_packages(client_packages);
        }
        if imports_changed {
            self.watch.set_package_imports(package_imports);
        }
        // A new build identity (a new commit or package version at this load, ruling 13 of plan G85) is a Routes batch
        // too: `ferrobase:packages` holds it, and the full build reads it from the watch.
        let build_identity = new.app.build_identity();
        if build_identity != self.watch.build_identity() {
            self.watch.set_build_identity(build_identity);
            self.client_moved = true;
        }
        let new = Arc::new(new);
        let Some(running) = &self.backend else {
            // Steps 2 and 3 are skipped when no backend runs.
            return Some(new);
        };
        // Step 2.
        if new.same_as(&self.inputs) {
            let schema_version = running.schema_version.clone();
            self.clear_backend_error();
            self.backend_event = Some(Event::Backend { state: BackendState::Unchanged, schema_version, message: None });
            return None;
        }
        // Step 3: no new migration file, and tables that do not match the new schemas.
        if new.same_migration_names(&self.inputs) {
            let database = running.database.clone();
            match self.check_tables(new.clone(), database).await {
                Ok(None) => {}
                Ok(Some(text)) => {
                    self.backend_pending(text);
                    return None;
                }
                Err(message) => {
                    self.backend_failed_with(message);
                    return None;
                }
            }
        }
        Some(new)
    }

    /// The check of step 3: a read of the running database on a blocking thread, which waits for the writer, at most until
    /// the limit of a stop. It does not hold the loop (review of Task 24): while it waits, the loop takes the events of
    /// the dev sockets and the lazy requests (the batch waits). At the limit the loop gives the check up: its thread
    /// ends alone, and no one reads its answer. `Ok(Some(text))` is a schema with no migration file; `Err` a failure.
    async fn check_tables(
        &mut self,
        inputs: Arc<BackendInputs>,
        database: Arc<ferrobase_data::Database>,
    ) -> Result<Option<String>, String> {
        /// What the wait for the check takes next.
        enum Next {
            Checked(Result<anyhow::Result<Option<String>>, tokio::task::JoinError>),
            Limit,
            Client(ClientEvent),
            Lazy(LazyRequest),
        }
        let mut checked = ferrobase_log::spawn_blocking(move || schema_pending(&inputs, &database));
        #[cfg(feature = "test-support")]
        self.hooks.checks.send_modify(|checks| *checks += 1);
        let limit = self.limit();
        tokio::pin!(limit);
        loop {
            let next = tokio::select! {
                biased;
                checked = &mut checked => Next::Checked(checked),
                () = &mut limit => Next::Limit,
                Some(event) = self.client_events.recv() => Next::Client(event),
                Some(request) = self.lazy_requests.recv() => Next::Lazy(request),
            };
            match next {
                Next::Checked(Ok(Ok(pending))) => return Ok(pending),
                Next::Checked(Ok(Err(error))) => return Err(format!("{error:#}")),
                Next::Checked(Err(error)) => return Err(format!("the check of the tables did not end: {error}")),
                Next::Limit => {
                    return Err(format!("the check of the tables did not end in {} s: a write still runs", STOP_LIMIT.as_secs()));
                }
                Next::Client(event) => self.client_turn(event).await,
                Next::Lazy(request) => self.lazy_turn(request).await,
            }
        }
    }

    /// Waits until no seed run holds `gate`, and takes it. The loop serves the dev sockets and the lazy requests meanwhile, as
    /// the check of step 3 does.
    async fn wait_for_seed_run(&mut self, gate: Arc<tokio::sync::Mutex<()>>) -> tokio::sync::OwnedMutexGuard<()> {
        /// What the wait takes next.
        enum Next {
            Free(tokio::sync::OwnedMutexGuard<()>),
            Client(ClientEvent),
            Lazy(LazyRequest),
        }
        loop {
            let next = tokio::select! {
                biased;
                guard = gate.clone().lock_owned() => Next::Free(guard),
                Some(event) = self.client_events.recv() => Next::Client(event),
                Some(request) = self.lazy_requests.recv() => Next::Lazy(request),
            };
            match next {
                Next::Free(guard) => return guard,
                Next::Client(event) => self.client_turn(event).await,
                Next::Lazy(request) => self.lazy_turn(request).await,
            }
        }
    }

    /// Steps 4 to 7: stop the running backend, start one with `new`. `true` when it started with another schema
    /// version.
    async fn restart(&mut self, new: Arc<BackendInputs>) -> bool {
        let changed = self.restart_steps(new).await;
        // An upgrade that waits for a restart whose new backend did not start gets 503 now, not at its bound.
        self.shared.hub.settle();
        changed
    }

    /// [`Self::restart`] up to the end of the restart.
    async fn restart_steps(&mut self, new: Arc<BackendInputs>) -> bool {
        // A seed run of the control op uses the pool and the database of this backend: the restart waits for its end, and
        // goes on with the lock held, so that the next run is the one of the new backend (plan 4d, ruling 43).
        let gate = self.control.as_ref().and_then(Control::seed_gate);
        let _seed_run = match gate {
            Some(gate) => Some(self.wait_for_seed_run(gate).await),
            None => None,
        };
        if let Some(running) = self.backend.take() {
            // No new upgrade reaches the old hub from now on (review of Task 20). A new upgrade waits for the hub of the
            // new backend, at most for the limit of a stop, and gets 503 after that bound or when no new backend starts:
            // a page that reconnects in the gap of a restart gets a socket, not a failed handshake (ruling of lane
            // tempdir-0700, 2026-12-19).
            self.shared.hub.set(HubState::Restarting);
            self.shared.set_pool(None);
            self.shared.set_files(None);
            self.shared.set_data(None);
            self.shared.set_rust(RustRoutes::default());
            self.close_auth().await;
            self.hooks_after_batch();
            // The stop runs in a task of its own: when the stop of the session cancels this turn, the stop goes on and
            // the end of the loop waits for it, with the lock held (ruling 2 after Task 29).
            let stopping = OnItsThread {
                handle: Some(ferrobase_log::spawn(self.stop_backend(running, Stop::Restart))),
                threads: self.threads.clone(),
                lock: self.lock.clone(),
                kind: BackendThread::Stop,
            };
            #[cfg(feature = "test-support")]
            self.hooks.stops.send_modify(|stops| *stops += 1);
            let stopped = match stopping.join().await {
                Some(Ok(stopped)) => stopped,
                Some(Err(_)) | None => Err(StopError::Panicked),
            };
            if let Err(stop) = stopped {
                let message = format!("the backend did not stop: {stop}");
                self.stop_failed = Some(message.clone());
                self.backend_failed_with(message);
                return false;
            }
        }
        let failure = match self.start_with(new.clone()).await {
            Ok(backend) => {
                // Compared with the last backend that ran, also when none runs now (after a failure of step 6).
                let schema_changed = backend.schema_version != self.last_version;
                let schema_version = backend.schema_version.clone();
                if let Err(message) = self.run_backend(new, backend).await {
                    self.backend_failed_with(message);
                    return false;
                }
                self.clear_backend_error();
                self.backend_event = Some(Event::Backend { state: BackendState::Restarted, schema_version, message: None });
                return schema_changed;
            }
            Err(failure) => failure,
        };
        match failure {
            // Step 5: the database is as it was; the last backend starts again (when this fails too, the slot stays
            // `None`).
            StartFailure::Unchanged(error) => {
                let message = format!("{error:#}");
                match self.start_with(self.inputs.clone()).await {
                    Ok(backend) => match self.run_backend(self.inputs.clone(), backend).await {
                        Ok(()) => self.backend_failed_with(message),
                        Err(again) => self.backend_failed_with(format!("{message}; the last backend did not start again: {again}")),
                    },
                    // The slot stays `None` (no backend runs); the message has both errors (review of Task 24).
                    Err(again) => {
                        // A database that opened and did not stop, or a start that panicked, must not open again in the
                        // process.
                        let not_stopped = matches!(again, StartFailure::NotStopped(..) | StartFailure::Panicked(..));
                        let both = format!("{message}; the last backend did not start again: {:#}", again.into_error());
                        if not_stopped {
                            self.stop_failed = Some(both.clone());
                        }
                        self.backend_failed_with(both);
                    }
                }
            }
            // A database that opened did not stop: it must not open again in the process.
            StartFailure::NotStopped(failure, stop) => {
                let message = format!("{:#}", failure.into_error().context(stop.to_string()));
                self.stop_failed = Some(message.clone());
                self.backend_failed_with(message);
            }
            // A start that panicked can leave its database open (ruling, Task 26): the same rule as a stop that failed.
            StartFailure::Panicked(error) => {
                let message = format!("{error:#}");
                self.stop_failed = Some(message.clone());
                self.backend_failed_with(message);
            }
            // Step 6: the migrations were committed, and no backend can start. The next Server batch runs the
            // procedure again with no running backend.
            StartFailure::Shape(text) => self.backend_failed_with(text),
            StartFailure::After(error) => self.backend_failed_with(format!("{error:#}")),
        }
        false
    }

    /// `start_backend` with `inputs` on a blocking thread; a blocking task that did not end (a panic) is `Panicked`, with
    /// the text of the panic.
    fn start_with(&self, inputs: Arc<BackendInputs>) -> impl Future<Output = Result<Backend, StartFailure>> + Send + 'static {
        // The future holds no borrow of the session: the loop's future must be `Send`, and the session is not `Sync`.
        spawn_start(inputs, &self.data, &self.auth, &self.settings, &self.work, &self.threads, &self.lock, &self.counts)
    }

    /// Puts `backend` (started with `inputs`) into the slot of the router, with its `/api/` routes and its control socket
    /// (part 1c). A control socket that does not start is a warning: the CLI then works on a stopped server only.
    ///
    /// The Rust packages start first: when one that is active does not start, the backend stops in order, the slot stays
    /// `None`, and the text of the failure is the error.
    async fn run_backend(&mut self, inputs: Arc<BackendInputs>, mut backend: Backend) -> Result<(), String> {
        let limits = self.settings.server_code.listeners.clone();
        if let Err(error) = start_rust(&inputs, &mut backend, &self.package_layers, &self.listeners, &limits).await {
            let message = format!("{error:#}");
            if let Err(stop) = backend.stop_until(Stop::Restart, self.limit()).await {
                let message = format!("{message}; the backend did not stop: {stop}");
                self.stop_failed = Some(message.clone());
                return Err(message);
            }
            return Err(message);
        }
        self.shared.hub.set(HubState::Running(backend.hub.clone()));
        self.shared.set_pool(Some(backend.pool.clone()));
        self.shared.set_files(Some(backend.files.clone()));
        self.shared.set_data(Some(&backend));
        self.shared.set_rust(backend.rust.as_ref().map_or_default(|running| running.routes.clone()));
        // Each good load of the backend reads the help topics and the settings again (ruling 36).
        self.shared.set_help_values(Arc::new(crate::help_values::help_values_for(&inputs.app, &inputs.package_config).await));
        self.trim = Some(begin_trim(&self.threads, &backend.files));
        *self.shared.api.write().await = Some(api_router(&backend, &self.shared.plain_http));
        self.shared.callers.set(Some(&backend.auth));
        let control = match seed_setup(&inputs, &self.package_layers, &self.settings.server_code, &self.counts) {
            Ok(setup) => start_backend_control(&backend, &self.data, setup).await,
            Err(error) => Err(error),
        };
        match control {
            Ok(control) => self.control = Some(control),
            Err(error) => tracing::warn!(error = %format!("{error:#}"), "the control socket of the new backend did not start"),
        }
        self.inputs = inputs;
        self.last_version.clone_from(&backend.schema_version);
        self.running_database.set(Some(&backend.database));
        self.backend = Some(backend);
        Ok(())
    }

    /// Takes the `/api/` routes of the running backend out of the router (503 from now on) and stops its control socket,
    /// before the backend stops (part 1c).
    async fn close_auth(&mut self) {
        if let Some(trim) = self.trim.take() {
            trim.end().await;
        }
        *self.shared.api.write().await = None;
        self.shared.callers.set(None);
        if let Some(control) = self.control.take() {
            control.stop().await;
        }
    }

    /// Stops `backend` for the reason `stop`, with the limit [`STOP_LIMIT`] (a test fires it through
    /// `BackendHooks::fire_stop_limit`).
    fn stop_backend(&self, backend: Backend, stop: Stop) -> impl Future<Output = Result<(), StopError>> + Send + 'static {
        backend.stop_with_cut(stop, self.limit(), self.stop_limit.listener_cut())
    }

    /// The end of [`STOP_LIMIT`] from now, or the test hook `BackendHooks::fire_stop_limit`. The future holds no
    /// borrow of the session (see `start_with`).
    fn limit(&self) -> impl Future<Output = ()> + Send + 'static {
        self.stop_limit.start()
    }

    /// `backend failed` with `message`: the event, an `error` of the kind `backend` to each page and in `ready`.
    fn backend_failed_with(&mut self, message: String) {
        let message = self.printable_message(&message);
        tracing::error!("error: the backend: {message}");
        let schema_version = self.backend.as_ref().map_or_default(|backend| backend.schema_version.clone());
        self.show_backend_error(ErrorKind::Backend, "backend_failed", &message);
        self.backend_event = Some(Event::Backend { state: BackendState::Failed, schema_version, message: Some(message) });
    }

    /// `backend pending` with `text` (the differences and the command): the event, an `error` of the kind `schema`.
    fn backend_pending(&mut self, text: String) {
        let message = self.printable_message(&text);
        tracing::warn!("the schemas have a change with no migration file: {message}");
        let schema_version = self.backend.as_ref().map_or_default(|backend| backend.schema_version.clone());
        self.show_backend_error(ErrorKind::Schema, "schema_pending", &message);
        self.backend_event = Some(Event::Backend { state: BackendState::Pending, schema_version, message: Some(message) });
    }

    /// Sends the error of the kind `kind` to each page, and keeps it for the `ready` of a page that connects later.
    fn show_backend_error(&mut self, kind: ErrorKind, code: &str, message: &str) {
        let body = ErrorBody { kind, errors: page_errors(&self.app, &[Diagnostic::new(code, message)]) };
        if let Some(shown) = self.backend_error.take()
            && shown.kind != kind
        {
            // The overlay of the old kind goes: one error of the backend shows at a time.
            for client in self.shared.clients.ids() {
                self.shared.clients.send(&client, ServerFrame::Clear { kind: shown.kind });
            }
        }
        for client in self.shared.clients.ids() {
            self.shared.clients.send(&client, ServerFrame::Error(body.clone()));
        }
        self.backend_error = Some(body);
        self.publish();
    }

    /// Clears the error of the backend procedure that the pages show, when one shows.
    fn clear_backend_error(&mut self) {
        if let Some(shown) = self.backend_error.take() {
            for client in self.shared.clients.ids() {
                self.shared.clients.send(&client, ServerFrame::Clear { kind: shown.kind });
            }
            self.publish();
        }
    }

    /// `text` with no absolute path of the machine: the app directory is left out (a file is named relative to it),
    /// and the data directory is `<data>`. Control characters are escaped.
    fn printable_message(&self, text: &str) -> String {
        let mut text = text.to_string();
        // The data directory first: it can be inside the app.
        let data = self.data.canonicalize().unwrap_or_else(|_| self.data.clone());
        for path in [data, self.data.clone()] {
            text = text.replace(path.to_string_lossy().as_ref(), "<data>");
        }
        let app = self.app.to_string_lossy().into_owned();
        text = text.replace(&format!("{app}/"), "").replace(&app, ".");
        printable_lines(&text)
    }

    /// Steps 2 to 5: the web task, `public/` and the styles step. The task, and whether the stylesheet changed.
    async fn work(&mut self, classified: &[(FileChange, Classes)], classes: Classes) -> Result<(Option<Task>, bool), Vec<Diagnostic>> {
        let mut full = false;
        let task = if classes.config {
            full = true;
            Some(self.new_engine().await?)
        } else {
            let Some(web) = &self.web else {
                return Err(self.start_errors.clone());
            };
            if classes.routes {
                full = true;
                Some(web.full_build().await.map_err(|error| error.diagnostics())?)
            } else {
                // As Metro's dev server, which builds only the files of its graph, the engine gets a path only when it
                // is a module of the engine, or a path that a failed import of app code would have read (plan nb-g40,
                // R1, `missing::pick`). The engine scans each other path as an entry: a file that no module uses would
                // fail the build ("Cannot resolve entry module", a syntax error of a Markdown file) or join the web
                // build, which production never does. A file of a native platform is never a web module
                // (`DevWeb::native_only`, R9). A file of a package that comes from outside the app goes under the id
                // that the engine has (its path through the link or its real path).
                let modules = web.module_files();
                let missing = web.missing();
                let links = self.layout.link_map();
                let candidates: Vec<FileChange> = classified.iter().filter(|(_, c)| c.web).map(|(change, _)| change.clone()).collect();
                let mut picked = missing::pick(&candidates, &modules, &|_: &Path| false, &missing, &links, CaseRule::default());
                let (kept, native): (Vec<FileChange>, Vec<FileChange>) =
                    picked.kept.into_iter().partition(|change| modules.contains(&change.path) || !DevWeb::native_only(&change.path));
                picked.kept = kept;
                picked.dropped.extend(native);
                // A dropped `Create`, `Delete` or `package.json` change can change a resolution: the engine clears its
                // resolver cache before its next task (R10).
                if picked.drops_a_resolution() {
                    web.note_dropped();
                }
                if picked.kept.is_empty() { None } else { Some(web.change(&picked.kept).await) }
            }
        };
        let mut css_files_changed = false;
        let mut built = None;
        if let Some(task) = &task {
            match &task.build {
                Ok(output) => {
                    css_files_changed = output.css_files != self.css_files;
                    built = Some(output.clone());
                }
                Err(errors) => return Err(errors.clone()),
            }
        }
        // The site and the CSS file list get the new output only when `public/` and the styles step succeed too: a
        // failed batch keeps the files of the last good batch, and the next batch runs the styles step again (review
        // of Task 23).
        let previous_css = match &built {
            Some(output) => std::mem::replace(&mut self.css_files, output.css_files.clone()),
            None => self.css_files.clone(),
        };
        let rest = async {
            if classes.public {
                self.read_public()?;
            }
            if classes.style || css_files_changed || full {
                return self.run_styles().await;
            }
            Ok(false)
        }
        .await;
        match rest {
            Ok(css_changed) => {
                if built.is_some() {
                    self.output = built;
                }
                Ok((task, css_changed))
            }
            Err(errors) => {
                self.css_files = previous_css;
                Err(errors)
            }
        }
    }

    /// Steps 7 and 8: a good batch.
    async fn good(
        &mut self,
        changed: Vec<String>,
        classes: Classes,
        task: Option<&Task>,
        css_changed: bool,
        schema_changed: bool,
        started: Instant,
    ) {
        let was_error = self.error.take().is_some();
        let facts = Facts {
            failed: false,
            reload_class: classes.config || classes.routes || classes.public,
            schema_changed,
            fast_refresh: self.web.as_ref().is_some_and(DevWeb::fast_refresh),
            css_changed,
        };
        let page_change = task.map_or(PageChange::None, |task| task.page_change.clone());
        let ids = self.shared.clients.ids_of(ClientPlatform::Web);
        let decisions: Vec<(String, Decision, Option<&ClientUpdate>)> = ids
            .into_iter()
            .map(|client| {
                let update = task.and_then(|task| task.updates.iter().find(|update| update.client() == client));
                let decision = match update {
                    Some(update) => decide(facts, page_update(update)),
                    None if page_change == PageChange::Code && !facts.reload_class => Decision::Reload(JOINED_DURING_A_BUILD),
                    None => decide(facts, PageUpdate::Noop),
                };
                // A page whose route did not open reloads after a good build. Its reload is part of the action, so
                // that it carries a new build number (review of Task 23).
                let decision = if self.lazy_failed.contains_key(&client) && !matches!(decision, Decision::Reload(_)) {
                    Decision::Reload(ROUTE_FAILED)
                } else {
                    decision
                };
                (client, decision, update)
            })
            .collect();
        let action = if decisions.is_empty() {
            let page = match page_change {
                PageChange::Code => PageUpdate::Patch,
                PageChange::Reload(_) => PageUpdate::FullReload,
                PageChange::None => PageUpdate::Noop,
            };
            decide(facts, page).action().unwrap_or(Action::None)
        } else {
            decisions.iter().filter_map(|(_, decision, _)| decision.action()).max().unwrap_or(Action::None)
        };
        let bumped = action != Action::None;
        if bumped {
            self.build += 1;
        }
        // Each open page whose route did not open gets its reload now; the error of its route is gone before `ready`
        // of a later socket can carry it.
        let route_failed: BTreeSet<String> =
            decisions.iter().filter(|(client, ..)| self.lazy_failed.remove(client).is_some()).map(|(client, ..)| client.clone()).collect();
        self.drop_away_pages(task, bumped).await;
        self.publish();
        let engine = self.web_engine;
        if let Some(task) = task {
            let mut site = write_site(&self.shared.site);
            for update in &task.updates {
                if let ClientUpdate::Patch { patch, .. } = update {
                    site.add_patch(ClientPlatform::Web, &patch.file, &patch.code, patch.map_file.as_deref().zip(patch.map.as_deref()));
                }
            }
        }
        let href = read_site(&self.shared.site).stylesheet().map(str::to_string);
        for (client, decision, update) in &decisions {
            let mut frames = Vec::new();
            if was_error {
                frames.push(ServerFrame::Clear { kind: ErrorKind::Build });
            }
            if route_failed.contains(client) && !was_error {
                // The page shows the error of its route.
                frames.push(ServerFrame::Clear { kind: ErrorKind::Build });
            }
            match *decision {
                Decision::Reload(reason) => frames.push(ServerFrame::Reload { build: self.build, reason: reason.to_string() }),
                Decision::Update { js, css } => {
                    let js = match update {
                        Some(ClientUpdate::Patch { patch, .. }) if js => {
                            Some(JsUpdate { url: payload_url(engine, &patch.file), seq: patch.seq, changed_ids: patch.changed_ids.clone() })
                        }
                        _ => None,
                    };
                    let css = if css { href.clone().map(|href| CssUpdate { href }) } else { None };
                    if css.is_none() && js.is_none() {
                        // The stylesheet went (no CSS file is left): a page cannot swap to no link.
                        frames.push(ServerFrame::Reload { build: self.build, reason: "the stylesheet changed".to_string() });
                    } else {
                        frames.push(ServerFrame::Update { build: self.build, js, css });
                    }
                }
                Decision::Nothing | Decision::Error => {}
            }
            for frame in frames {
                self.shared.clients.send(client, frame);
            }
        }
        let mut warnings = task.map_or_default(|task| task.warnings.clone());
        warnings.extend(self.sheet.iter().filter(|_| css_changed).flat_map(|sheet| sheet.warnings.clone()));
        log_warnings(&warnings);
        // A build with no task of the engine (a stylesheet only) compiled nothing: the state of the engine, and no counts
        // (review 26).
        let report = task.map_or_else(
            || ReactCompilerReport { state: self.compiler_state.clone(), ..ReactCompilerReport::default() },
            |task| task.react_compiler.clone(),
        );
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.emit(Event::Built {
            platform: ClientPlatform::Web,
            build: self.build,
            changed,
            action,
            duration_ms,
            warnings,
            react_compiler: CompilerCounts::from(&report),
        });
    }

    /// After a build (spec D34, review of Task 22): the engine drops each client whose socket is closed, when the build
    /// number grew, the engine gave the client an update, or a route of the page did not open (the good build can be
    /// the fix of that route, review 26); the page reloads when it comes back.
    async fn drop_away_pages(&mut self, task: Option<&Task>, bumped: bool) {
        let away: Vec<String> = self
            .pages
            .iter()
            .filter(|(client, connected)| {
                !**connected
                    && (bumped
                        || self.lazy_failed.contains_key(client.as_str())
                        || task.is_some_and(|task| {
                            task.updates
                                .iter()
                                .any(|update| update.client() == client.as_str() && !matches!(update, ClientUpdate::Noop { .. }))
                        }))
            })
            .map(|(client, _)| client.clone())
            .collect();
        for client in away {
            self.release(&client).await;
            self.stale.insert(client);
        }
    }

    /// The engine drops the client `client`, and the site stops serving each lazy chunk that no page holds then.
    async fn release(&mut self, client: &str) {
        self.pages.remove(client);
        self.lazy_failed.remove(client);
        let Some(web) = &self.web else { return };
        let released = web.remove_client(client).await;
        let mut site = write_site(&self.shared.site);
        for file in released {
            site.remove_lazy_chunk(&file);
        }
    }

    /// Step 10: an event of a dev socket.
    async fn client_event(&mut self, event: ClientEvent) {
        match event {
            // A native client is registered with its engine by its bundle request (`DevNative::bundle_for`).
            ClientEvent::Joined { client, platform, fingerprint } if platform != ClientPlatform::Web => {
                if let Some(native) = platform.native() {
                    self.shared.native.stock.said_hello(native, &client);
                }
                self.native_client(client, platform, NativeState::Connected, fingerprint);
            }
            ClientEvent::Gone { client, platform, .. } if platform != ClientPlatform::Web => {
                self.native_client(client, platform, NativeState::Gone, None);
            }
            ClientEvent::Delivered { file, platform, .. } if platform != ClientPlatform::Web => {
                self.native_delivered(platform, file);
            }
            ClientEvent::Log { client, platform, level, message } => self.emit(Event::Log { client, platform, level, message }),
            ClientEvent::Joined { client, .. } => {
                if self.stale.remove(&client) {
                    self.shared.clients.send(&client, ServerFrame::Reload { build: self.build, reason: AWAY_DURING_A_BUILD.to_string() });
                    return;
                }
                if let Some(connected) = self.pages.get_mut(&client) {
                    *connected = true;
                    return;
                }
                if let Some(web) = &self.web {
                    web.register_client(&client).await;
                }
                self.pages.insert(client, true);
            }
            ClientEvent::Gone { client, left, .. } => {
                // A page that the browser unloaded (a reload is a new page) never comes back with its id: the engine
                // drops its state, and its chunks go when no other page holds them (final review, item 1). A page
                // restored from the back-forward cache reloads (the shell).
                if left {
                    self.release(&client).await;
                    return;
                }
                if let Some(connected) = self.pages.get_mut(&client) {
                    *connected = false;
                }
                // The error of a route that did not open stays with the page until the next good build (D34, review
                // 26): the page can connect again with its id, and `ready` then carries the error.
            }
            ClientEvent::Delivered { client, file, .. } => {
                if let Some(web) = &self.web {
                    web.delivered_by(&client, &file).await;
                }
            }
            ClientEvent::Applied { client, platform, build, result } => {
                self.emit(Event::Applied { client, platform, build, result });
            }
        }
    }

    /// A lazy request: the chunk of the route `id` for the page `client`.
    async fn lazy(&mut self, id: &str, client: &str) -> LazyAnswer {
        if !self.pages.get(client).copied().unwrap_or(false) || !self.shared.clients.ids().iter().any(|open| open == client) {
            return LazyAnswer::NotFound;
        }
        let Some(web) = &self.web else { return LazyAnswer::NotFound };
        let chunk = match web.lazy(id, client).await {
            Ok(chunk) => chunk,
            Err(LazyError::Unknown) => return LazyAnswer::NotFound,
            Err(LazyError::Failed(errors)) => {
                let errors = blocked_by_another_route(id, &web.lazy_ids(), errors);
                let body = ErrorBody { kind: ErrorKind::Build, errors: page_errors(&self.app, &errors) };
                self.shared.clients.send(client, ServerFrame::Error(body.clone()));
                self.lazy_failed.insert(client.to_string(), body);
                self.shared.clients.set_route_errors(self.lazy_failed.clone());
                // A build error for the tools too (review 26): the `error:` lines and the `failed` event. The page gets
                // the module that waits; the session's own state stays good, as the rest of the app builds.
                log_errors(&errors);
                self.emit(Event::failed(ClientPlatform::Web, Vec::new(), errors));
                return LazyAnswer::Failed;
            }
        };
        write_site(&self.shared.site).add_lazy_chunk(&chunk.file, &chunk.code, chunk.map_file.as_deref().zip(chunk.map.as_deref()));
        if self.error.is_none() {
            // The compile added the route to the build: its assets and its CSS files are in the output now.
            let css_files_changed = chunk.output.css_files != self.css_files;
            self.css_files.clone_from(&chunk.output.css_files);
            self.output = Some(chunk.output.clone());
            if css_files_changed {
                let started = Instant::now();
                let css_files = self.css_files.clone();
                let step = self.styles.run(&self.app, &css_files).await;
                match self.styles_result(step) {
                    Ok(css_changed) => self.good(Vec::new(), Classes::default(), None, css_changed, false, started).await,
                    Err(errors) => self.fail(Vec::new(), errors),
                }
            } else {
                self.publish();
            }
        }
        LazyAnswer::Code(chunk.code)
    }
}

/// The update of the engine for one page, as the table of spec 10 names it.
fn page_update(update: &ClientUpdate) -> PageUpdate {
    match update {
        ClientUpdate::Patch { .. } => PageUpdate::Patch,
        ClientUpdate::FullReload { .. } => PageUpdate::FullReload,
        ClientUpdate::Noop { .. } => PageUpdate::Noop,
    }
}

/// The errors of a failed lazy compile of the route `id`: when an error is in another route (a route that a page holds
/// and that is broken, review of Task 2), the first error says that the asked route cannot open while that file has an
/// error.
fn blocked_by_another_route(id: &str, lazy_ids: &[String], mut errors: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let route = id.strip_suffix("?rolldown-lazy=1").unwrap_or(id);
    let other = errors.iter().find_map(|error| {
        let file = error.file.as_deref()?;
        (file != route && lazy_ids.iter().any(|known| known.strip_suffix("?rolldown-lazy=1") == Some(file))).then(|| file.to_string())
    });
    if let Some(file) = other {
        let mut first = Diagnostic::new(
            "route_blocked",
            format!("The route {route} cannot open while {file} has an error: {file} is another route, which a page holds"),
        );
        first.file = Some(file);
        errors.insert(0, first);
    }
    errors
}

/// The state of the hub of `/ws`.
#[derive(Clone)]
enum HubState {
    /// The hub of the backend that runs.
    Running(Arc<Hub>),
    /// A restart runs: its old backend stopped or stops, and its new one did not start yet.
    Restarting,
    /// No backend runs, and none starts (a failed start or the final stop).
    Down,
}

/// The slot of the hub of `/ws`, which the backend procedure changes.
struct HubSlot {
    state: tokio::sync::watch::Sender<HubState>,
    /// The bound of the wait of an upgrade during a restart.
    limit: Limit,
    /// The number of upgrades that waited for a restart (a test hook).
    #[cfg(feature = "test-support")]
    waited: tokio::sync::watch::Sender<u64>,
}

impl HubSlot {
    fn new(state: HubState, limit: Limit) -> HubSlot {
        HubSlot {
            state: tokio::sync::watch::Sender::new(state),
            limit,
            #[cfg(feature = "test-support")]
            waited: tokio::sync::watch::Sender::new(0),
        }
    }

    fn set(&self, state: HubState) {
        self.state.send_replace(state);
    }

    /// The end of a restart: a slot that no new backend filled is `Down`.
    fn settle(&self) {
        self.state.send_if_modified(|state| {
            let restarting = matches!(state, HubState::Restarting);
            if restarting {
                *state = HubState::Down;
            }
            restarting
        });
    }

    /// The hub for an upgrade: the running one; during a restart the one that the restart starts, waited for at most
    /// for the limit of a stop. `None`: no backend runs, the restart started none, or the bound ended the wait.
    async fn hub(&self) -> Option<Arc<Hub>> {
        let mut state = self.state.subscribe();
        let current = state.borrow_and_update().clone();
        match current {
            HubState::Running(hub) => return Some(hub),
            HubState::Down => return None,
            HubState::Restarting => {}
        }
        let bound = self.limit.start();
        #[cfg(feature = "test-support")]
        self.waited.send_modify(|waited| *waited += 1);
        let settled = async move {
            // The sender lives as long as the slot, which this request holds.
            let settled = state.wait_for(|state| !matches!(state, HubState::Restarting)).await.ok()?.clone();
            match settled {
                HubState::Running(hub) => Some(hub),
                HubState::Restarting | HubState::Down => None,
            }
        };
        tokio::select! {
            hub = settled => hub,
            () = bound => None,
        }
    }
}

/// `/ws`: the sync socket of the backend that runs; 503 while none runs. The address of the client is computed one time
/// here, with the rule of the routes (`callers`); a request with no peer address (no `ConnectInfo`) gives `None`.
async fn sync_socket(hub: &HubSlot, callers: &DevCallers, request: Request) -> Response {
    let client = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| routes_http::request_client(callers, request.headers(), peer.ip()));
    match hub.hub().await {
        Some(hub) => upgrade_on(hub, client, request).await,
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// `GET /__ferrobase/dev/client.js`: the shell.
async fn shell() -> Response {
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        DEV_SHELL,
    )
        .into_response()
}

/// `GET /__ferrobase/dev/ca.pem`: the certificate of the development CA (never its key) with `--tls`, else 404. A
/// phone installs it by hand from this URL (spec 14 of 5e).
fn ca_certificate(ca_pem: Option<&str>) -> Response {
    match ca_pem {
        Some(pem) => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("application/x-pem-file")),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
            pem.to_string(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `GET /__ferrobase/dev/tls-port`: `{"port":<n>}` with `--tls`, else 404. A debug app reads the port from the dev server
/// of its bundle, so a server with `--tls-port 0` needs no port fixed in the bundle.
fn tls_port_answer(tls_port: Option<u16>) -> Response {
    match tls_port {
        Some(port) => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("application/json")),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
            serde_json::json!({ "port": port }).to_string(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The answer of the lazy path for a route that did not compile (Task 26). The page has the `error` frame (the overlay
/// covers it) and reloads after the fix. A failed status or a module that throws would give console errors (the failed
/// load, and the router's "Error loading route"), and a page could reload before the frame came; so the import waits for
/// ever, and the router shows no error of its own.
const FAILED_ROUTE: &str = "// ferrobase dev: this route did not compile. The overlay of the page has the errors; the page loads again after the fix.\nawait new Promise(() => {})\n";

/// `GET /__ferrobase/dev/lazy`: 400 for a client id that is no UUID. A client id with no page waits for its `hello`
/// ([`Clients::wait_for_page`]), here and not in the loop, so a request that waits holds up no turn and takes no place in
/// the lazy queue: at most 5 s, at most 8 requests of one id and 64 in all; a refused `hello`, the limit or no place
/// gives 404, the end of the session 503. Then the loop's answer (the loop checks the page again).
async fn lazy_chunk(clients: &Clients, lazy: &mpsc::Sender<LazyRequest>, query: LazyQuery) -> Response {
    if !is_client_id(&query.client) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match clients.wait_for_page(&query.client).await {
        PageWait::Joined => {}
        PageWait::Refused | PageWait::Limit | PageWait::Full => return StatusCode::NOT_FOUND.into_response(),
        PageWait::Closed => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
    let (answer, answered) = oneshot::channel();
    // A full queue makes the request wait for a place; a connection that closes meanwhile drops this future.
    if lazy.send(LazyRequest { id: query.id, client: query.client, answer }).await.is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let module = |code: String| {
        (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8")),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
            code,
        )
            .into_response()
    };
    match answered.await {
        Ok(LazyAnswer::Code(code)) => module(code),
        Ok(LazyAnswer::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Ok(LazyAnswer::Failed) => module(FAILED_ROUTE.to_string()),
        // The loop ended.
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[cfg(test)]
mod client_dirs_tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use ferrobase_build::{ClientPackage, ClientSettings, ClientSlotEntry};

    use super::*;

    /// The package `shelf` with the settings screen `settings/general` and the slot entries `slots/one` and `slots/two`.
    fn shelf() -> ClientPackage {
        let entry = |module: &str| ClientSlotEntry { slot: "shelf.cards".into(), module: module.into(), order: 0 };
        ClientPackage {
            name: "shelf".into(),
            version: "1.0.0".into(),
            dir: PathBuf::from("/w/app/packages/shelf"),
            companion: None,
            companion_missing: None,
            routes: None,
            public_routes: None,
            nav: None,
            settings: vec![ClientSettings { id: "general".into(), label: "General".into(), component: "settings/general".into() }],
            help: None,
            native_modules: Vec::new(),
            schema: None,
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            absent_optional_peers: Vec::new(),
            slot_types: BTreeMap::from([("cards".to_string(), "slots/types#Card".to_string())]),
            slots: vec![entry("slots/one"), entry("./slots/two")],
            help_tokens: BTreeMap::new(),
            config_bools: Vec::new(),
        }
    }

    /// G32, spec 14.5: a slot entry file that comes or goes is a Routes change (a full build resolves the lazy import
    /// again), as a settings screen is; an edit of it is a web change (Fast Refresh).
    #[test]
    fn a_slot_entry_that_comes_or_goes_is_a_routes_change() {
        let layout = Layout {
            app: PathBuf::from("/w/app"),
            client: client_dirs_of(&vec![shelf()], &ferrobase_build::PackageImports::default()),
            scan_dirs: [PathBuf::from("/w/app/packages")].into(),
            ..Layout::default()
        };
        let rows: &[(&str, ChangeKind, Classes)] = &[
            ("slots/one.tsx", ChangeKind::Create, Classes { routes: true, web: true, style: true, ..Classes::default() }),
            ("slots/two.web.tsx", ChangeKind::Create, Classes { routes: true, web: true, style: true, ..Classes::default() }),
            ("slots/one.tsx", ChangeKind::Delete, Classes { routes: true, web: true, style: true, ..Classes::default() }),
            ("slots/one.tsx", ChangeKind::Update, Classes { web: true, style: true, ..Classes::default() }),
            ("slots/other.tsx", ChangeKind::Create, Classes { web: true, style: true, ..Classes::default() }),
            ("settings/general.tsx", ChangeKind::Create, Classes { routes: true, web: true, style: true, ..Classes::default() }),
        ];
        let wrong: Vec<String> = rows
            .iter()
            .filter_map(|(file, kind, expected)| {
                let path = PathBuf::from("/w/app/packages/shelf").join(file);
                let got = classify(&layout, &FileChange { path, kind: *kind });
                (got != *expected).then(|| format!("{file} {kind:?}: {got:?}, expected {expected:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
