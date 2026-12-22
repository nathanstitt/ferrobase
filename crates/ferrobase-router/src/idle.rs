//! The idle close (park) of the orgs and the stop of empty shards (plan 9-2, ruling 15).
//!
//! Every [`SWEEP_EVERY`] on the router's timer the sweep reads `GET /shard/orgs` of each running shard. An org whose
//! report has the state `open`, no sync socket, no listener connection, and a `lastActivityMs` (a clock time, not an
//! age) at or before `now - idleMinutes` of its plan goes to [`Lifecycle::park_idle`]. That close checks again, under
//! the lock of the state of the org, that no request is in flight and that no request started after the same time: a
//! request that comes after the read of the report keeps the org open. A plan with `idleMinutes = 0` never parks.
//!
//! A shard that holds no org for `shards.idleStopMinutes` leaves the table and stops; 0 means that the router never
//! stops an empty shard.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use ferrobase_shard_protocol::{OrgReport, OrgState};
use ferrobase_sync::time::{Every, Timer, TimerError, every};

use crate::{
    lifecycle::Lifecycle,
    place::Placement,
    settings::RouterSettings,
    store::Store,
    supervise::{ShardHandle, Shards},
};

/// The time between two sweeps (ruling 15).
pub const SWEEP_EVERY: Duration = Duration::from_secs(30);

/// What one sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Swept {
    /// The orgs that it parked.
    pub parked: BTreeSet<String>,
    /// The empty shards that it stopped, by name.
    pub stopped: BTreeSet<String>,
}

/// An event of the sweep, for the tests: only a build with the feature `test-support` sends them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleEvent {
    /// The sweep read the reports of the shard `generation` and waits at the read gate.
    Read {
        /// The generation of the shard.
        generation: u64,
    },
}

/// What the sweep shares.
struct Inner {
    lifecycle: Lifecycle,
    placement: Placement,
    shards: Shards,
    store: Store,
    settings: Arc<RouterSettings>,
    timer: Arc<dyn Timer>,
    /// The time on the timer since which each running shard (by generation) holds no org.
    empty_since: Mutex<HashMap<u64, i64>>,
    #[cfg(feature = "test-support")]
    events: tokio::sync::broadcast::Sender<IdleEvent>,
    /// When set, the sweep waits for one permit after it read the reports of a shard (a test seam of K7).
    #[cfg(feature = "test-support")]
    read_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
}

/// The idle sweep of a router. A clone shares it.
#[derive(Clone)]
pub struct Idle {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Idle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Idle").finish_non_exhaustive()
    }
}

/// True when the report `report` shows no activity that keeps its org open: the state `open`, no sync socket and no
/// listener connection (an open sync socket keeps its org open, ruling 15).
fn quiet(report: &OrgReport) -> bool {
    report.state == OrgState::Open && report.sockets == 0 && report.listener_conns == 0
}

/// `minutes` in ms, saturated.
fn minutes_ms(minutes: u64) -> i64 {
    i64::try_from(minutes.saturating_mul(60_000)).unwrap_or(i64::MAX)
}

impl Idle {
    /// The sweep over the orgs of `lifecycle` in the shards of `placement`.
    #[must_use]
    pub fn new(
        lifecycle: Lifecycle,
        placement: Placement,
        shards: Shards,
        store: Store,
        settings: Arc<RouterSettings>,
        timer: Arc<dyn Timer>,
    ) -> Idle {
        let inner = Inner {
            lifecycle,
            placement,
            shards,
            store,
            settings,
            timer,
            empty_since: Mutex::new(HashMap::new()),
            #[cfg(feature = "test-support")]
            events: tokio::sync::broadcast::channel(256).0,
            #[cfg(feature = "test-support")]
            read_gate: Mutex::new(None),
        };
        Idle { inner: Arc::new(inner) }
    }

    /// Runs [`Idle::sweep`] every [`SWEEP_EVERY`] on the timer, until the drop of the returned [`Every`].
    ///
    /// # Errors
    ///
    /// None in practice: the period is not 0.
    pub fn start(&self) -> Result<Every, TimerError> {
        let idle = self.clone();
        every("idle sweep", Arc::clone(&self.inner.timer), SWEEP_EVERY, move || {
            let idle = idle.clone();
            Box::pin(async move {
                let now = idle.inner.timer.now_ms();
                let _ = idle.sweep(now).await;
            })
        })
    }

    /// The events of the sweep (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<IdleEvent> {
        self.inner.events.subscribe()
    }

    /// Sets the read gate (a test seam of K7): after it read the reports of a shard, the sweep sends
    /// [`IdleEvent::Read`] and waits for one permit.
    #[cfg(feature = "test-support")]
    pub fn read_gate(&self, gate: Arc<tokio::sync::Semaphore>) {
        *self.inner.read_gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(gate);
    }

    /// One sweep at the time `now_ms` of the router's timer: parks each idle org, and stops each shard that held no
    /// org for `shards.idleStopMinutes`. A shard that does not answer, or ends, is left for the next sweep. While the
    /// router is halted ([`Lifecycle::halted`]) it parks no org.
    pub async fn sweep(&self, now_ms: i64) -> Swept {
        let mut swept = Swept::default();
        // A directory whose give back failed goes back here too, also when its org never opens again (K3).
        self.inner.lifecycle.give_pending_now().await;
        let running = self.inner.placement.running();
        let generations: BTreeSet<u64> = running.iter().map(|(handle, _)| handle.generation).collect();
        self.empty_since().retain(|generation, _| generations.contains(generation));
        for (handle, orgs) in running {
            if orgs.is_empty() {
                if let Some(name) = self.stop_empty(&handle, now_ms).await {
                    swept.stopped.insert(name);
                }
                continue;
            }
            self.empty_since().remove(&handle.generation);
            // A park while the root helper is lost would leave the directory with the slot (ruling 40).
            if self.inner.lifecycle.halted() {
                continue;
            }
            swept.parked.extend(self.park_idle(&handle, &orgs, now_ms).await);
        }
        swept
    }

    /// The time since which each running shard holds no org.
    fn empty_since(&self) -> MutexGuard<'_, HashMap<u64, i64>> {
        self.inner.empty_since.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops the empty shard `handle` when it held no org for `shards.idleStopMinutes`; gives its name then.
    async fn stop_empty(&self, handle: &ShardHandle, now_ms: i64) -> Option<String> {
        let minutes = self.inner.settings.shards.idle_stop_minutes;
        let since = *self.empty_since().entry(handle.generation).or_insert(now_ms);
        if minutes == 0 || now_ms.saturating_sub(since) < minutes_ms(minutes) {
            return None;
        }
        // An org that came since the read keeps the shard: the take checks under the lock of the table.
        let empty = self.inner.placement.take_empty(handle.generation)?;
        self.empty_since().remove(&handle.generation);
        tracing::info!(shard = %empty.name, idle_stop_minutes = minutes, "a shard held no org for its idle time; it stops");
        self.inner.shards.stop(&empty).await;
        Some(empty.name)
    }

    /// Parks each idle org of the shard `handle`, which holds `orgs` in the table; gives the parked orgs.
    async fn park_idle(&self, handle: &ShardHandle, orgs: &BTreeSet<String>, now_ms: i64) -> Vec<String> {
        let client = handle.client(Arc::clone(&self.inner.timer));
        let answer = tokio::select! {
            biased;
            _ = handle.ended() => return Vec::new(),
            answer = client.orgs(|org| orgs.contains(org)) => answer,
        };
        let reports = match answer {
            Ok(answer) => answer.orgs,
            Err(error) => {
                tracing::warn!(shard = %handle.name, error = %error, "the orgs of a shard cannot be read; the sweep tries again later");
                return Vec::new();
            }
        };
        #[cfg(feature = "test-support")]
        self.wait_read_gate(handle.generation).await;
        let mut parked = Vec::new();
        for report in reports.iter().filter(|report| quiet(report)) {
            let Some(idle_minutes) = self.idle_minutes(&report.org).await else { continue };
            let before_ms = now_ms.saturating_sub(minutes_ms(idle_minutes));
            if i64::try_from(report.last_activity_ms).unwrap_or(i64::MAX) > before_ms {
                continue;
            }
            // Task 9 adds the backup before the park here (ruling 22).
            match self.inner.lifecycle.park_idle(&report.org, handle.generation, before_ms).await {
                Ok(true) => {
                    tracing::info!(org = %report.org, shard = %handle.name, idle_minutes, "an idle org was parked");
                    parked.push(report.org.clone());
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(org = %report.org, shard = %handle.name, error = %error, "the park of an idle org failed; the sweep tries again later");
                }
            }
        }
        parked
    }

    /// The `idleMinutes` of the plan of the org `slug`; `None` for 0 ("never park"), or when the org or its plan is
    /// not known.
    async fn idle_minutes(&self, slug: &str) -> Option<u64> {
        let row = match self.inner.store.org_by_slug(slug).await {
            Ok(Some(row)) => row,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(org = %slug, error = %error, "the store cannot read an org for the idle sweep");
                return None;
            }
        };
        let minutes = self.inner.settings.plans.get(&row.plan)?.idle_minutes;
        (minutes > 0).then_some(minutes)
    }

    /// Waits at the read gate when a test set one (a test seam of K7).
    #[cfg(feature = "test-support")]
    async fn wait_read_gate(&self, generation: u64) {
        let gate = self.inner.read_gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(gate) = gate {
            let _ = self.inner.events.send(IdleEvent::Read { generation });
            // The test never closes the gate; a closed gate lets the sweep go on.
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        }
    }
}
