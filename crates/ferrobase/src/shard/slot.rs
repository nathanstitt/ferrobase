//! One org of a shard: its slot in the table of the shard and the open app that it holds (plan 9-1, Tasks 5 and 6).
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use std::time::Duration;

use ferrobase_data::read_only::PastLimit;
use ferrobase_js::EngineCounts;
use ferrobase_sync::time::Timer;
use tower::ServiceExt as _;

use super::{
    KeptTally, OrgName, ShardCode, ShardError,
    protocol::{ErrorAnswer, ErrorBody, OrgReport, OrgState},
};
use crate::{Instance, ReadOnlyHandle, StopError};

/// The place of an org in the table of a shard.
pub enum OrgSlot {
    /// The org serves.
    Open(Arc<OrgApp>),
    /// The close of the org runs (Task 6): new requests get 503.
    Closing(Arc<OrgApp>),
}

impl OrgSlot {
    /// The app of the slot.
    #[must_use]
    pub fn app(&self) -> &Arc<OrgApp> {
        match self {
            OrgSlot::Open(app) | OrgSlot::Closing(app) => app,
        }
    }

    /// The state of the slot.
    #[must_use]
    pub fn state(&self) -> OrgState {
        match self {
            OrgSlot::Open(_) => OrgState::Open,
            OrgSlot::Closing(_) => OrgState::Closing,
        }
    }
}

/// The counters of one org (ruling 21). The HTTP socket (Task 7) and the listener socket (Task 8) add to them. The open
/// sync sockets are not a counter here: the report reads them from the hub of the org.
#[derive(Debug, Default)]
pub struct OrgCounters {
    /// The HTTP requests that ended: each answer of the org on the HTTP socket that is not the upgrade of a WebSocket,
    /// and not the refusal 503 `closing` of a closing org (that refusal moves no counter).
    pub requests: AtomicU64,
    /// The time of those requests, in nanoseconds, up to the head of each answer: the body of a stream does not count.
    pub request_nanos: AtomicU64,
    /// The open listener connections.
    pub listener_conns: AtomicU64,
    /// The clock time of the last request, frame or listener byte, in ms since the Unix epoch.
    pub last_activity_ms: AtomicU64,
}

/// The HTTP requests of an org in flight, and its closing mark, under one lock: a request that starts after the mark is
/// refused, so the drain of the close waits only for requests that started before it (ruling 13).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Flight {
    pub(super) closing: bool,
    pub(super) in_flight: usize,
}

/// One HTTP request in flight: its drop ends it.
struct InFlight<'a>(&'a tokio::sync::watch::Sender<Flight>);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|flight| flight.in_flight = flight.in_flight.saturating_sub(1));
    }
}

/// The answer of [`OrgApp::serve_admitted`].
pub(super) enum Served {
    /// The router of the org gave the answer.
    Admitted(axum::response::Response),
    /// The org closes: the answer 503 `closing`, which the router did not see.
    Refused(axum::response::Response),
}

/// The result of the close of an org, which each caller of the close awaits: the text of the error of a stop that did
/// not end in order.
pub(super) type CloseResult = Result<(), String>;

/// The close of an org that runs, which each caller awaits.
pub(super) type CloseTask = futures_util::future::Shared<futures_util::future::BoxFuture<'static, CloseResult>>;

/// The path of the test route that a test holds in flight ([`OrgApp::serve`], feature `test-support`).
#[cfg(feature = "test-support")]
pub const HOLD_PATH_FOR_TESTS: &str = "/_test/shard/hold";

/// One open org: its instance, its router, its engine counts, its counters, its requests in flight, its read-only mode
/// and its close. The log of the org (its `OrgDispatch`) is a part of the instance, which ends it after its log stops.
pub struct OrgApp {
    name: OrgName,
    /// The data directory, canonical.
    data: PathBuf,
    /// The instance until its close takes it.
    instance: Mutex<Option<Instance>>,
    router: axum::Router,
    /// The listeners of the started Rust packages of the org, by full name (ruling 19). A send fails after the close
    /// stopped the listener.
    doors: crate::rust_runtime::ListenerDoors,
    /// The `org` span of the instance.
    span: tracing::Span,
    /// The read-only mode of the instance; it stays after the close takes the instance.
    read_only: ReadOnlyHandle,
    /// The sequence number of the last commit while the mode is on (the answer of the enter). The lock makes the enters
    /// and the leaves of the org one at a time, and holds the mode during a snapshot.
    mode: tokio::sync::Mutex<Option<u64>>,
    /// The kept runtimes of the org and their part in the total of the shard.
    tally: Arc<KeptTally>,
    counters: OrgCounters,
    flight: tokio::sync::watch::Sender<Flight>,
    /// The memory that the open counts, in MiB.
    need_mb: u64,
    /// The tasks that watch the org (its kept runtimes, the end of its writer); the close ends them.
    watchers: Mutex<Vec<tokio::task::AbortHandle>>,
    /// The close of the org, after its start.
    close: Mutex<Option<CloseTask>>,
    /// True from the mark of the close: a snapshot copy that runs stops at its next step (the Task 6 ruling M4).
    cancel_copies: Arc<AtomicBool>,
    /// The same mark, for a wait (the seam `ShardSeams::hold_snapshots`).
    copies_cancelled: tokio::sync::watch::Sender<bool>,
    /// The requests of [`HOLD_PATH_FOR_TESTS`] that wait, and their release.
    #[cfg(feature = "test-support")]
    held: tokio::sync::watch::Sender<usize>,
    #[cfg(feature = "test-support")]
    release: tokio::sync::Semaphore,
}

impl OrgApp {
    /// The app of the open `instance` of `name` on the data directory `data` (canonical); `opened_ms` is the clock time of
    /// the open.
    pub(super) fn new(name: OrgName, data: PathBuf, instance: Instance, tally: Arc<KeptTally>, need_mb: u64, opened_ms: u64) -> OrgApp {
        let counters = OrgCounters { last_activity_ms: AtomicU64::new(opened_ms), ..OrgCounters::default() };
        OrgApp {
            name,
            data,
            router: instance.router(),
            doors: instance.listener_doors(),
            span: instance.span(),
            read_only: instance.read_only_handle(),
            instance: Mutex::new(Some(instance)),
            mode: tokio::sync::Mutex::new(None),
            tally,
            counters,
            flight: tokio::sync::watch::Sender::new(Flight::default()),
            need_mb,
            watchers: Mutex::new(Vec::new()),
            close: Mutex::new(None),
            cancel_copies: Arc::new(AtomicBool::new(false)),
            copies_cancelled: tokio::sync::watch::Sender::new(false),
            #[cfg(feature = "test-support")]
            held: tokio::sync::watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            release: tokio::sync::Semaphore::new(0),
        }
    }

    /// The name of the org.
    #[must_use]
    pub fn name(&self) -> &OrgName {
        &self.name
    }

    /// The `org` span of the org: the work of a listener connection of the org runs in it.
    #[must_use]
    pub fn span(&self) -> tracing::Span {
        self.span.clone()
    }

    /// The source of the listener `full` (`<package>.<name>`) of the org, when a started package of the org serves it.
    pub(super) fn door(&self, full: &str) -> Option<crate::rust_runtime::ListenerDoor> {
        self.doors.get(full).cloned()
    }

    /// The data directory of the org, canonical.
    #[must_use]
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// The full app router of the org. A request through it is not counted in flight: the HTTP socket uses
    /// [`OrgApp::serve`].
    pub fn router(&self) -> axum::Router {
        self.router.clone()
    }

    /// Serves one HTTP request of the org (ruling 13): after the close started, the answer is 503 with `Retry-After: 1`
    /// and the code `closing`. Else the request goes to the router of the org, and it counts in flight until the router
    /// gives the head of its answer: the body of a stream and a WebSocket after its upgrade do not count. The caller
    /// gives the `ConnectInfo` of the request.
    pub async fn serve(&self, request: axum::extract::Request) -> axum::response::Response {
        match self.serve_admitted(request).await {
            Served::Admitted(response) | Served::Refused(response) => response,
        }
    }

    /// [`OrgApp::serve`], with the refusal of a closing org apart: [`Served::Refused`] is the answer 503 `closing`,
    /// which is no request of the org for its counters (ruling 21).
    pub(super) async fn serve_admitted(&self, request: axum::extract::Request) -> Served {
        let Some(_in_flight) = self.begin_request() else { return Served::Refused(self.closing_answer()) };
        Served::Admitted(self.serve_in_flight(request).await)
    }

    /// The request in the router of the org, while it counts in flight.
    async fn serve_in_flight(&self, request: axum::extract::Request) -> axum::response::Response {
        #[cfg(feature = "test-support")]
        if request.uri().path() == HOLD_PATH_FOR_TESTS {
            return self.hold_for_tests().await;
        }
        match self.router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }

    /// Counts a request in flight, or `None` after the mark of the close.
    fn begin_request(&self) -> Option<InFlight<'_>> {
        let mut began = false;
        self.flight.send_if_modified(|flight| {
            began = !flight.closing;
            if began {
                flight.in_flight += 1;
            }
            began
        });
        // `then`, not `then_some`: an `InFlight` made for a refused request would end a request of another caller at its
        // drop.
        began.then(|| InFlight(&self.flight))
    }

    /// The answer of a request after the mark of the close: 503, `Retry-After: 1`, the code `closing`.
    fn closing_answer(&self) -> axum::response::Response {
        use axum::response::IntoResponse as _;
        let body = ErrorAnswer {
            error: ErrorBody {
                code: ShardCode::Closing.as_str().to_string(),
                message: format!("the org {} closes; send the request again", self.name),
            },
        };
        (axum::http::StatusCode::SERVICE_UNAVAILABLE, [(axum::http::header::RETRY_AFTER, "1")], axum::Json(body)).into_response()
    }

    /// A request of [`HOLD_PATH_FOR_TESTS`]: it counts as held, and answers 200 at its release.
    #[cfg(feature = "test-support")]
    async fn hold_for_tests(&self) -> axum::response::Response {
        use axum::response::IntoResponse as _;
        self.held.send_modify(|held| *held += 1);
        if let Ok(permit) = self.release.acquire().await {
            permit.forget();
        }
        axum::http::StatusCode::OK.into_response()
    }

    /// Resolves when `count` requests of [`HOLD_PATH_FOR_TESTS`] have come (released ones too).
    #[cfg(feature = "test-support")]
    pub async fn held_requests_for_tests(&self, count: usize) {
        let mut held = self.held.subscribe();
        // The sender lives as long as `self`.
        let _ = held.wait_for(|held| *held >= count).await;
    }

    /// Lets one held request of [`HOLD_PATH_FOR_TESTS`] answer.
    #[cfg(feature = "test-support")]
    pub fn release_request_for_tests(&self) {
        self.release.add_permits(1);
    }

    /// Makes the writer of the instance panic (`Instance::kill_writer_for_tests`). Does nothing after the close.
    #[cfg(feature = "test-support")]
    pub fn kill_writer_for_tests(&self) {
        if let Some(instance) = self.instance.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            instance.kill_writer_for_tests();
        }
    }

    /// The counters of the org.
    #[must_use]
    pub fn counters(&self) -> &OrgCounters {
        &self.counters
    }

    /// The open sync sockets of the org (ruling 21), from its hub; 0 after the close.
    #[must_use]
    pub fn open_sockets(&self) -> u64 {
        let instance = self.instance.lock().unwrap_or_else(PoisonError::into_inner);
        instance.as_ref().map_or(0, |instance| u64::try_from(instance.open_sockets()).unwrap_or(u64::MAX))
    }

    /// Sets `lastActivityMs` to the clock time now: a request, or a frame of a sync socket of the org (ruling 21). The
    /// value never goes back.
    pub(super) fn note_activity(&self) {
        self.counters.last_activity_ms.fetch_max(super::now_ms(), Ordering::SeqCst);
    }

    /// Counts one HTTP request of the org that ended, which took `elapsed` up to the head of its answer (ruling 21).
    pub(super) fn note_request(&self, elapsed: Duration) {
        self.counters.requests.fetch_add(1, Ordering::SeqCst);
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        // Not `fetch_add`, which wraps: the total stops at `u64::MAX`.
        let _ = self.counters.request_nanos.try_update(Ordering::SeqCst, Ordering::SeqCst, |total| Some(total.saturating_add(nanos)));
    }

    /// The throttle of the auth service of the org (`Instance::throttle_for_tests`); `None` after the close.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn throttle_for_tests(&self) -> Option<Arc<ferrobase_auth::throttle::Throttle>> {
        self.instance.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(Instance::throttle_for_tests)
    }

    /// The runtimes that the engine of the org kept aside.
    #[must_use]
    pub fn kept(&self) -> usize {
        self.tally.counts.kept()
    }

    /// The engine counts of the org.
    #[must_use]
    pub fn engine_counts(&self) -> &Arc<EngineCounts> {
        &self.tally.counts
    }

    /// The memory that the open of the org counts, in MiB.
    #[must_use]
    pub fn need_mb(&self) -> u64 {
        self.need_mb
    }

    /// The read-only mode of the org; `None` after the close.
    #[must_use]
    pub fn read_only(&self) -> Option<ferrobase_data::ReadOnly> {
        self.read_only.read_only()
    }

    /// True after the close of the org started.
    #[must_use]
    pub fn is_closing(&self) -> bool {
        self.flight.borrow().closing
    }

    /// Runs one control op of the org as `actor` (plan 9-2, ruling 42), on the dispatch of the control socket of the org
    /// (`ferrobase_auth::control::dispatch`: the ops of auth, then the extra ops of the server, such as the backup ops),
    /// in the `org` span of the org. The op counts in flight as an HTTP request does, so the drain of a close waits for it.
    /// `None` after the close of the org started: no op runs.
    pub(super) async fn control(
        &self,
        actor: &ferrobase_auth::Actor,
        request: ferrobase_auth::control::ControlRequest,
    ) -> Option<serde_json::Value> {
        use tracing::Instrument as _;
        let _in_flight = self.begin_request()?;
        let auth = self.instance.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(Instance::auth)?;
        Some(ferrobase_auth::control::dispatch(&auth, actor, request).instrument(self.span()).await)
    }

    /// The HTTP requests of the org in flight.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.flight.borrow().in_flight
    }

    /// Keeps a task that watches the org, so that the close ends it.
    pub(crate) fn add_watcher(&self, watcher: tokio::task::AbortHandle) {
        self.watchers.lock().unwrap_or_else(PoisonError::into_inner).push(watcher);
    }

    /// The report of the org in the state `state`.
    pub(crate) fn report(&self, state: OrgState) -> OrgReport {
        OrgReport {
            org: self.name.as_str().to_string(),
            state,
            requests: self.counters.requests.load(Ordering::SeqCst),
            request_nanos: self.counters.request_nanos.load(Ordering::SeqCst),
            sockets: self.open_sockets(),
            listener_conns: self.counters.listener_conns.load(Ordering::SeqCst),
            last_activity_ms: self.counters.last_activity_ms.load(Ordering::SeqCst),
            kept_runtimes: self.kept(),
            memory_mb: self.need_mb,
        }
    }

    /// Marks the org closing (step 1 of ruling 13): each request from now on gets 503.
    pub(super) fn mark_closing(&self) {
        self.flight.send_modify(|flight| flight.closing = true);
        // A snapshot copy that runs stops at its next step: the close must not wait for it (the Task 6 ruling M4).
        self.cancel_copies.store(true, Ordering::SeqCst);
        self.copies_cancelled.send_replace(true);
    }

    /// The cancel flag of the snapshot copies, and its watch.
    pub(super) fn copy_cancel(&self) -> (Arc<AtomicBool>, tokio::sync::watch::Receiver<bool>) {
        (Arc::clone(&self.cancel_copies), self.copies_cancelled.subscribe())
    }

    /// The flight of the requests of the org, to wait for their end.
    pub(super) fn flight(&self) -> tokio::sync::watch::Receiver<Flight> {
        self.flight.subscribe()
    }

    /// The close of the org that runs, or the close that `start` gives, kept so that each later caller awaits it.
    pub(super) fn close_task(&self, start: impl FnOnce() -> CloseTask) -> CloseTask {
        self.close.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(start).clone()
    }

    /// Turns the read-only mode on or off, one enter or leave of the org at a time (ruling 14). An enter waits for the
    /// writes in progress and runs the hooks of the app up to `limit` on `timer`, from the moment it holds the lock of the
    /// mode; it gives the sequence number of the last commit.
    ///
    /// # Errors
    ///
    /// `not_open` after the close started; `read_only_failed` when the writer stopped or the hooks did not end in
    /// `limit` (the mode is then as it was before).
    pub(super) async fn set_read_only(&self, on: bool, timer: &dyn Timer, limit: Duration) -> Result<Option<u64>, ShardError> {
        let mut mode = self.mode.lock().await;
        // The mark of the close comes before the close takes this lock: a leave after it would let writes pass during
        // the drain.
        if self.is_closing() {
            return Err(ShardError::new(ShardCode::NotOpen, format!("the org {} closes", self.name)));
        }
        if !on {
            self.read_only.leave();
            *mode = None;
            return Ok(None);
        }
        let seq = self.enter(&mut mode, timer.sleep(limit), PastLimit::Fail).await?;
        Ok(Some(seq))
    }

    /// The enter of the close (step 2 of ruling 13), after the mark of the close. Hooks that pass `limit` are dropped and
    /// the mode turns on all the same (the Task 6 ruling K0): the drain runs with the mode on.
    ///
    /// # Errors
    ///
    /// `read_only_failed` when the writer stopped.
    pub(super) async fn enter_for_close(&self, timer: &dyn Timer, limit: Duration) -> Result<u64, ShardError> {
        let mut mode = self.mode.lock().await;
        self.enter(&mut mode, timer.sleep(limit), PastLimit::TurnOn).await
    }

    /// The enter, with the lock of the mode held.
    async fn enter(
        &self,
        mode: &mut Option<u64>,
        limit: ferrobase_data::read_only::BoxFuture<'static, ()>,
        past_limit: PastLimit,
    ) -> Result<u64, ShardError> {
        match self.read_only.enter_within(limit, past_limit).await {
            Ok(seq) => {
                *mode = Some(seq);
                Ok(seq)
            }
            Err(error) => Err(ShardError::new(
                ShardCode::ReadOnlyFailed,
                format!("the read-only mode of the org {} cannot be turned on: {error}", self.name),
            )),
        }
    }

    /// Runs `copy` with the sequence number of the read-only mode, while the lock of the mode holds the mode on (ruling
    /// 15).
    ///
    /// # Errors
    ///
    /// `not_open` after the close started; `not_read_only` when the mode is off; the error of `copy`.
    pub(super) async fn with_read_only<T, F>(&self, copy: impl FnOnce(u64) -> F) -> Result<T, ShardError>
    where
        F: std::future::Future<Output = Result<T, ShardError>>,
    {
        let mode = self.mode.lock().await;
        if self.is_closing() {
            return Err(ShardError::new(ShardCode::NotOpen, format!("the org {} closes", self.name)));
        }
        let on = self.read_only().is_some_and(|read_only| read_only.is_on());
        let Some(seq) = mode.filter(|_| on) else {
            return Err(ShardError::new(
                ShardCode::NotReadOnly,
                format!("the org {} is not read-only: turn the mode on first ({})", self.name, super::protocol::READ_ONLY_PATH),
            ));
        };
        copy(seq).await
    }

    /// Closes the instance in order with `close_code` for its sync sockets (steps 4 to 6 of ruling 13), after it ends
    /// the tasks that watch the org. A second call does nothing. The kept runtimes of the org stay in the total of the
    /// shard.
    ///
    /// # Errors
    ///
    /// A stop that failed (`StopError`): after it the data directory must not open again in the process (ruling 10).
    pub(super) async fn stop_instance(&self, close_code: u16) -> Result<(), StopError> {
        for watcher in self.watchers.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
            watcher.abort();
        }
        let instance = self.instance.lock().unwrap_or_else(PoisonError::into_inner).take();
        let closed = match instance {
            Some(instance) => instance.close(close_code).await,
            None => Ok(()),
        };
        // A runtime that the close kept counts too: the watcher ended before the close.
        self.tally.flush();
        #[cfg(feature = "test-support")]
        if closed.is_ok() && crate::test_hooks::stop_fault(self.name.as_str()) {
            return Err(StopError::Close("the stop fault of the test (FERROBASE_TEST_STOP_FAULT)".to_string()));
        }
        closed
    }
}
