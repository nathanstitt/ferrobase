//! The open and the close of each org (plan 9-2, rulings 11, 26, 51; checklist 1-4, 8, 16, 23, 27, 33, 47, 55).
//!
//! Each org has one lock (the org lock, checklist 1): the open, the close, the park, the plan change and each change of
//! owner of its directory run under it. It nests inside the admin lock of the slug (the hooks of [`AdminHooks`] take it
//! there), and no path that holds an org lock waits for an admin lock or for the lock of another org. The route state
//! of an org and its count of requests in flight are behind a short lock of their own, which is taken under the org
//! lock for each change of the state: a close sees the count of the requests that went out, and a request that comes
//! later waits for the close (checklist 2).
//!
//! The first request of an org starts the open on its own task (checklist 3): each later request waits for that open,
//! and the open goes on when the first caller goes away. A failed open wakes each waiter with its error, and the next
//! request tries again. The open, in order:
//!
//! 1. The org must be `active`, not hidden and not purged; else it is [`GetError::Unknown`].
//! 2. The org row must name a build key; else the org is [`GetError::Unavailable`]. When the stamp of the org files and
//!    the binary is not the stamp of that build (a change of the plan, of an env source or of the binary), the open
//!    builds first, under the org lock, in the pool of the builds (ruling 10, R-11-1). When the shard refuses the build
//!    later (`prebuilt_mismatch`: the app directory changed), the open builds once and tries again. A failed build is
//!    [`GetError::Unavailable`], and no new build of the same inputs starts for [`BUILD_RETRY`]. A request that waits
//!    for the build gets [`GetError::Starting`] after its wait (ruling 12).
//! 3. A shard that still holds the org after a close that failed must close it first (checklist 4).
//! 4. The router writes `set.json` and `operator.env` (no env source, or a source with a wrong mode: no open and one
//!    `error` line, checklist 47).
//! 5. It waits for one of the `shards.maxOpens` places (checklist 27).
//! 6. [`Placement::shard_for`] gives the shard; the directory of the org goes to the shard's uid
//!    (`Privileged::give(Org(slug), Slot(s))`, ruling 26; a failed give: no open and one `error` line).
//! 7. `POST /shard/open`. `shard_full` or `memory_full` moves to the next shard; `open_failed` excludes the shard for
//!    the org; each failure counts for the back-off of the org (checklist 33).
//!
//! After a close (and after the end of the shard) the directory goes back to the router's uid (`give(Org(slug),
//! Router)`), and only then is the slot free of it (checklist 8). At the end of a shard, each org that the table still
//! has it hold goes back so, under its own org lock: an open org, an open with no answer, and a close that the shard
//! refused.
//!
//! The close, the park and the plan change run on their own task, and the caller waits for it: a caller that goes away
//! (an admin client that disconnects) does not stop them half way.
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ferrobase_shard_protocol::OpenBody;
use ferrobase_sync::time::Timer;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use crate::{
    admin::{AdminError, AdminHooks, HookError, HookFuture, OpFuture},
    build_key::BuildKey,
    builds::{BuildError, BuildInUse, Builds},
    org_events::{EventPoll, OrgEvents},
    org_files::{ENV_FILE, OrgFiles, OrgFilesContents, runtime_dir},
    place::{PlaceError, Placement, ShardChoice},
    privileged::{PrivError, Privileged},
    settings::RouterSettings,
    store::{OrgRow, OrgStatus, Store},
    supervise::{ShardExit, ShardHandle, ShardRefusal, Shards},
    uids::{GiveTarget, Owner, Slot},
};

#[path = "moves.rs"]
mod moves;
#[path = "upgrade.rs"]
mod upgrade;

pub use moves::{
    DrainOutcome, END_WAIT, MOVE_CLOSED, MOVE_KIND, MoveError, MoveOutcome, RESTORABLE, RestoreStep, SNAPSHOT_KEEP, SNAPSHOT_SWEEP_EVERY,
    Target, restore_snapshot, snapshot_dir,
};
#[cfg(feature = "test-support")]
pub use moves::{copy_snapshot_files, restore_snapshot_traced};
use upgrade::upgrade_failure;
pub use upgrade::{UPGRADE_COPY_KIND, UpgradeStep, upgrade_dir};

/// The drain of a close (ruling 15): the time that the shard gives the requests of the org to end.
pub const DRAIN: Duration = Duration::from_secs(10);

/// The `Retry-After` of a request that cannot be served now (ruling 11).
pub const RETRY_AFTER: Duration = Duration::from_secs(2);

/// The most requests that wait for the open of one org (ruling 11).
pub const MAX_WAITING_PER_ORG: usize = 100;

/// The most requests that wait for an open in all (ruling 11).
pub const MAX_WAITING: usize = 1000;

/// The time after a failed build at an open in which an open of the org with the same inputs starts no new build
/// (R-11-1): a request each second to an org whose build fails does not start a build each second.
pub const BUILD_RETRY: Duration = Duration::from_secs(600);

/// The codes of an open that move the org to another shard.
const FULL_CODES: [&str; 2] = ["shard_full", "memory_full"];

/// The code of an open that excludes the shard for the org (the shard quarantines it).
const OPEN_FAILED: &str = "open_failed";

/// The code of an open of an org that the shard holds open already.
const ALREADY_OPEN: &str = "already_open";

/// The code of a close of an org that the shard does not hold.
const NOT_OPEN: &str = "not_open";

/// The kind of the event of a refused open (ruling 23); its detail is the reason, one of the `REFUSED_*` texts or a
/// short code of the step that failed.
pub const REFUSED_EVENT: &str = "refused";

/// The reason of a refused open: the root helper is lost or recovers.
const REFUSED_HELPER: &str = "helper_lost";

/// The reason of a refused open: the directory of the org cannot be given to its shard, or back.
const REFUSED_GIVE: &str = "give_failed";

/// The reason of a refused open: the org backs off after failed opens.
const REFUSED_BACK_OFF: &str = "back_off";

/// The reason of a refused open: the store cannot be read.
const REFUSED_STORE: &str = "store";

/// The reason of a refused open: the org files cannot be made or written.
const REFUSED_ORG_FILES: &str = "org_files";

/// The reason of a refused open: the placement has no shard for the org (a shard of its key did not start).
const NO_SHARD: &str = "no_shard";

/// The reason of a refused open: the shard ended while the org opened.
const SHARD_ENDED: &str = "shard_ended";

/// The reason of a refused open: the shard refused the open with a code of its own.
const SHARD_REFUSED: &str = "shard_refused";

/// The reason of a refused open: the open got no answer from the shard.
const NO_ANSWER: &str = "no_answer";

/// The start of the reason of a refused open whose build failed: `build_failed:<code>`.
const BUILD_FAILED_PREFIX: &str = "build_failed:";

/// A refused open: the reason of its event (ruling 23) and the answer of the caller.
struct Refusal {
    reason: Cow<'static, str>,
    error: GetError,
}

impl Refusal {
    /// A refusal with `reason` and the answer [`GetError::Unavailable`] with [`RETRY_AFTER`].
    fn new(reason: &'static str) -> Refusal {
        Refusal { reason: Cow::Borrowed(reason), error: unavailable() }
    }

    /// The refusal of a failed build with the code `code`: the reason `build_failed:<code>` (a code is lower case
    /// letters and `_` only, `builds::failure_code`).
    fn build_failed(code: &str) -> Refusal {
        Refusal { reason: Cow::Owned(format!("{BUILD_FAILED_PREFIX}{code}")), error: unavailable() }
    }
}

/// The code of an open whose build has other inputs than the org (the shard checks them; ruling 2b of part 9-1).
const PREBUILT_MISMATCH: &str = "prebuilt_mismatch";

/// Why a request does not reach an open org.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GetError {
    /// No such org, or it is not `active`, or it is hidden: the front gives the one 404.
    #[error("no such org")]
    Unknown,
    /// The org cannot open now: the front gives 503 with `Retry-After`.
    #[error("the org cannot open now; try again in {retry_after:?}")]
    Unavailable {
        /// The time after which a new try can pass.
        retry_after: Duration,
    },
    /// The open goes on after the wait of the caller ([`Lifecycle::get_within`]).
    #[error("the org is starting")]
    Starting,
}

/// The unavailable answer with [`RETRY_AFTER`].
fn unavailable() -> GetError {
    GetError::Unavailable { retry_after: RETRY_AFTER }
}

/// The route state of an org, as other parts read it.
#[derive(Debug, Clone)]
pub enum RouteState {
    /// No shard serves the org.
    Closed,
    /// The open runs.
    Opening,
    /// The shard serves the org (boxed: the other states hold no data).
    Open(Box<ShardHandle>),
    /// The close runs.
    Closing,
    /// The org moves to another shard (9-3 ruling 24): each request waits for the end of the move.
    Moving,
    /// An operation changes the org (a plan change with `--now`).
    Busy,
}

/// An error of a close.
#[derive(Debug, thiserror::Error)]
pub enum CloseError {
    /// The shard did not close the org: it holds the org until a later close or its end.
    #[error("the shard did not close the org: {0}")]
    Shard(ShardRefusal),
    /// The org closed, but its directory cannot be given back to the router's uid: the slot stays taken.
    #[error("the directory of the org cannot be given back: {0}")]
    GiveBack(PrivError),
    /// The task of the close stopped before its end (the router stops).
    #[error("the close stopped: {0}")]
    Stopped(String),
}

/// An open org: its shard and the use of its build. A clone of the `Arc` lives in each request in flight.
pub struct OpenOrg {
    slug: String,
    id: String,
    handle: ShardHandle,
    _build: BuildInUse,
    /// The long poll of the events of the org (9-3 ruling 14): the open owns it, and the route that leaves `Open`
    /// stops it.
    events: Mutex<EventPoll>,
}

impl std::fmt::Debug for OpenOrg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenOrg").field("slug", &self.slug).field("shard", &self.handle.name).finish_non_exhaustive()
    }
}

impl OpenOrg {
    /// The slug of the org.
    #[must_use]
    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// The shard that serves the org.
    #[must_use]
    pub fn shard(&self) -> &ShardHandle {
        &self.handle
    }

    /// Stops the long poll of the events of the org.
    fn stop_events(&self) {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).stop();
    }
}

/// A request in flight to an open org (checklist 2): the count of the org went up under the lock of its state before
/// [`Lifecycle::get`] gave it, and goes down at its drop.
#[derive(Debug)]
pub struct OrgRequest {
    entry: Arc<Entry>,
    open: Arc<OpenOrg>,
}

impl std::ops::Deref for OrgRequest {
    type Target = OpenOrg;

    fn deref(&self) -> &OpenOrg {
        &self.open
    }
}

impl Drop for OrgRequest {
    fn drop(&mut self) {
        let drained = {
            let mut state = self.entry.state();
            state.requests = state.requests.saturating_sub(1);
            state.requests == 0
        };
        if drained {
            self.entry.drained.notify_waiters();
        }
    }
}

/// An event of the lifecycle, for the tests: only a build with the feature `test-support` sends them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifeEvent {
    /// The open of the org waits for one of the `shards.maxOpens` places.
    WaitingForPlace {
        /// The org.
        slug: String,
    },
    /// A try of the open of the org picked the shard `generation` and waits at the give gate.
    BeforeGive {
        /// The org.
        slug: String,
        /// The generation of the picked shard.
        generation: u64,
    },
    /// The end hook of the shard `generation` waits at the end gate for the org (a test seam of C4).
    BeforeEnd {
        /// The org.
        slug: String,
        /// The generation of the ended shard.
        generation: u64,
    },
    /// The org left its shard (a close, or the end of the shard), and its directory went back (or not).
    Released {
        /// The org.
        slug: String,
        /// True when the directory went back to the router's uid.
        given_back: bool,
    },
    /// An open of the org passed the checks of the root helper and of the directory, and now reads its row.
    OpenStarts {
        /// The org.
        slug: String,
    },
    /// The root helper is lost: the router waits `delay` on its timer, then connects again (ruling 40).
    HelperWait {
        /// The wait before the next connect.
        delay: Duration,
    },
    /// The router connected to the root helper again, gave the directories back, and opens orgs again.
    Recovered,
    /// A move of the org waits for a place of `router.moves.concurrency` (9-3 ruling 27).
    MoveWaits {
        /// The org.
        slug: String,
    },
    /// A move of the org got a place of `router.moves.concurrency` with no wait.
    MoveRuns {
        /// The org.
        slug: String,
    },
    /// The plan change of `org plan --now` of the org starts, before it takes the org lock (a test seam of R1).
    PlanNowStarts {
        /// The org.
        slug: String,
    },
}

/// The first wait before a connect to a lost root helper (ruling 40).
pub const RECONNECT_FIRST: Duration = Duration::from_secs(1);

/// The longest wait before a connect to a lost root helper (ruling 40).
pub const RECONNECT_MOST: Duration = Duration::from_secs(30);

/// Which open route a close closes.
#[derive(Debug, Clone, Copy)]
enum Only {
    /// Each open route, also with requests in flight.
    Any,
    /// A route with no request in flight.
    NoRequests,
    /// An idle route of the shard `generation`: no request in flight, and no request since `before_ms` (ruling 15).
    Idle { generation: u64, before_ms: i64 },
}

impl Only {
    /// True when the close takes the open route `open` of `state`; the caller holds the lock of the state.
    fn takes(self, open: &OpenOrg, state: &EntryState) -> bool {
        match self {
            Only::Any => true,
            Only::NoRequests => state.requests == 0,
            Only::Idle { generation, before_ms } => {
                open.handle.generation == generation && state.requests == 0 && state.last_request_ms <= before_ms
            }
        }
    }
}

/// The route of an org, inside the lifecycle.
#[derive(Debug)]
enum Route {
    Closed,
    /// The open of this attempt waits for the org lock or runs.
    Opening(u64),
    Open(Arc<OpenOrg>),
    Closing,
    /// A move runs (9-3 ruling 24): each request waits, as for an open.
    Moving,
    Busy,
}

/// The state of an org behind its short lock.
#[derive(Debug)]
struct EntryState {
    route: Route,
    /// The number of the last open attempt.
    attempt: u64,
    /// The error of the last failed attempt: each waiter of that attempt gets it.
    failed: Option<(u64, GetError)>,
    /// The requests in flight.
    requests: usize,
    /// The time of the start of the last request on the router's timer, in ms (the idle close, ruling 15).
    last_request_ms: i64,
    /// The reason of the last `refused` event since the last open (ruling 23): the same reason again writes no row.
    last_refusal: Option<String>,
    /// The last failed build at an open (R-11-1): an open with the same stamp in [`BUILD_RETRY`] starts no build.
    failed_build: Option<FailedBuild>,
    /// The binary of the open in the target of a move to another binary (9-3 ruling 30; `Some(None)`: the default
    /// binary). The open uses it in place of `orgs.binary`, which changes only when the move is done.
    move_binary: Option<Option<String>>,
}

impl Entry {
    /// `row` with the binary of the move of this org, when a move to another binary opens it.
    fn with_move_binary(&self, mut row: OrgRow) -> OrgRow {
        if let Some(binary) = self.state().move_binary.clone() {
            row.binary = binary;
        }
        row
    }
}

/// A failed build at an open (R-11-1).
#[derive(Debug, Clone)]
struct FailedBuild {
    /// The stamp of the inputs that the build had.
    stamp: String,
    /// The code of the failure.
    code: String,
    /// Its time on the router's timer, in ms.
    at: i64,
    /// The build key of the org row at the failure. A build by another path (a package operation, the rebuild of a
    /// restore) names a new key in the row, and that ends the refusal (re-review I1).
    build_key: Option<String>,
}

/// One org of the lifecycle.
#[derive(Debug)]
struct Entry {
    slug: String,
    /// The org lock; an [`OrgHold`] holds an owned guard of it.
    lock: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<EntryState>,
    /// A new value after each change of the route.
    changed: watch::Sender<u64>,
    /// The requests that wait for this org.
    waiting: watch::Sender<usize>,
    /// Woken when the count of the requests in flight goes to 0 (the wait of a move before its close).
    drained: tokio::sync::Notify,
}

impl Entry {
    fn state(&self) -> MutexGuard<'_, EntryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the route, and wakes each waiter. An open route that goes stops the poll of its events.
    fn set(&self, route: Route) {
        let old = std::mem::replace(&mut self.state().route, route);
        if let Route::Open(open) = old {
            open.stop_events();
        }
        self.changed.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Sets the route `Closed` after the failed attempt `attempt`, and wakes each waiter with `error`.
    fn fail(&self, attempt: u64, error: GetError) {
        let old = {
            let mut state = self.state();
            state.failed = Some((attempt, error));
            std::mem::replace(&mut state.route, Route::Closed)
        };
        if let Route::Open(open) = old {
            open.stop_events();
        }
        self.changed.send_modify(|count| *count = count.wrapping_add(1));
    }
}

/// The place of a waiting request: its drop gives the place back.
struct WaitPlace {
    inner: Arc<Inner>,
    entry: Arc<Entry>,
}

impl Drop for WaitPlace {
    fn drop(&mut self) {
        self.entry.waiting.send_modify(|count| *count = count.saturating_sub(1));
        self.inner.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The result of one try of an open in one shard.
enum Tried {
    Opened,
    /// The shard was full, or ended before the directory went to it: the next shard.
    Next,
    /// The open failed with the reason of its `refused` event (ruling 23); the caller gets [`GetError::Unavailable`].
    Failed(&'static str),
    /// The shard refused the build: it has other inputs than the org (`prebuilt_mismatch`). The org left the shard.
    Stale,
}

/// What the lifecycle shares.
struct Inner {
    settings: Arc<RouterSettings>,
    store: Store,
    placement: Placement,
    builds: Builds,
    privileged: Arc<Privileged>,
    shards: Shards,
    timer: Arc<dyn Timer>,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    /// The places of the opens (`shards.maxOpens`).
    opens: Arc<Semaphore>,
    /// The places of the moves (`router.moves.concurrency`, 9-3 ruling 27).
    moves: Arc<Semaphore>,
    /// The requests that wait for an open, in all.
    waiting: AtomicUsize,
    /// The orgs whose directory can still have a uid of the range (a lost shard held it, or a give back failed), with
    /// the slot that holds it: each goes back to the router's uid before its next open (ruling 40).
    pending: Mutex<std::collections::BTreeMap<String, Option<Slot>>>,
    /// True from the loss of the root helper to the end of its recovery: no org opens (ruling 40).
    recovering: std::sync::atomic::AtomicBool,
    #[cfg(feature = "test-support")]
    events: tokio::sync::broadcast::Sender<LifeEvent>,
    /// When set, each try of an open waits for one permit of this gate after its shard was picked and before the
    /// directory goes to it (a test seam of I2).
    #[cfg(feature = "test-support")]
    give_gate: Mutex<Option<Arc<Semaphore>>>,
    /// When set, the end hook of each org waits for one permit of this gate before it takes the org lock (a test seam
    /// of C4).
    #[cfg(feature = "test-support")]
    end_gate: Mutex<Option<Arc<Semaphore>>>,
    /// The events of the orgs: each open starts the poll of its events with them. A `Weak`, as the events hold the
    /// lifecycle through the host names.
    org_events: Mutex<Option<Weak<OrgEvents>>>,
    /// The entries of `control/deploy/` (the slug and the name) that the sweep of the snapshots could not remove: each
    /// has one `warn` line, and the sweeps skip it until the next start of the router (R5).
    unremovable: Mutex<BTreeSet<(String, String)>>,
    /// The move rows whose note does not parse: each has one `error` line, not one at each retry of the restores (R6).
    bad_notes: Mutex<BTreeSet<i64>>,
}

/// The open and the close of the orgs of a router. A clone shares them.
#[derive(Clone)]
pub struct Lifecycle {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Lifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lifecycle").finish_non_exhaustive()
    }
}

/// True when a request may reach the org of `row`: `active`, not hidden, not purged (ruling 13).
fn routable(row: &OrgRow) -> bool {
    row.status == OrgStatus::Active && !row.hidden && !row.purged
}

/// True when an operation of the router can open the org of `row`: a create (`provisioning`) or a package operation
/// (`active`), hidden or not.
fn op_openable(row: &OrgRow) -> bool {
    matches!(row.status, OrgStatus::Provisioning | OrgStatus::Active) && !row.purged
}

/// The code of a refusal of a shard.
fn code_of(answer: &Result<(), ShardRefusal>) -> Option<&str> {
    answer.as_ref().err().and_then(ShardRefusal::code)
}

impl Lifecycle {
    /// The lifecycle of the orgs of the router of `settings`.
    #[must_use]
    pub fn new(
        settings: Arc<RouterSettings>,
        store: Store,
        placement: Placement,
        builds: Builds,
        privileged: Arc<Privileged>,
        shards: Shards,
        timer: Arc<dyn Timer>,
    ) -> Lifecycle {
        let opens = Arc::new(Semaphore::new(settings.shards.max_opens));
        let moves = Arc::new(Semaphore::new(settings.moves.concurrency));
        let inner = Inner {
            settings,
            store,
            placement,
            builds,
            privileged,
            shards,
            timer,
            entries: Mutex::new(HashMap::new()),
            opens,
            moves,
            waiting: AtomicUsize::new(0),
            pending: Mutex::new(std::collections::BTreeMap::new()),
            recovering: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            events: tokio::sync::broadcast::channel(4096).0,
            #[cfg(feature = "test-support")]
            give_gate: Mutex::new(None),
            #[cfg(feature = "test-support")]
            end_gate: Mutex::new(None),
            org_events: Mutex::new(None),
            unremovable: Mutex::new(BTreeSet::new()),
            bad_notes: Mutex::new(BTreeSet::new()),
        };
        let inner = Arc::new(inner);
        // A weak link: the placement lives in `Inner`, so a strong one would keep `Inner` alive for ever.
        let weak = Arc::downgrade(&inner);
        inner.placement.on_shard_end(Arc::new(move |handle: ShardHandle, orgs: Vec<String>| {
            let Some(inner) = weak.upgrade() else { return };
            for slug in orgs {
                let (inner, handle) = (Arc::clone(&inner), handle.clone());
                ferrobase_spawn::spawn(async move {
                    #[cfg(feature = "test-support")]
                    inner.wait_end_gate(&slug, handle.generation).await;
                    let entry = inner.entry(&slug);
                    let _org = entry.lock.lock().await;
                    inner.end_in_shard(&entry, &handle).await;
                });
            }
        }));
        Lifecycle { inner }
    }

    /// From now on each open of an org starts the long poll of its events with `events` (9-3 ruling 14).
    pub fn set_org_events(&self, events: &Arc<OrgEvents>) {
        *self.inner.org_events.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(events));
    }

    /// Sets the give gate (a test seam of I2): each try of an open sends [`LifeEvent::BeforeGive`] after its shard was
    /// picked, then waits for one permit before the directory goes to the shard.
    #[cfg(feature = "test-support")]
    pub fn give_gate(&self, gate: Arc<Semaphore>) {
        *self.inner.give_gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(gate);
    }

    /// Sets the end gate (a test seam of C4): the end hook of each org sends [`LifeEvent::BeforeEnd`], then waits for
    /// one permit before it takes the org lock.
    #[cfg(feature = "test-support")]
    pub fn end_gate(&self, gate: Arc<Semaphore>) {
        *self.inner.end_gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(gate);
    }

    /// Holds (or frees) each open as a recovery from the loss of the root helper does (a test seam of M2 and M3): the
    /// shards keep running.
    #[cfg(feature = "test-support")]
    pub fn set_halted(&self, halted: bool) {
        self.inner.recovering.store(halted, Ordering::SeqCst);
    }

    /// True while the root helper is lost or its recovery runs: no org opens, and no idle org is parked (ruling 40).
    #[must_use]
    pub fn halted(&self) -> bool {
        self.inner.halted()
    }

    /// The shards of the placement, for `shard list` (R-11-2).
    #[must_use]
    pub fn shard_list(&self) -> Vec<crate::place::ShardView> {
        self.inner.placement.list()
    }

    /// The events of the lifecycle (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<LifeEvent> {
        self.inner.events.subscribe()
    }

    /// Ends when at least `n` requests wait for the org `slug` (a test seam).
    #[cfg(feature = "test-support")]
    pub async fn waiting(&self, slug: &str, n: usize) {
        let mut waiting = self.inner.entry(slug).waiting.subscribe();
        // The entry lives as long as the lifecycle.
        let _ = waiting.wait_for(|count| *count >= n).await;
    }

    /// The route state of the org `slug`. An open org whose shard ended is `Closing` until the end hook closes it (C4):
    /// no reader gets the handle of an ended shard.
    #[must_use]
    pub fn route_state(&self, slug: &str) -> RouteState {
        let Some(entry) = self.inner.entries().get(slug).cloned() else { return RouteState::Closed };
        let state = entry.state();
        match &state.route {
            Route::Closed => RouteState::Closed,
            Route::Opening(_) => RouteState::Opening,
            Route::Open(open) if open.handle.has_ended() => RouteState::Closing,
            Route::Open(open) => RouteState::Open(Box::new(open.handle.clone())),
            Route::Closing => RouteState::Closing,
            Route::Moving => RouteState::Moving,
            Route::Busy => RouteState::Busy,
        }
    }

    /// The open org `slug` for one request, after its open when it is closed (ruling 11). The wait has no bound; a
    /// caller that goes away does not stop the open.
    ///
    /// # Errors
    ///
    /// [`GetError::Unknown`] for an org that is not `active`, is hidden or does not exist; [`GetError::Unavailable`]
    /// when the open failed, cannot run now, or too many requests wait.
    pub async fn get(&self, slug: &str) -> Result<OrgRequest, GetError> {
        let row = match self.inner.store.org_by_slug(slug).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(GetError::Unknown),
            Err(error) => {
                tracing::error!(org = %slug, error = %error, "the store cannot read an org for a request");
                return Err(unavailable());
            }
        };
        if !routable(&row) {
            return Err(GetError::Unknown);
        }
        let entry = self.inner.entry(slug);
        let mut changed = entry.changed.subscribe();
        let mut place: Option<WaitPlace> = None;
        let mut seen: Option<u64> = None;
        loop {
            changed.borrow_and_update();
            let start = {
                let mut guard = entry.state();
                let state = &mut *guard;
                match &state.route {
                    Route::Open(open) if !open.handle.has_ended() => {
                        let open = Arc::clone(open);
                        state.requests += 1;
                        state.last_request_ms = self.inner.timer.now_ms();
                        return Ok(OrgRequest { entry: Arc::clone(&entry), open });
                    }
                    // The shard ended: the end hook closes the org under its lock, then the request opens it again.
                    Route::Open(_) => {
                        if place.is_none() {
                            place.replace(self.inner.wait_place(&entry)?);
                        }
                        None
                    }
                    Route::Busy => return Err(unavailable()),
                    Route::Closed => {
                        if let (Some(seen), Some((attempt, error))) = (seen, &state.failed)
                            && *attempt == seen
                        {
                            return Err(error.clone());
                        }
                        if place.is_none() {
                            place.replace(self.inner.wait_place(&entry)?);
                        }
                        state.attempt = state.attempt.wrapping_add(1);
                        let attempt = state.attempt;
                        state.route = Route::Opening(attempt);
                        seen = Some(attempt);
                        Some(attempt)
                    }
                    Route::Opening(attempt) => {
                        seen = Some(*attempt);
                        if place.is_none() {
                            place.replace(self.inner.wait_place(&entry)?);
                        }
                        None
                    }
                    // A move runs (9-3 ruling 25): the request waits for its end, as for an open.
                    Route::Closing | Route::Moving => {
                        if place.is_none() {
                            place.replace(self.inner.wait_place(&entry)?);
                        }
                        None
                    }
                }
            };
            if let Some(attempt) = start {
                ferrobase_spawn::spawn(run_open(Arc::clone(&self.inner), Arc::clone(&entry), attempt));
            }
            if changed.changed().await.is_err() {
                return Err(unavailable());
            }
        }
    }

    /// [`Lifecycle::get`] that waits at most `wait` on the router's timer: then it gives [`GetError::Starting`], and the
    /// open goes on (ruling 12).
    ///
    /// # Errors
    ///
    /// As [`Lifecycle::get`], and [`GetError::Starting`].
    pub async fn get_within(&self, slug: &str, wait: Duration) -> Result<OrgRequest, GetError> {
        let bound = self.inner.timer.sleep(wait);
        tokio::select! {
            biased;
            got = self.get(slug) => got,
            () = bound => Err(GetError::Starting),
        }
    }

    /// Closes the org `slug` with the drain [`DRAIN`], also when requests are in flight, and gives its directory back
    /// to the router's uid. True when an org was closed.
    ///
    /// # Errors
    ///
    /// A [`CloseError`].
    pub async fn close(&self, slug: &str) -> Result<bool, CloseError> {
        self.close_on_task(slug, Only::Any).await
    }

    /// The close of `slug` on its own task, under the org lock: the caller waits for it, and a caller that goes away
    /// does not stop it half way (I1).
    async fn close_on_task(&self, slug: &str, only: Only) -> Result<bool, CloseError> {
        let (inner, slug) = (Arc::clone(&self.inner), slug.to_string());
        let task = ferrobase_spawn::spawn(async move {
            let entry = inner.entry(&slug);
            let _org = entry.lock.lock().await;
            inner.close_locked(&entry, only).await
        });
        task.await.map_err(|error| CloseError::Stopped(error.to_string()))?
    }

    /// Closes the org `slug` as [`Lifecycle::close`] does, only when no request is in flight: the count is read under
    /// the org lock (checklist 2). True when it closed.
    ///
    /// # Errors
    ///
    /// A [`CloseError`].
    pub async fn park(&self, slug: &str) -> Result<bool, CloseError> {
        self.close_on_task(slug, Only::NoRequests).await
    }

    /// The idle close of the org `slug` (ruling 15), as [`Lifecycle::park`], only when the org is open in the shard
    /// `generation` and no request started at or after `before_ms` on the router's timer. The checks run under the
    /// lock of the state of the org, in the step that begins the close: a request that comes after the read of the
    /// shard's report keeps the org open (K7). True when it closed. The event is `park`.
    ///
    /// # Errors
    ///
    /// A [`CloseError`].
    pub async fn park_idle(&self, slug: &str, generation: u64, before_ms: i64) -> Result<bool, CloseError> {
        self.close_on_task(slug, Only::Idle { generation, before_ms }).await
    }

    /// Gives the directory of each org of the store back to the router's uid (ruling 40, K6): at the start, before
    /// any open, a crash can have left one with a uid of the range. An org whose give fails has one `error` line, and
    /// its next open tries the give again first (it does not open before the give). Gives the count of the orgs given
    /// back.
    ///
    /// # Errors
    ///
    /// The store cannot read its orgs.
    pub async fn give_back_all(&self) -> Result<usize, crate::store::StoreError> {
        let rows = self.inner.store.orgs().await?;
        let mut given = 0;
        for row in rows.iter().filter(|row| !row.purged) {
            let entry = self.inner.entry(&row.slug);
            let _org = entry.lock.lock().await;
            if !self.inner.org_dir(&row.slug).exists() {
                continue;
            }
            if self.inner.give_pending(&row.slug, None).await.is_ok() {
                given += 1;
            }
        }
        Ok(given)
    }

    /// Gives the directory of each pending org back, each under its org lock, when the router is not halted (K3): a
    /// give back that failed while the helper answered (not lost) leaves the org pending, and an org that never opens
    /// again would keep its directory with a slot's uid. The idle sweep calls it. A failure has its line; the org stays
    /// pending.
    pub async fn give_pending_now(&self) {
        if self.inner.halted() {
            return;
        }
        self.inner.give_pending_pass(&mut BTreeSet::new()).await;
    }

    /// Starts the task that recovers from the loss of the root helper (ruling 40); `None` in `Direct` mode. The loss
    /// stops each open (`get` gives [`GetError::Unavailable`]); the task connects again after [`RECONNECT_FIRST`],
    /// doubled after each failure up to [`RECONNECT_MOST`], on the router's timer. After the new `Hello` the
    /// directories of the lost shards and of their orgs go back to the router's uid, and then the orgs open again. The
    /// drop of the guard stops the task.
    #[must_use]
    pub fn start_recovery(&self) -> Option<Recovery> {
        let lost = self.inner.privileged.lost()?;
        let inner = Arc::clone(&self.inner);
        Some(Recovery(ferrobase_spawn::spawn(recover(inner, lost))))
    }

    /// The hook of `org plan --now` (ruling 7), on its own task (I1): under the org lock it closes the org, builds it
    /// with its new plan, and opens it. While it builds, a request gets [`GetError::Unavailable`].
    async fn plan_now(&self, org: &OrgRow) -> Result<(), HookError> {
        let (inner, slug) = (Arc::clone(&self.inner), org.slug.clone());
        let task = ferrobase_spawn::spawn(async move { inner.plan_now(&slug).await });
        task.await.map_err(|error| HookError(format!("the plan change stopped: {error}")))?
    }
}

impl AdminHooks for Lifecycle {
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(async move { self.close(&org.slug).await.map(|_| ()).map_err(|error| HookError(error.to_string())) })
    }

    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(async move { self.close(&org.slug).await.map(|_| ()).map_err(|error| HookError(error.to_string())) })
    }

    fn on_purge<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        // `OrgOps` (packages.rs) deletes the directory; an archived org is closed already (its delete closed it).
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(self.plan_now(org))
    }

    fn on_org_move<'a>(&'a self, org: &'a OrgRow, shard: Option<&'a str>) -> OpFuture<'a> {
        Box::pin(async move {
            let target = shard.map_or(Target::Placement, |name| Target::Shard(name.to_string()));
            match self.move_org(&org.slug, target).await {
                Ok(outcome) => Ok(serde_json::json!({ "outcome": outcome.code() })),
                Err(error) => Err(AdminError::new(error.code(), error.status(), error.to_string())),
            }
        })
    }

    fn on_shard_drain<'a>(&'a self, name: &'a str) -> OpFuture<'a> {
        Box::pin(async move {
            let drained = self.drain_shard(name).await.map_err(|error| AdminError::new(error.code(), error.status(), error.to_string()))?;
            serde_json::to_value(drained).map_err(|error| AdminError::new("internal", 500, format!("the drain cannot be written: {error}")))
        })
    }
}

/// The hold of one org for an operation of the router (rulings 20, 21 and 43): it holds the org lock until its drop,
/// so no request opens the org, and each give of its directory runs under that lock. While the org is closed by
/// [`OrgHold::close`], a request gets [`GetError::Unavailable`]; the drop of a hold that did not open the org again
/// leaves it closed.
pub struct OrgHold {
    inner: Arc<Inner>,
    entry: Arc<Entry>,
    _org: tokio::sync::OwnedMutexGuard<()>,
}

impl std::fmt::Debug for OrgHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgHold").field("slug", &self.entry.slug).finish_non_exhaustive()
    }
}

impl Lifecycle {
    /// Takes the org lock of `slug` for an operation; it waits while an open, a close or another hold of the org runs.
    pub async fn hold(&self, slug: &str) -> OrgHold {
        let entry = self.inner.entry(slug);
        let org = Arc::clone(&entry.lock).lock_owned().await;
        OrgHold { inner: Arc::clone(&self.inner), entry, _org: org }
    }
}

impl OrgHold {
    /// Closes the org (with the drain [`DRAIN`]) and gives its directory back to the router's uid; then requests get
    /// [`GetError::Unavailable`] until [`OrgHold::open`] or the drop of the hold.
    ///
    /// # Errors
    ///
    /// A [`CloseError`]; [`CloseError::Stopped`] while the root helper is lost or recovers (the directory could stay
    /// with a slot).
    pub async fn close(&self) -> Result<(), CloseError> {
        if self.inner.halted() {
            return Err(CloseError::Stopped("the root helper is lost or recovers; try the operation again later".to_string()));
        }
        self.inner.close_locked(&self.entry, Only::Any).await?;
        // A move keeps its route: its requests wait for its end, not get `Unavailable`.
        if !matches!(self.entry.state().route, Route::Moving) {
            self.entry.set(Route::Busy);
        }
        Ok(())
    }

    /// Begins a move of the org (9-3 ruling 24): an open route becomes `Moving`, so that each new request waits for the
    /// end of the move, and the open org is given (its shard still serves the requests in flight). `None`, and no
    /// change, when the org is not open or its shard ended. The drop of the hold makes a route that is still `Moving`
    /// `Closed`.
    #[must_use]
    pub fn begin_move(&self) -> Option<Arc<OpenOrg>> {
        self.inner.begin_move(&self.entry)
    }

    /// Opens the org (also a `provisioning` one) and gives the handle of its shard: the operation sends its control
    /// ops there (ruling 42).
    ///
    /// # Errors
    ///
    /// A [`GetError`] of the open.
    pub async fn open(&self) -> Result<ShardHandle, GetError> {
        self.open_as(Opener::Op).await
    }

    /// [`OrgHold::open`] by the package operation of the org, whose own row has no end yet: the only open that an
    /// operation with no end does not stop (I1).
    ///
    /// # Errors
    ///
    /// A [`GetError`] of the open.
    pub async fn open_in_operation(&self) -> Result<ShardHandle, GetError> {
        self.open_as(Opener::OwnOperation).await
    }

    /// The open of the org by `opener`.
    async fn open_as(&self, opener: Opener) -> Result<ShardHandle, GetError> {
        let open = self.inner.open_locked(&self.entry, opener, &ShardChoice::Any).await?;
        let handle = open.handle.clone();
        self.inner.set_open(&self.entry, open);
        Ok(handle)
    }
}

/// What opens an org.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opener {
    /// A request (or a hook of an admin op that opens the org as a request does).
    Request,
    /// An operation of the router (rulings 20 and 21): a `provisioning` org and a hidden org open too.
    Op,
    /// The package operation of the org, whose row has no end yet.
    OwnOperation,
}

impl Drop for OrgHold {
    fn drop(&mut self) {
        if matches!(self.entry.state().route, Route::Busy | Route::Moving) {
            self.entry.set(Route::Closed);
        }
    }
}

/// The task of [`Lifecycle::start_recovery`]; its drop stops the task.
#[derive(Debug)]
pub struct Recovery(tokio::task::JoinHandle<()>);

impl Drop for Recovery {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The recovery from each loss of the root helper (ruling 40).
async fn recover(inner: Arc<Inner>, mut lost: watch::Receiver<bool>) {
    loop {
        // The sender lives in the client of the helper, which lives as long as `inner`.
        if lost.wait_for(|lost| *lost).await.is_err() {
            return;
        }
        inner.recovering.store(true, Ordering::SeqCst);
        let mut delay = RECONNECT_FIRST;
        loop {
            // The wait is on the timer before the event goes out: a test that sees the event can move the clock.
            let wait = inner.timer.sleep(delay);
            inner.emit(|| LifeEvent::HelperWait { delay });
            wait.await;
            match inner.privileged.reconnect().await {
                Ok(_) => break,
                Err(error) => {
                    tracing::warn!(error = %error, retry_ms = delay.saturating_mul(2).min(RECONNECT_MOST).as_millis(), "the root helper does not answer a new Hello; the router tries again");
                    delay = delay.saturating_mul(2).min(RECONNECT_MOST);
                }
            }
        }
        inner.shards.recover_lost().await;
        let mut tried = BTreeSet::new();
        inner.give_pending_pass(&mut tried).await;
        {
            // Under the lock of the pending orgs, as [`Inner::pend_if_halted`]: a mark made before this is in the
            // last pass below, and a mark after it is not made.
            let _pending = inner.pending();
            inner.recovering.store(false, Ordering::SeqCst);
        }
        inner.give_pending_pass(&mut tried).await;
        tracing::info!("the router recovered from the loss of the root helper; orgs open again");
        inner.emit(|| LifeEvent::Recovered);
    }
}

/// The task of one open attempt (checklist 3): it runs to its end also when each caller went away.
async fn run_open(inner: Arc<Inner>, entry: Arc<Entry>, attempt: u64) {
    let _org = entry.lock.lock().await;
    // A hook that held the org lock can have changed the route (a plan change opens the org itself).
    if !matches!(entry.state().route, Route::Opening(current) if current == attempt) {
        return;
    }
    match inner.open_locked(&entry, Opener::Request, &ShardChoice::Any).await {
        Ok(open) => inner.set_open(&entry, open),
        Err(error) => entry.fail(attempt, error),
    }
}

impl Inner {
    /// The plan of `slug` before its last plan change: the `from` of its last `plan` event (the admin op writes it), or
    /// `None` when the store has none. A failure has one `warn` line.
    async fn plan_before(&self, slug: &str) -> Option<String> {
        let row = match self.store.org_by_slug(slug).await {
            Ok(row) => row?,
            Err(error) => {
                tracing::warn!(org = %slug, error = %error, "the store cannot read the org for its plan before the change");
                return None;
            }
        };
        let event = match self.store.last_event(&row.id, "plan").await {
            Ok(event) => event?,
            Err(error) => {
                tracing::warn!(org = %slug, error = %error, "the store cannot read the last plan change of the org");
                return None;
            }
        };
        let detail: serde_json::Value = ferrobase_json::from_str(event.detail.as_deref()?).ok()?;
        detail.get("from").and_then(serde_json::Value::as_str).map(str::to_string)
    }

    /// The plan change of `slug` (see [`Lifecycle`]'s hook `on_plan_now`). An open org moves (9-3 ruling 26): the order
    /// of a move, with the build of the new plan before the open; the target may be the same shard. A closed org builds
    /// and opens.
    async fn plan_now(self: &Arc<Self>, slug: &str) -> Result<(), HookError> {
        let entry = self.entry(slug);
        self.emit(|| LifeEvent::PlanNowStarts { slug: slug.to_string() });
        let mut org = entry.lock.lock().await;
        // The close would leave the directory with the slot, and the open could not run (M3).
        if self.halted() {
            return Err(HookError("the root helper is lost or recovers; try the plan change again later".to_string()));
        }
        let mut place = None;
        if self.open_now(&entry).is_some() {
            // Only a move takes a place of the moves, and the place comes before the org lock (ruling 27): the lock is
            // given back for the wait, and the org is checked again under it.
            drop(org);
            place = self.move_place(slug).await;
            org = entry.lock.lock().await;
            if self.halted() {
                return Err(HookError("the root helper is lost or recovers; try the plan change again later".to_string()));
            }
        }
        let (_place, _org) = (place, org);
        if self.open_now(&entry).is_some() {
            let from = self.plan_before(slug).await;
            return match self.move_locked(&entry, moves::Dest::Plan(from)).await {
                Ok(MoveOutcome::Done) => Ok(()),
                Ok(MoveOutcome::Reverted) => Err(HookError(
                    "the new plan did not apply now: the move ended reverted, and the org has its old plan again".to_string(),
                )),
                Ok(outcome) => Err(HookError(format!("the new plan did not apply now: the move ended {}", outcome.code()))),
                Err(error) => Err(HookError(format!("the new plan did not apply now: {error}"))),
            };
        }
        self.close_locked(&entry, Only::Any).await.map_err(|error| HookError(error.to_string()))?;
        entry.set(Route::Busy);
        let built = async {
            let row = self
                .store
                .org_by_slug(slug)
                .await
                .map_err(|error| HookError(error.to_string()))?
                .ok_or_else(|| HookError("the org has no row".to_string()))?;
            let app_dir = self.settings.app_dirs.get(&row.app).ok_or_else(|| HookError(format!("router.toml has no app {}", row.app)))?;
            self.builds.build_for(&row, app_dir).await.map_err(|error| HookError(format!("the build failed: {}", error.code())))
        }
        .await;
        let opened = match built {
            Ok(_) => self
                .open_locked(&entry, Opener::Request, &ShardChoice::Any)
                .await
                .map_err(|error| HookError(format!("the open failed: {error}"))),
            Err(error) => Err(error),
        };
        match opened {
            Ok(open) => {
                self.set_open(&entry, open);
                Ok(())
            }
            Err(error) => {
                entry.set(Route::Closed);
                Err(error)
            }
        }
    }

    /// The shard `handle` ended while the table had it hold the org of `entry`; the caller holds the org lock. An open
    /// route of that shard becomes `Closed`, the directory goes back to the router's uid, and the table drops the org
    /// (I3). A path that released the org first (a close, a failed open) leaves nothing to do here.
    async fn end_in_shard(&self, entry: &Entry, handle: &ShardHandle) {
        let slug = entry.slug.as_str();
        if !self.placement.holds(slug, handle.generation) {
            return;
        }
        let ended_open = {
            let state = entry.state();
            match &state.route {
                Route::Open(open) if open.handle.generation == handle.generation => Some(open.id.clone()),
                _ => None,
            }
        };
        let exit = handle.exit();
        if exit.as_ref().is_some_and(|exit| exit.lost) {
            // The root helper is lost (ruling 40): the directory stays with the slot's uid until the recovery gives
            // it back, and the slot stays taken. The mark comes before the route changes. After the recovery, the
            // give back below runs at once.
            self.pend_if_halted(slug, handle.slot);
        }
        if ended_open.is_some() {
            tracing::warn!(org = %slug, shard = %handle.name, "the shard of an open org ended; the org is closed");
            entry.set(Route::Closed);
        } else {
            tracing::warn!(org = %slug, shard = %handle.name, "a shard that still held the org ended; its directory goes back");
        }
        // The event comes before the release: the stop of the router waits for the release of each org, so after the
        // stop each end has its event (K5).
        if let Some(id) = ended_open {
            // A stop of the router is no crash (C3).
            let kind = exit.as_ref().map_or("crash", end_kind);
            self.event(&id, kind, Some(&handle.name)).await;
        }
        if self.pending().contains_key(slug) {
            self.placement.release(slug, handle.generation);
            self.emit(|| LifeEvent::Released { slug: slug.to_string(), given_back: false });
        } else {
            // A failed give back has its line and keeps the slot taken.
            let _ = self.release(slug, handle).await;
        }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, Arc<Entry>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The orgs whose directory goes back before their next open.
    fn pending(&self) -> MutexGuard<'_, std::collections::BTreeMap<String, Option<Slot>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// True while the root helper is lost or its recovery runs: no org opens (ruling 40).
    fn halted(&self) -> bool {
        self.privileged.is_lost() || self.recovering.load(Ordering::SeqCst)
    }

    /// Marks `slug` pending with `slot` when the router is halted; true then. The check and the mark are under the lock
    /// of the pending orgs, under which the recovery ends the halt: its last pass sees the mark, or no mark is made.
    fn pend_if_halted(&self, slug: &str, slot: Option<Slot>) -> bool {
        let mut pending = self.pending();
        if !self.halted() {
            return false;
        }
        pending.insert(slug.to_string(), slot);
        true
    }

    /// Gives the directory of each pending org back that `tried` does not name, each under its org lock, until no
    /// org is left to try; each org is tried once. A failure has its line; the next open of the org tries again
    /// first.
    async fn give_pending_pass(&self, tried: &mut BTreeSet<String>) {
        loop {
            let next = self.pending().keys().find(|slug| !tried.contains(*slug)).cloned();
            let Some(slug) = next else { return };
            tried.insert(slug.clone());
            let entry = self.entry(&slug);
            let _org = entry.lock.lock().await;
            // An open under the org lock can have given the directory back, and given it to a new shard since.
            let Some(slot) = self.pending().get(&slug).copied() else { continue };
            let _ = self.give_pending(&slug, slot).await;
        }
    }

    /// Gives the directory of `slug` back to the router's uid; after it the slot that held it (the one recorded for
    /// the org, else `slot`) no longer holds it. The caller holds the org lock. A failure has one `error` line, and the
    /// org stays pending: its next open tries the give again first.
    async fn give_pending(&self, slug: &str, slot: Option<Slot>) -> Result<(), PrivError> {
        match self.privileged.give(GiveTarget::Org(slug.to_string()), Owner::Router).await {
            Ok(_) => {
                let held = self.pending().remove(slug).flatten().or(slot);
                if let Some(slot) = held {
                    self.shards.job_slot_returned(slot);
                }
                Ok(())
            }
            Err(error) => {
                tracing::error!(org = %slug, error = %error, "the directory of the org cannot be given back to the router; the org does not open until it is");
                self.pending().entry(slug.to_string()).or_insert(slot);
                Err(error)
            }
        }
    }

    /// The entry of `slug`, made when absent.
    fn entry(&self, slug: &str) -> Arc<Entry> {
        let mut entries = self.entries();
        let entry = entries.entry(slug.to_string()).or_insert_with(|| {
            Arc::new(Entry {
                slug: slug.to_string(),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                state: Mutex::new(EntryState {
                    route: Route::Closed,
                    attempt: 0,
                    failed: None,
                    requests: 0,
                    last_request_ms: i64::MIN,
                    last_refusal: None,
                    failed_build: None,
                    move_binary: None,
                }),
                changed: watch::channel(0).0,
                waiting: watch::channel(0).0,
                drained: tokio::sync::Notify::new(),
            })
        });
        Arc::clone(entry)
    }

    /// A place for a request that waits for `entry` (ruling 11): at most [`MAX_WAITING_PER_ORG`] for one org and
    /// [`MAX_WAITING`] in all.
    fn wait_place(self: &Arc<Self>, entry: &Arc<Entry>) -> Result<WaitPlace, GetError> {
        if *entry.waiting.borrow() >= MAX_WAITING_PER_ORG {
            return Err(unavailable());
        }
        let taken = self.waiting.try_update(Ordering::SeqCst, Ordering::SeqCst, |count| (count < MAX_WAITING).then_some(count + 1));
        if taken.is_err() {
            return Err(unavailable());
        }
        entry.waiting.send_modify(|count| *count += 1);
        Ok(WaitPlace { inner: Arc::clone(self), entry: Arc::clone(entry) })
    }

    /// Sends a test event (none in production).
    fn emit(&self, event: impl FnOnce() -> LifeEvent) {
        #[cfg(feature = "test-support")]
        let _ = self.events.send(event());
        #[cfg(not(feature = "test-support"))]
        let _ = event;
    }

    /// Records an event of the org `id` in the store; a failure is one `warn` line.
    async fn event(&self, id: &str, kind: &str, detail: Option<&str>) {
        if let Err(error) = self.store.add_event(id, kind, self.timer.now_ms(), detail).await {
            tracing::warn!(kind, error = %error, "an event of an org cannot be recorded");
        }
    }

    /// Sets the route of `entry` to `open`. The end of its shard reaches [`Inner::end_in_shard`] through the end hook of
    /// the placement, which holds the org until its close.
    fn set_open(&self, entry: &Entry, open: OpenParts) {
        let OpenParts { id, handle, build } = open;
        let events = self.org_events.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(Weak::upgrade);
        let poll = events.map_or_else(EventPoll::default, |events| events.poll(&entry.slug, handle.clone()));
        let open = Arc::new(OpenOrg { slug: entry.slug.clone(), id, handle, _build: build, events: Mutex::new(poll) });
        {
            let mut state = entry.state();
            state.failed = None;
            state.last_refusal = None;
        }
        entry.set(Route::Open(open));
    }

    /// Records the refused open of the org `id` of `entry` with `reason` (ruling 23), once until the reason changes or
    /// the org opens: a client that tries an org each second does not write a row each second.
    async fn refused(&self, entry: &Entry, id: &str, reason: &str) {
        {
            let mut state = entry.state();
            if state.last_refusal.as_deref() == Some(reason) {
                return;
            }
            state.last_refusal = Some(reason.to_string());
        }
        self.event(id, REFUSED_EVENT, Some(reason)).await;
    }

    /// The open of the org of `entry` by `opener` in a shard of `choice`; the caller holds the org lock. For an operation
    /// of the router (rulings 20 and 21) a `provisioning` org and a hidden org open too. An org with an operation with no
    /// end opens only for that operation (I1): its restore did not end.
    async fn open_locked(&self, entry: &Entry, opener: Opener, choice: &ShardChoice) -> Result<OpenParts, GetError> {
        let for_op = opener != Opener::Request;
        let slug = entry.slug.as_str();
        if self.halted() {
            tracing::info!(org = %slug, "the root helper is lost or recovers; the org does not open now");
            return Err(unavailable());
        }
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending {
            self.give_pending(slug, slot).await.map_err(|_| unavailable())?;
        }
        self.emit(|| LifeEvent::OpenStarts { slug: slug.to_string() });
        let row = match self.store.org_by_slug(slug).await {
            Ok(Some(row)) if routable(&row) || (for_op && op_openable(&row)) => entry.with_move_binary(row),
            Ok(_) => return Err(GetError::Unknown),
            Err(error) => {
                tracing::error!(org = %slug, error = %error, "the store cannot read an org for its open");
                return Err(unavailable());
            }
        };
        // The first open after a pre-open copy checks the new binary (9-3 ruling 31), whatever opens the org (I-3): an
        // open of an operation runs the new binary on the data too, so its good end ends the copy, and a later failed
        // open never puts the copy over the writes after it.
        let upgrade = self.copied_upgrade(&row).await;
        match self.open_row(entry, opener, &row, choice).await {
            Ok(open) => {
                if let Some(copied) = upgrade {
                    self.upgrade_opened(&row, &copied).await;
                }
                Ok(open)
            }
            Err(Refusal { reason, error }) => {
                if let Some(copied) = upgrade.filter(|_| upgrade_failure(&reason)) {
                    self.upgrade_failed(entry, &row, &copied, &reason).await;
                }
                self.refused(entry, &row.id, &reason).await;
                Err(error)
            }
        }
    }

    /// The open of the org `row` after its row was read: [`Inner::open_locked`] records each refusal as an event.
    async fn open_row(&self, entry: &Entry, opener: Opener, row: &OrgRow, choice: &ShardChoice) -> Result<OpenParts, Refusal> {
        let slug = entry.slug.as_str();
        if opener != Opener::OwnOperation {
            match self.store.has_open_operation(&row.id).await {
                Ok(false) => {}
                // The failed restore has its own `error` line; each refused open has an `info` line.
                Ok(true) => {
                    tracing::info!(org = %slug, "the org has an operation with no end (its restore did not end); it does not open");
                    return Err(Refusal::new("operation"));
                }
                Err(error) => {
                    tracing::error!(org = %slug, error = %error, "the store cannot read the operations of an org for its open");
                    return Err(Refusal::new(REFUSED_STORE));
                }
            }
        }
        let (Some(plan), Some(app_dir)) = (self.settings.plans.get(&row.plan), self.settings.app_dirs.get(&row.app)) else {
            tracing::error!(org = %slug, plan = %row.plan, app = %row.app, "router.toml has no plan or no app of the org; it does not open");
            return Err(Refusal::new("no_plan_or_app"));
        };
        if row.build_key.as_deref().and_then(BuildKey::parse).is_none() {
            tracing::warn!(org = %slug, "the org has no valid build; it does not open");
            return Err(Refusal::new("no_build"));
        }
        // A back-off also stops the close of a shard that refused it (M6): no new close with its drain at each request.
        if let Some(left) = self.placement.backing_off(slug) {
            tracing::info!(org = %slug, retry_after_ms = left.as_millis(), "the org backs off; it does not open now");
            return Err(Refusal {
                reason: REFUSED_BACK_OFF.into(),
                error: GetError::Unavailable { retry_after: left.max(Duration::from_secs(1)) },
            });
        }
        self.free_holder(slug).await.map_err(|error| Refusal { reason: "held".into(), error })?;
        let contents = self.files_now(row, plan).await?;
        let stamp = self.builds.stamp_for(&OrgFiles::hash_contents(&contents), row.binary.as_deref());
        // Ruling 10, R-11-1: a change of the plan, of an env source or of the binary since the build gives another
        // stamp; the open builds first, under the org lock and in the pool of the builds, so the old build is never
        // used with the new inputs. The build writes the org files.
        let (mut row, mut rebuilt) = (row.clone(), false);
        if row.inputs_hash.as_deref() != Some(stamp.as_str()) {
            tracing::info!(org = %slug, "the plan, an env source or the binary changed since the build of the org; it builds before the open");
            row = self.rebuild(entry, &row, app_dir, &stamp).await?;
            rebuilt = true;
        }
        // B4: a build of these inputs that failed in the retry time (also on the stale path, whose stamp the row holds
        // already) refuses the open before the loop, so no shard gets the directory only to give it back.
        if !rebuilt && let Some(refusal) = self.recent_failure(entry, &row, &stamp) {
            return Err(refusal);
        }
        self.write_files(&row, &contents).await?;
        let mut stale = false;
        let mut nexts = 0;
        // Each `full` answer marks one more shard full; a new shard counts against `shards.max`, so the tries end.
        while nexts <= self.settings.shards.max {
            // A change of the app directory: the shard refused the build once (R-11-1). The build runs with no place of
            // the opens, as the first one.
            if stale {
                tracing::info!(org = %slug, "the app directory changed since the build of the org; it builds before the open");
                row = self.rebuild(entry, &row, app_dir, &stamp).await?;
                (stale, rebuilt) = (false, true);
            }
            let _place = self.open_place(slug).await;
            let Some(key) = row.build_key.as_deref().and_then(BuildKey::parse) else {
                tracing::error!(org = %slug, "the org has no valid build after its build; it does not open");
                return Err(Refusal::new("no_build"));
            };
            let build = self.builds.in_use(&key).map_err(|error| {
                tracing::warn!(org = %slug, build = %key, error = %error, "the build of the org is deleted now; it does not open");
                Refusal::new("build_deleted")
            })?;
            let body = OpenBody {
                org: slug.to_string(),
                app_dir: app_dir.clone(),
                data: self.org_dir(slug).join("data"),
                prebuilt: self.settings.root.join("builds").join(key.as_str()),
                set: contents.set.clone(),
                env_file: runtime_dir(&self.settings.root, slug).join(ENV_FILE),
            };
            let handle = self.placement.shard_for_in(&row, plan, choice).await.map_err(|error| self.place_error(slug, &error))?;
            match self.try_open(&handle, &body).await {
                Tried::Opened => {
                    self.placement.opened(slug);
                    self.event(&row.id, "open", Some(&handle.name)).await;
                    return Ok(OpenParts { id: row.id.clone(), handle, build });
                }
                Tried::Next => nexts += 1,
                Tried::Stale if !rebuilt => stale = true,
                Tried::Stale => {
                    tracing::error!(org = %slug, "the shard refused the new build of the org (prebuilt_mismatch); it does not open");
                    // B4: the next open in the retry time is refused before the loop, with no build and no shard.
                    let failed = FailedBuild {
                        stamp: stamp.clone(),
                        code: PREBUILT_MISMATCH.to_string(),
                        at: self.timer.now_ms(),
                        build_key: row.build_key.clone(),
                    };
                    entry.state().failed_build = Some(failed);
                    return Err(Refusal::new(PREBUILT_MISMATCH));
                }
                Tried::Failed(reason) => return Err(Refusal::new(reason)),
            }
        }
        tracing::error!(org = %slug, "each shard that the org tried was full or ended; it does not open");
        Err(Refusal::new("no_room"))
    }

    /// The refusal of an open of `slug` when the last build of the stamp `stamp` (or the open of its build) failed in
    /// [`BUILD_RETRY`]: `build_failed:<code>`, with no new build. Only while `row` still names the build key of the
    /// failure: a build by another path (a package operation, the rebuild of a restore) names a new key and ends the
    /// refusal. The row is the source, so those paths need no hook into this state (re-review I1).
    fn recent_failure(&self, entry: &Entry, row: &OrgRow, stamp: &str) -> Option<Refusal> {
        let slug = row.slug.as_str();
        let now = self.timer.now_ms();
        let retry_ms = i64::try_from(BUILD_RETRY.as_millis()).unwrap_or(i64::MAX);
        let failed = entry
            .state()
            .failed_build
            .clone()
            .filter(|failed| failed.stamp == stamp && failed.build_key == row.build_key && now < failed.at.saturating_add(retry_ms))?;
        tracing::info!(org = %slug, code = %failed.code, "the last build of these inputs failed; no new build before its retry time");
        Some(Refusal::build_failed(&failed.code))
    }

    /// Builds the org `row` with the stamp `stamp` at its open (R-11-1), and gives its row with the new build. A failed
    /// build is recorded in `entry`: an open with the same stamp in [`BUILD_RETRY`] starts no build and is refused with
    /// the same code. A build that could not start (busy, no slot) is not recorded.
    async fn rebuild(&self, entry: &Entry, row: &OrgRow, app_dir: &Path, stamp: &str) -> Result<OrgRow, Refusal> {
        let slug = row.slug.as_str();
        if let Some(refusal) = self.recent_failure(entry, row, stamp) {
            return Err(refusal);
        }
        let now = self.timer.now_ms();
        match self.builds.build_for(row, app_dir).await {
            Ok(key) => {
                entry.state().failed_build = None;
                tracing::info!(org = %slug, build = %key, "the org is built for its open");
                match self.store.org_by_slug(slug).await {
                    Ok(Some(row)) => Ok(entry.with_move_binary(row)),
                    Ok(None) => Err(Refusal::new(REFUSED_STORE)),
                    Err(error) => {
                        tracing::error!(org = %slug, error = %error, "the store cannot read an org after its build");
                        Err(Refusal::new(REFUSED_STORE))
                    }
                }
            }
            Err(error) => {
                let code = error.code().to_string();
                tracing::error!(org = %slug, code = %code, error = %error, "the build of the org at its open failed; it does not open");
                if matches!(error, BuildError::Failed { .. }) {
                    entry.state().failed_build =
                        Some(FailedBuild { stamp: stamp.to_string(), code: code.clone(), at: now, build_key: row.build_key.clone() });
                }
                Err(Refusal::build_failed(&code))
            }
        }
    }

    /// The directory `orgs/<slug>/`.
    fn org_dir(&self, slug: &str) -> PathBuf {
        self.settings.root.join("orgs").join(slug)
    }

    /// The org files of `row` of the plan `plan` now, with no write.
    async fn files_now(&self, row: &OrgRow, plan: &crate::settings::PlanSettings) -> Result<OrgFilesContents, Refusal> {
        let (owned, plan, settings) = (row.clone(), plan.clone(), Arc::clone(&self.settings));
        let read = ferrobase_spawn::spawn_blocking(move || OrgFiles::contents(&owned, &plan, &settings)).await;
        match read {
            Ok(Ok(contents)) => Ok(contents),
            Ok(Err(error)) => {
                tracing::error!(org = %row.slug, error = %error, "the org files cannot be made; the org does not open");
                Err(Refusal::new(REFUSED_ORG_FILES))
            }
            Err(error) => {
                tracing::error!(org = %row.slug, error = %error, "the read of the org files stopped; the org does not open");
                Err(Refusal::new(REFUSED_ORG_FILES))
            }
        }
    }

    /// Writes the org files `contents` of `row` only when the files on disk differ (M5): an outside request writes
    /// nothing to the disk when nothing changed.
    async fn write_files(&self, row: &OrgRow, contents: &OrgFilesContents) -> Result<(), Refusal> {
        let (owned, contents, settings) = (row.clone(), contents.clone(), Arc::clone(&self.settings));
        let written = ferrobase_spawn::spawn_blocking(move || OrgFiles::write_if_changed(&owned, &settings, &contents)).await;
        match written {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => {
                tracing::error!(org = %row.slug, error = %error, "the org files cannot be written; the org does not open");
                Err(Refusal::new(REFUSED_ORG_FILES))
            }
            Err(error) => {
                tracing::error!(org = %row.slug, error = %error, "the write of the org files stopped; the org does not open");
                Err(Refusal::new(REFUSED_ORG_FILES))
            }
        }
    }

    /// One of the `shards.maxOpens` places (checklist 27).
    async fn open_place(&self, slug: &str) -> Option<OwnedSemaphorePermit> {
        if let Ok(permit) = Arc::clone(&self.opens).try_acquire_owned() {
            return Some(permit);
        }
        self.emit(|| LifeEvent::WaitingForPlace { slug: slug.to_string() });
        // The semaphore is never closed.
        Arc::clone(&self.opens).acquire_owned().await.ok()
    }

    /// The answer of a request for an error of the placement of `slug`.
    fn place_error(&self, slug: &str, error: &PlaceError) -> Refusal {
        match error {
            PlaceError::BackOff { retry_after } => {
                tracing::info!(org = %slug, retry_after_ms = retry_after.as_millis(), "the org backs off; it does not open now");
                Refusal {
                    reason: REFUSED_BACK_OFF.into(),
                    error: GetError::Unavailable { retry_after: (*retry_after).max(Duration::from_secs(1)) },
                }
            }
            other => {
                tracing::error!(org = %slug, error = %other, "the org has no shard; it does not open");
                Refusal::new(NO_SHARD)
            }
        }
    }

    /// Gives the directory of `slug` to the shard `handle` and opens the org there.
    async fn try_open(&self, handle: &ShardHandle, body: &OpenBody) -> Tried {
        let slug = body.org.as_str();
        let generation = handle.generation;
        #[cfg(feature = "test-support")]
        self.wait_give_gate(slug, generation).await;
        // The loss of the root helper can come while the open waits (M2): no directory goes to a slot then.
        if self.halted() {
            tracing::info!(org = %slug, "the root helper is lost or recovers; the org does not open now");
            self.placement.release(slug, generation);
            return Tried::Failed(REFUSED_HELPER);
        }
        // A give back of a full shard before can have failed: the directory goes back first, and its lend is freed.
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending
            && self.give_pending(slug, slot).await.is_err()
        {
            self.placement.release(slug, generation);
            self.placement.failed(slug);
            return Tried::Failed(REFUSED_GIVE);
        }
        // The lend checks, under the lock of the table of the shards, that this shard still runs: a slot whose shard
        // ended can be free or a newer shard's, and the directory must never go to it (I2).
        if let Err(error) = self.shards.lend_slot(handle) {
            tracing::info!(org = %slug, shard = %handle.name, error = %error, "the shard ended before the org went to it; the org tries another shard");
            self.placement.gone(slug, generation);
            return Tried::Next;
        }
        if let Err(error) = self.privileged.give(GiveTarget::Org(slug.to_string()), handle.slot.map_or(Owner::Router, Slot::owner)).await {
            let back = self.give_back(slug, handle.slot).await;
            tracing::error!(org = %slug, shard = %handle.name, error = %error, given_back = back.is_ok(), "the directory of the org cannot be given to its shard; the org does not open");
            if back.is_err() {
                self.pending().entry(slug.to_string()).or_insert(handle.slot);
            }
            self.placement.release(slug, generation);
            self.placement.failed(slug);
            return Tried::Failed(REFUSED_GIVE);
        }
        // The directory is with the slot now, and the helper that could give it back can be lost: the recovery or the
        // next open gives it back.
        if self.pend_if_halted(slug, handle.slot) {
            tracing::info!(org = %slug, "the root helper is lost or recovers; the org does not open now");
            self.placement.release(slug, generation);
            return Tried::Failed(REFUSED_HELPER);
        }
        let client = handle.client(Arc::clone(&self.timer));
        let answer = tokio::select! {
            biased;
            _ = handle.ended() => None,
            answer = client.open(body) => Some(answer),
        };
        let Some(answer) = answer else {
            tracing::warn!(org = %slug, shard = %handle.name, "the shard ended while the org opened");
            self.leave(slug, handle).await;
            self.placement.failed(slug);
            return Tried::Failed(SHARD_ENDED);
        };
        match code_of(&answer) {
            None if answer.is_ok() => Tried::Opened,
            Some(ALREADY_OPEN) => Tried::Opened,
            // A shard of a plan that does not share can be full too (its memory): then a new shard of its own (M1).
            Some(code) if FULL_CODES.contains(&code) => {
                tracing::info!(org = %slug, shard = %handle.name, code, "the shard is full; the org tries another shard");
                // A failure has its line; the slot stays taken.
                let _ = self.give_back_logged(slug, handle).await;
                // A full shard of its own that holds no org is of no use: its stop frees its slot.
                if let Some(unused) = self.placement.full(slug, generation) {
                    self.shards.stop(&unused).await;
                }
                Tried::Next
            }
            Some(OPEN_FAILED) => {
                tracing::error!(org = %slug, shard = %handle.name, "the shard did not open the org (open_failed); that shard is excluded for the org");
                // A failure has its line; the slot stays taken.
                let _ = self.give_back_logged(slug, handle).await;
                self.placement.open_failed(slug, generation);
                Tried::Failed(OPEN_FAILED)
            }
            // The app directory changed since the build (R-11-1): no back-off, the caller builds once and tries again.
            Some(PREBUILT_MISMATCH) => {
                tracing::info!(org = %slug, shard = %handle.name, "the build of the org has other inputs than its app now");
                self.leave(slug, handle).await;
                Tried::Stale
            }
            Some(code) => {
                tracing::error!(org = %slug, shard = %handle.name, code, "the shard refused the open of the org");
                self.leave(slug, handle).await;
                self.placement.failed(slug);
                Tried::Failed(SHARD_REFUSED)
            }
            None => {
                // No answer: the open can still succeed in the shard, so the shard holds the org (and its directory)
                // until a close or its end says otherwise (checklist 4).
                let error = answer.as_ref().err().map_or_default(ToString::to_string);
                tracing::error!(org = %slug, shard = %handle.name, error = %error, "the open of the org has no answer; the shard holds the org until a close");
                self.placement.failed(slug);
                Tried::Failed(NO_ANSWER)
            }
        }
    }

    /// The org `slug` left the shard `handle` (with no event): its directory goes back, and the table drops it.
    async fn leave(&self, slug: &str, handle: &ShardHandle) {
        // A failure has its line; the slot stays taken.
        let _ = self.give_back_logged(slug, handle).await;
        self.placement.release(slug, handle.generation);
    }

    /// Gives the directory of `slug` back from `handle`. A failure has one `error` line, and the org becomes pending
    /// with the slot: the recovery or the next open gives the directory back first, and then frees the lend.
    async fn give_back_logged(&self, slug: &str, handle: &ShardHandle) -> Result<(), PrivError> {
        let back = self.give_back(slug, handle.slot).await;
        if let Err(error) = &back {
            tracing::error!(org = %slug, shard = %handle.name, error = %error, "the directory of the org cannot be given back to the router; the slot stays taken until it is");
            self.pending().entry(slug.to_string()).or_insert(handle.slot);
        }
        back
    }

    /// Gives the directory of `slug` back to the router's uid; after it the slot no longer holds it (checklist 8). A
    /// failure keeps the slot taken.
    async fn give_back(&self, slug: &str, slot: Option<Slot>) -> Result<(), PrivError> {
        self.privileged.give(GiveTarget::Org(slug.to_string()), Owner::Router).await?;
        if let Some(slot) = slot {
            self.shards.job_slot_returned(slot);
        }
        Ok(())
    }

    /// The org left the shard `handle`: its directory goes back, the table drops it, and a test event goes out.
    async fn release(&self, slug: &str, handle: &ShardHandle) -> Result<(), PrivError> {
        let back = self.give_back_logged(slug, handle).await;
        self.placement.release(slug, handle.generation);
        let given_back = back.is_ok();
        self.emit(|| LifeEvent::Released { slug: slug.to_string(), given_back });
        back
    }

    /// Closes the org of `entry` in a shard that holds it with no open route (a close or an open that had no answer).
    async fn free_holder(&self, slug: &str) -> Result<(), GetError> {
        let Some(holder) = self.placement.holder(slug) else { return Ok(()) };
        match self.close_in(slug, &holder).await {
            Ok(_) => {
                // A failed give back has its line and keeps the slot taken; the org can still open elsewhere: the
                // walk of the next give takes a directory of a uid of the range.
                let _ = self.release(slug, &holder).await;
                Ok(())
            }
            Err(error) => {
                tracing::warn!(org = %slug, shard = %holder.name, error = %error, "a shard still holds the org and did not close it; the org does not open in another shard");
                // A refused close counts as a failure: the org backs off, so each request does not send a new close (M6).
                self.placement.failed(slug);
                Err(unavailable())
            }
        }
    }

    /// Waits at the give gate when a test set one (a test seam of I2).
    #[cfg(feature = "test-support")]
    async fn wait_give_gate(&self, slug: &str, generation: u64) {
        let gate = self.give_gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(gate) = gate {
            self.emit(|| LifeEvent::BeforeGive { slug: slug.to_string(), generation });
            // The test never closes the gate; a closed gate lets the try go on.
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        }
    }

    /// Waits at the end gate when a test set one (a test seam of C4).
    #[cfg(feature = "test-support")]
    async fn wait_end_gate(&self, slug: &str, generation: u64) {
        let gate = self.end_gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(gate) = gate {
            self.emit(|| LifeEvent::BeforeEnd { slug: slug.to_string(), generation });
            // The test never closes the gate; a closed gate lets the hook go on.
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        }
    }

    /// `POST /shard/close` of `slug` in `handle`. The end of the shard is a close too. A `not_open` answer is a close
    /// only when `GET /shard/orgs` of the shard does not name the org (C2): a shard can answer `not_open` for an org
    /// that it still opens or closes.
    async fn close_in(&self, slug: &str, handle: &ShardHandle) -> Result<Closed, ShardRefusal> {
        let client = handle.client(Arc::clone(&self.timer));
        let answer = tokio::select! {
            biased;
            exit = handle.ended() => return Ok(Closed::Ended(exit)),
            answer = client.close(slug, DRAIN) => answer,
        };
        let refusal = match answer {
            Ok(()) => return Ok(Closed::Done),
            Err(error) if error.code() == Some(NOT_OPEN) => error,
            Err(error) => return Err(error),
        };
        let known = self.placement.orgs_of(handle.generation).unwrap_or_default();
        let reports = tokio::select! {
            biased;
            exit = handle.ended() => return Ok(Closed::Ended(exit)),
            reports = client.orgs(|org| known.contains(org)) => reports,
        };
        match reports {
            Ok(reports) if !reports.orgs.iter().any(|report| report.org == slug) => Ok(Closed::Done),
            Ok(_) => {
                tracing::warn!(org = %slug, shard = %handle.name, "the shard answered not_open to a close but still names the org; it holds the org");
                Err(refusal)
            }
            Err(error) => {
                tracing::warn!(org = %slug, shard = %handle.name, error = %error, "the shard answered not_open to a close, and its orgs cannot be read; it holds the org");
                Err(error)
            }
        }
    }

    /// The close of the org of `entry`; the caller holds the org lock. With `idle_only`, an org with a request in flight
    /// stays open. True when an org closed.
    async fn close_locked(&self, entry: &Entry, only: Only) -> Result<bool, CloseError> {
        let slug = entry.slug.as_str();
        let open = {
            let mut guard = entry.state();
            let state = &mut *guard;
            match &state.route {
                Route::Open(open) if only.takes(open, state) => {
                    let open = Arc::clone(open);
                    state.route = Route::Closing;
                    open.stop_events();
                    Some(open)
                }
                Route::Open(_) => return Ok(false),
                // B5: an idle close of a route that is not open goes on only to the holder branch below.
                _ => None,
            }
        };
        entry.changed.send_modify(|count| *count = count.wrapping_add(1));
        let Some(open) = open else {
            // No open route; a shard can hold the org after a close that failed. B5: an idle close closes it there only
            // when that shard is the one of the sweep, so that a shard whose close was refused does not keep its place.
            let Some(holder) = self.placement.holder(slug) else { return Ok(false) };
            if let Only::Idle { generation, .. } = only
                && holder.generation != generation
            {
                return Ok(false);
            }
            if let Err(error) = self.close_in(slug, &holder).await.map(|_| ()) {
                self.placement.failed(slug);
                return Err(CloseError::Shard(error));
            }
            return self.closed(slug, &holder).await.map(|()| true);
        };
        let closed = self.close_in(slug, &open.handle).await;
        entry.set(Route::Closed);
        match closed {
            Ok(closed) => {
                let kind = match (&closed, only) {
                    (Closed::Done, Only::Idle { .. }) => "park",
                    (Closed::Done, _) => "close",
                    (Closed::Ended(exit), _) => end_kind(exit),
                };
                self.event(&open.id, kind, Some(&open.handle.name)).await;
                self.closed(slug, &open.handle).await.map(|()| true)
            }
            Err(error) => {
                tracing::error!(org = %slug, shard = %open.handle.name, error = %error, "the shard did not close the org; it holds the org until a later close or its end");
                // A refused close counts as a failure of the org (M6).
                self.placement.failed(slug);
                Err(CloseError::Shard(error))
            }
        }
    }

    /// After a close in `handle`: the directory goes back and the table drops the org.
    async fn closed(&self, slug: &str, handle: &ShardHandle) -> Result<(), CloseError> {
        self.release(slug, handle).await.map_err(CloseError::GiveBack)
    }
}

/// How a close in a shard ended.
enum Closed {
    /// The shard closed the org, or showed that it does not hold it.
    Done,
    /// The shard ended first.
    Ended(ShardExit),
}

/// The kind of the event of the end of an org in the shard of `exit`: `crash` when the shard ended by itself (ruling
/// 18), else `close`.
fn end_kind(exit: &ShardExit) -> &'static str {
    if exit.crashed { "crash" } else { "close" }
}

/// What an open gives to [`Inner::set_open`].
struct OpenParts {
    id: String,
    handle: ShardHandle,
    build: BuildInUse,
}
