//! One org of a shard: its slot in the table of the shard and the open app that it holds (plan 9-1, Task 5).
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use ferrobase_js::EngineCounts;

use super::{
    KeptTally, OrgName,
    protocol::{OrgReport, OrgState},
};
use crate::{Instance, StopError};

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

/// The counters of one org (ruling 21). The HTTP socket (Task 7) and the listener socket (Task 8) add to them.
#[derive(Debug, Default)]
pub struct OrgCounters {
    /// The HTTP requests that ended (not the sockets and the streams).
    pub requests: AtomicU64,
    /// The time of those requests, in nanoseconds.
    pub request_nanos: AtomicU64,
    /// The open sync sockets.
    pub sockets: AtomicU64,
    /// The open listener connections.
    pub listener_conns: AtomicU64,
    /// The clock time of the last request, frame or listener byte, in ms since the Unix epoch.
    pub last_activity_ms: AtomicU64,
}

/// One open org: its instance, its router, its engine counts, its counters, its closing flag and its count of requests
/// in flight. The log of the org (its `OrgDispatch`) is a part of the instance, which ends it after its log stops.
pub struct OrgApp {
    name: OrgName,
    /// The data directory, canonical.
    data: PathBuf,
    /// The instance until its close takes it.
    instance: Mutex<Option<Instance>>,
    router: axum::Router,
    /// The kept runtimes of the org and their part in the total of the shard.
    tally: Arc<KeptTally>,
    counters: OrgCounters,
    closing: AtomicBool,
    in_flight: AtomicUsize,
    /// The memory that the open counts, in MiB.
    need_mb: u64,
    /// The task that adds the kept runtimes of the org to the total of the shard; the close ends it.
    watcher: Mutex<Option<tokio::task::AbortHandle>>,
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
            instance: Mutex::new(Some(instance)),
            tally,
            counters,
            closing: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
            need_mb,
            watcher: Mutex::new(None),
        }
    }

    /// The name of the org.
    #[must_use]
    pub fn name(&self) -> &OrgName {
        &self.name
    }

    /// The data directory of the org, canonical.
    #[must_use]
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// The full app router of the org.
    pub fn router(&self) -> axum::Router {
        self.router.clone()
    }

    /// The counters of the org.
    #[must_use]
    pub fn counters(&self) -> &OrgCounters {
        &self.counters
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

    /// True after the close of the org started.
    #[must_use]
    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// The HTTP requests of the org in flight.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// Keeps the task that watches the kept runtimes of the org, so that the close ends it.
    pub(crate) fn set_watcher(&self, watcher: tokio::task::AbortHandle) {
        *self.watcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(watcher);
    }

    /// The report of the org in the state `state`.
    pub(crate) fn report(&self, state: OrgState) -> OrgReport {
        OrgReport {
            org: self.name.as_str().to_string(),
            state,
            requests: self.counters.requests.load(Ordering::SeqCst),
            request_nanos: self.counters.request_nanos.load(Ordering::SeqCst),
            sockets: self.counters.sockets.load(Ordering::SeqCst),
            listener_conns: self.counters.listener_conns.load(Ordering::SeqCst),
            last_activity_ms: self.counters.last_activity_ms.load(Ordering::SeqCst),
            kept_runtimes: self.kept(),
            memory_mb: self.need_mb,
        }
    }

    /// Marks the org closing and closes its instance in order with `close_code` for its sync sockets. A second call does
    /// nothing. The kept runtimes of the org stay in the total of the shard.
    ///
    /// # Errors
    ///
    /// A stop that failed (`StopError`): after it the data directory must not open again in the process (ruling 10).
    pub(crate) async fn close(&self, close_code: u16) -> Result<(), StopError> {
        self.closing.store(true, Ordering::SeqCst);
        if let Some(watcher) = self.watcher.lock().unwrap_or_else(PoisonError::into_inner).take() {
            watcher.abort();
        }
        let instance = self.instance.lock().unwrap_or_else(PoisonError::into_inner).take();
        let closed = match instance {
            Some(instance) => instance.close(close_code).await,
            None => Ok(()),
        };
        // A runtime that the close kept counts too: the watcher ended before the close.
        self.tally.flush();
        closed
    }
}
