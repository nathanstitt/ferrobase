//! The runtime pool of the server code (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1, 7.4, 7.5, 8.3 and
//! 9.1). The write runtimes run the sessions of client batches, one at a time, with the guards and the hooks of one
//! batch or one transaction. The shared threads run each other top-level call (`after` runs, job steps), each call in a
//! runtime of its own, on a place of a thread (`shared.rs`). A watchdog abandons a thread that is stuck in a native loop
//! (`watchdog.rs`).
use std::num::NonZero;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use ferrobase_data::files::Files;
use ferrobase_data::{
    Authority, Busy, Database, DbError, FindQuery, HookAuthority, HookCall, HookDeadline, HookInput, HookKind, HookLimits, HookReply,
    HookSession, HookTable, HookTimer, Limit, Op, OpKind, Operation, Origin, PackageAccess, PackageName, Row, Schema, ServerCode,
    SystemTimer, TxReply, TxRequest, TxServer, User, WriteError, write_error, yjs::YjsTrigger,
};

use crate::auth_events::AppAuthEvents;
use crate::channels::AppChannels;
use crate::convert::AppConvert;
use crate::egress::{Egress, EgressSettings};
use crate::files::AppThumbs;
use crate::lease::{Lease, NoRuntime};
use crate::mail::AppMail;
use crate::package_config::{PackageConfig, PackageSecrets};
use crate::package_sessions::AppSessions;
use crate::push::AppPush;
use crate::queue::{Changes, Grant, Kind, Queue};
use crate::registries::Catalogue;
use crate::resolver::ImportTable;
use crate::runtime::PoolShares;
use crate::seed::{SeedRunInfo, SeedServices};
#[cfg(feature = "test-support")]
use crate::shared::SharedTestCounts;
use crate::shared::{self, CallError, ThreadStart, Threads, TopCall};
use crate::tokens::TokenKey;
use crate::user_reads::SchemaNames;
use crate::watchdog;
use crate::yjs::AppYjs;
use crate::{Bundle, EngineCounts, LoadError, RawRegistration, Registrations, RuntimeKind, RuntimeSettings, RuntimeThread, StackMap};
use crate::{Class, Place, RouteLookup};

/// One MiB.
const MIB: usize = 1024 * 1024;

/// The longest wait of `Pool::wait_for_counts` and `Pool::wait_for_request_for_tests`: a hang guard of the tests.
pub const WAIT_GUARD: Duration = Duration::from_secs(60);

/// The default number of server sessions for `write_runtimes` write runtimes: half of them, at least 1, and always
/// below `write_runtimes` (0 for one write runtime; the ruling of review 7 of 3a, item 6).
#[must_use]
pub fn default_server_sessions(write_runtimes: usize) -> usize {
    (write_runtimes / 2).max(1).min(write_runtimes.saturating_sub(1))
}

/// The idle runtimes of each shared thread by default (owner ruling 2 of g105), for the library and for the binary
/// (`serverCode.sharedIdleRuntimes`): a call with no idle runtime loads the whole bundle (about 55 ms for a bundle of
/// 582 KB with zod on brokkr), a call with one does not (about 1 ms).
pub const DEFAULT_IDLE_RUNTIMES: usize = 2;

/// The calls of `stream` routes at one time by default (`routes.streamCalls`): 16, the quarter of the route calls of one
/// default thread before G125. A call of a `stream` route holds its place while its body arrives, so an app's own cap
/// of held uploads must stay below it.
pub const DEFAULT_STREAM_CALLS: usize = 16;

/// The `after` runs at one time for each shared thread by default (controller ruling 1 of g105), for the library and
/// for the binary (`serverCode.afterHookConcurrency`). Each run that starts loads a runtime when no idle one is there,
/// and a load holds its thread, so few runs at one time leave the thread to routes.
///
/// The measurement at commit 9e512b8d2 (example `after_burst`, brokkr, 24 cores, 1-min load 14-19): 1,000 creates with
/// two `after` hooks each (2,000 runs), a bundle of 582 KB with zod, 3 shared threads, 2 idle runtimes, 2 runs per
/// thread, a call limit of 3 s. Empty hooks settle in 1.3 s. With each hook adding 1 to a KV counter in a transaction,
/// all 2,000 runs end well and settle in 3.4-8.8 s. The difference is mostly the time that each transaction holds the
/// single writer while the writer waits for the next request from JS.
///
/// The value 2 comes from the comparison of g105, made with the `after` dispatcher in memory that the durable rows
/// replaced: with 2 idle runtimes, 2, 4 and 8 runs per thread settled within 10 % of each other, so the smallest of
/// them stays; with no idle runtime, 192 runs at one time (the old default) failed runs.
pub const AFTER_RUNS_PER_THREAD: usize = 2;

/// The `after` runs at one time by default for `shared_threads` shared threads of `places` places each:
/// [`AFTER_RUNS_PER_THREAD`] for each thread, at most half of the places of the threads, at least 1.
#[must_use]
pub fn default_after_calls(shared_threads: usize, places: usize) -> usize {
    AFTER_RUNS_PER_THREAD.saturating_mul(shared_threads).min(shared_threads.saturating_mul(places) / 2).max(1)
}

/// The settings of a pool (spec section 13).
#[derive(Debug, Clone)]
pub struct PoolSettings {
    /// The write runtimes: the CPU cores less `shared_threads`, at least 2.
    pub write_runtimes: usize,
    /// The shared threads: a quarter of the CPU cores, at least 1.
    pub shared_threads: usize,
    /// The limits of a write runtime (128 MiB), and the load limit of each runtime, also of a call runtime (5 s).
    pub runtime: RuntimeSettings,
    /// The memory of one call on a shared thread, above the loaded size of its runtime: 16 MiB.
    pub shared_call_memory_bytes: usize,
    /// The total of the call runtimes of one shared thread: 2 GiB.
    pub shared_thread_memory_bytes: usize,
    /// The most memory that a package can give a call of one of its routes or `rpc.define` functions (`routeMemoryMb` of
    /// its manifest, `--call-memory-max-mb`): 256 MiB. The pool cuts a larger value of the bundle to it, and to the
    /// whole places of a thread, with an `error` log (ruling 16 of plan user-sql-read).
    pub call_memory_max_bytes: usize,
    /// The longest time that the JS of one call on a shared thread runs with no wait: 1 s.
    pub turn_limit: Duration,
    /// The idle runtimes of each shared thread: the runtimes of calls that ended clean that the thread keeps for the next
    /// calls. [`DEFAULT_IDLE_RUNTIMES`] (2) by default.
    pub idle_runtimes: usize,
    /// A dev and test setting (`--always-reuse-runtimes` of `dev` and `test-server`; `serve` has no such flag and no key
    /// sets it): each shared thread keeps every runtime of a call that ended clean, up to `places_of_a_thread()`, in
    /// place of `idle_runtimes`. Each shared call then gets an idle runtime when one exists, so a fault that depends on
    /// module state shows at once. An idle runtime still holds its place, and the thread drops it when a call needs room.
    /// `false` by default.
    pub always_reuse_runtimes: bool,
    /// The CPU limit of a call that uses the call limit (a route that is not a `stream` route, a function, a function
    /// rule of a channel, an `after` run, a job run): 10 s.
    pub call_limit: Duration,
    /// The wall backstop of those calls (`--call-wall-limit-ms`, ruling 16 of g88). `None`: three call limits
    /// ([`crate::call_backstop`]).
    pub call_wall_limit: Option<Duration>,
    /// The client sessions that can wait for a write runtime: 1,000.
    pub queue_limit: usize,
    /// The longest wait of a client session for a write runtime, in wall time: 5 s.
    pub queue_wait: Duration,
    /// The write runtimes that server sessions hold at one time: half of `write_runtimes`, at least 1.
    pub server_sessions: usize,
    /// The `waiting` after runs above which the after runner logs `after_hook_backlog` (ruling 10 of g88; no run is
    /// dropped): 10,000. `JobSettings::for_after` reads it.
    pub after_backlog: usize,
    /// The `after` runs at one time: 2 for each shared thread ([`AFTER_RUNS_PER_THREAD`]), at most half of the places of
    /// the shared threads, at least 1 ([`default_after_calls`]).
    pub after_calls: usize,
    /// The route calls at one time: half of the places of the shared threads, at least 1. A thread whose runtimes have a
    /// large loaded size gives fewer places, so the cap at run time is also at most half of the places that the threads
    /// give then: `after` runs and jobs keep the other half.
    pub route_calls: usize,
    /// The calls of `stream` routes at one time ([`DEFAULT_STREAM_CALLS`]); at run time at most the route cap. A call of
    /// a `stream` route holds its place while its body arrives.
    pub stream_calls: usize,
    /// The registry calls at one time: a quarter of the places of the shared threads, at least 1. Route calls and registry
    /// calls together hold at most `route_calls`, so the other half of the places stays free for `after` runs and jobs,
    /// each up to its own limit.
    pub registry_calls: usize,
    /// The longest wait of one function entry for a place: 5 s; then the entry is `EntryOutcome::Busy`.
    pub registry_wait: Duration,
    /// The listener calls at one time (`listeners.calls`): a quarter of the places of the shared threads, at least 1. Route
    /// calls, registry calls and listener calls together hold at most `route_calls` (plan 3c-2, ruling 11).
    pub listener_calls: usize,
    /// The longest wait of one listener call for a place (`listeners.waitMs`): 5 s; then the call is
    /// `ListenerCallFailure::Busy`.
    pub listener_wait: Duration,
    /// `guard` is the limit of the guards of one op; `transaction` is the limit of the guards of one batch.
    pub guard_limits: HookLimits,
    /// The limits of `fetch`: the open ranges, the fetches of one call, the connections of the process.
    pub egress: EgressSettings,
    /// The registries that the embedder declares (part 3c-1): the binary gives the core registry `ferrobase.audit`
    /// ([`crate::audit::AUDIT_DECL`]) and those of its Rust packages. Empty by default.
    pub registries: Catalogue,
    /// The resolved settings of each package (plan 4b, ruling 15). Empty by default.
    pub package_config: Arc<PackageConfig>,
    /// The seed source of a seed run (plan 4d, ruling 2): when set, `Date`, `newId()`, `Math.random()` and
    /// `crypto.getRandomValues()` of each call read it. `None` by default: the system is the source.
    pub seed: Option<Arc<ferrobase_data::seed::SeedSource>>,
    /// True for the pool of a fresh seed run (plan 4d, ruling 32): the pool gives at most one place at a time over all
    /// classes, and an `after` run that a commit queues waits in commit order until no call runs. `false` by default.
    pub serial: bool,
    /// The turn limit of a seed call (ruling 46); `None` keeps `turn_limit`.
    pub seed_turn_limit: Option<Duration>,
    /// Set only for the seed pool of an in-place run, whose database keeps the clock of the system (plan 4d, Task 6): the
    /// calls of the pool then read the seed time, and a wait of `n` ms of seed time ends after `n` ms of this inner clock
    /// (the timers of an `after` run or a job of the seed pool end at their time and not at once). `None` by default:
    /// the calls use the clock of the database, which is the seed clock in a fresh run.
    pub seed_timers: Option<SeedTimers>,
    /// The counts of the start of the server that the pool belongs to (ruling 6 of plan 9-0): the threads that the host
    /// abandoned and the runtimes that it kept aside. Each pool of one start gets the same value. A new value by
    /// default.
    pub counts: Arc<EngineCounts>,
    /// The public URL of the server (`http.publicUrl`): `publicUrl()` of server code, and the site that a listed frame
    /// origin must not have. `None` by default: each listed origin is then refused.
    pub public_url: Option<url::Url>,
    /// True for the pools of `dev` and `test-server`: a refused frame origin is an `error` line, not a `warn` line.
    pub development: bool,
}

/// The inner clock of [`PoolSettings::seed_timers`].
#[derive(Clone)]
pub struct SeedTimers(pub Arc<dyn ferrobase_data::Clock>);

impl std::fmt::Debug for SeedTimers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SeedTimers").finish_non_exhaustive()
    }
}

impl Default for PoolSettings {
    fn default() -> PoolSettings {
        let cores = std::thread::available_parallelism().map_or(2, NonZero::get);
        let shared_threads = (cores / 4).max(1);
        let write_runtimes = cores.saturating_sub(shared_threads).max(2);
        let mut settings = PoolSettings {
            write_runtimes,
            shared_threads,
            runtime: RuntimeSettings::default(),
            shared_call_memory_bytes: 16 * MIB,
            shared_thread_memory_bytes: 2048 * MIB,
            call_memory_max_bytes: 256 * MIB,
            turn_limit: Duration::from_secs(1),
            idle_runtimes: DEFAULT_IDLE_RUNTIMES,
            always_reuse_runtimes: false,
            call_limit: Duration::from_secs(10),
            call_wall_limit: None,
            queue_limit: 1000,
            queue_wait: Duration::from_secs(5),
            server_sessions: default_server_sessions(write_runtimes),
            after_backlog: 10_000,
            after_calls: 1,
            route_calls: 1,
            stream_calls: DEFAULT_STREAM_CALLS,
            registry_calls: 1,
            registry_wait: Duration::from_secs(5),
            listener_calls: 1,
            listener_wait: Duration::from_secs(5),
            guard_limits: HookLimits::default(),
            egress: EgressSettings::default(),
            registries: Catalogue::empty(),
            package_config: Arc::new(PackageConfig::default()),
            seed: None,
            serial: false,
            seed_turn_limit: None,
            seed_timers: None,
            counts: EngineCounts::new(),
            public_url: None,
            development: false,
        };
        settings.after_calls = default_after_calls(settings.shared_threads, settings.places_of_a_thread());
        settings.route_calls = settings.half_of_the_places();
        settings.registry_calls = settings.quarter_of_the_places();
        settings.listener_calls = settings.quarter_of_the_places();
        settings
    }
}

impl PoolSettings {
    /// The calls of `stream` routes at one time: `stream_calls`, at most `route_calls`, at least 1. At run time the threads
    /// take the lower of this value and the route cap minus 1, and 1 at a route cap of 1 (`stream_cap_of`).
    #[must_use]
    pub fn stream_route_calls(&self) -> usize {
        self.stream_calls.min(self.route_calls).max(1)
    }

    /// The registry calls at one time by default: a quarter of the places of the shared threads, at least 1.
    #[must_use]
    pub fn quarter_of_the_places(&self) -> usize {
        (self.shared_threads.saturating_mul(self.places_of_a_thread()) / 4).max(1)
    }

    /// Half of the places of the shared threads, at least 1: the default of `route_calls`, and the most of the default of
    /// `after_calls`.
    #[must_use]
    pub fn half_of_the_places(&self) -> usize {
        (self.shared_threads.saturating_mul(self.places_of_a_thread()) / 2).max(1)
    }

    /// The places of one shared thread (`places_in`; 102 with the defaults). A thread gives fewer places at one time
    /// when the loaded size of its runtimes does not leave room for them.
    #[must_use]
    pub fn places_of_a_thread(&self) -> usize {
        places_in(self.shared_thread_memory_bytes, self.shared_call_memory_bytes)
    }

    /// The idle runtimes that each shared thread keeps: every place with `always_reuse_runtimes`, else `idle_runtimes`.
    #[must_use]
    pub fn kept_runtimes(&self) -> usize {
        if self.always_reuse_runtimes { self.places_of_a_thread() } else { self.idle_runtimes }
    }

    /// The settings that cannot work, as the text of `PoolError::Settings`.
    fn refusal(&self) -> Option<String> {
        if self.write_runtimes == 0 {
            return Some("write_runtimes is 0: the sessions of client batches need at least one write runtime".to_string());
        }
        // One write runtime always stays free of server sessions, for the sessions of client batches. 0 server sessions
        // is allowed: a write with hooks of a call on a shared thread then gets `server_busy` (the ruling of review 7
        // of 3a, item 6).
        if self.server_sessions >= self.write_runtimes {
            return Some(format!(
                "server_sessions ({}) is not below write_runtimes ({}): one write runtime must stay free for the writes of clients",
                self.server_sessions, self.write_runtimes
            ));
        }
        if self.egress.per_call == 0 || self.egress.connections == 0 {
            return Some("fetch_calls and fetch_connections must be above 0: no fetch could ever start".to_string());
        }
        if self.registry_calls == 0 {
            return Some("registry_calls is 0: no function entry of a registry could ever get a place".to_string());
        }
        if self.listener_calls == 0 {
            return Some("listener_calls is 0: no call of a listener could ever get a place".to_string());
        }
        // QuickJS takes a limit of 0 as no limit, and `read_memory` then gives the reads no default byte bound.
        for (name, bytes) in [
            ("runtime.memory_bytes", self.runtime.memory_bytes),
            ("runtime.loaded_memory_max_bytes", self.runtime.loaded_memory_max_bytes),
            ("shared_call_memory_bytes", self.shared_call_memory_bytes),
        ] {
            if bytes == 0 {
                return Some(format!("{name} is 0: it would give the code no memory limit and its reads no byte bound"));
            }
        }
        if self.shared_threads > 0 && self.places_of_a_thread() == 0 {
            return Some(format!(
                "shared_thread_memory_bytes ({}) is below shared_call_memory_bytes ({}): a shared thread has no place for a call",
                self.shared_thread_memory_bytes, self.shared_call_memory_bytes
            ));
        }
        None
    }
}

/// Why a pool did not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PoolError {
    /// The load of the bundle failed, or its table is refused.
    #[error(transparent)]
    Load(#[from] LoadError),
    /// A thread of the pool did not start.
    #[error("a thread of the pool did not start: {0}")]
    Spawn(std::io::Error),
    /// Settings that cannot work; the text names them.
    #[error("the settings of the pool cannot work: {0}")]
    Settings(String),
    /// A swap whose packages or peers differ from the running ones: the record layer of the writer keeps the set of the
    /// start, so one set must serve until a new start.
    #[error("the installed packages or their peers changed: a change of the peers needs a start")]
    PeersChanged,
}

impl PoolError {
    /// The stable code of the error, for the log and for a test: the code of a load error, `spawn` or `settings`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            PoolError::Load(error) => error.code(),
            PoolError::Spawn(_) => "spawn",
            PoolError::Settings(_) => "settings",
            PoolError::PeersChanged => "peers_changed",
        }
    }
}

/// What the consumer of a test `Outgoing` sees next (`Pool::outgoing_event_for_tests`).
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingEvent {
    /// A chunk of the body.
    Chunk(Vec<u8>),
    /// The body ended complete: its writer wrote the end.
    Complete,
    /// The body was cut: its writer aborted or did not end it.
    Cut,
    /// Nothing came in [`WAIT_GUARD`].
    Waiting,
}

/// The state of the pool, for tests and for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PoolCounts {
    /// The write runtimes that no session holds.
    pub free_write: usize,
    /// The client sessions in the queue.
    pub waiting_sessions: usize,
    /// The write runtimes that server sessions hold (Task 12D).
    pub server_sessions: usize,
    /// The server sessions that wait (Task 12D).
    pub waiting_server_sessions: usize,
    /// The calls that hold a place (Task 12C).
    pub shared_calls: usize,
    /// The calls that wait for a place (Task 12C).
    pub waiting_calls: usize,
    /// The recreations of the write runtimes, with the new threads of slots whose thread ended.
    pub write_recreations: u64,
    /// The shared threads that were started again (Task 12C).
    pub shared_recreations: u64,
    /// The threads that this pool ever abandoned (Task 12C). A thread that ends later by itself stays counted.
    pub abandoned: usize,
    /// The write runtimes of old generations that live: a lease holds each one (plan 2, Task 7).
    pub old_write: usize,
    /// The shared threads of old generations that live: each one has a call that did not end (plan 2, Task 7).
    pub old_shared: usize,
}

/// One generation of the server code (spec 7.6): a bundle, its table and its source map. The slots of the write
/// runtimes and of the shared threads that loaded it name it; a call uses the generation of its runtime.
pub(crate) struct Generation {
    /// 0 at the start of the pool; one more at each swap.
    pub(crate) number: u64,
    /// The bundle, for the start of a new thread in a dead slot of this generation.
    pub(crate) bundle: Arc<Bundle>,
    /// The import table of `bundle`.
    pub(crate) imports: Arc<ImportTable>,
    /// The raw table of the first load: each new thread of the generation must give the same.
    pub(crate) table: Vec<RawRegistration>,
    /// The source map of the bundle, read one time; `None` for a bundle with no map.
    pub(crate) stacks: Option<Arc<StackMap>>,
    /// The checked table.
    pub(crate) registrations: Arc<Registrations>,
    /// The installed packages and the peers of each: what a call of a package can address.
    pub(crate) access: Arc<PackageAccess>,
    /// The capabilities of each package, from the bundle. A swap may change them (plan 4f, ruling 9).
    pub(crate) grants: Arc<ferrobase_data::PackageGrants>,
    /// The holds on the generation: each write lease of it and each matched route request (`RouteHold`). An old shared
    /// thread of the generation ends only when it has no call and the generation has no hold.
    pub(crate) holds: AtomicUsize,
}

/// A hold on a generation (`Generation::holds`) for a matched route request: until it is dropped, the threads of the
/// generation stay, even when a swap makes it old and they are idle.
pub struct RouteHold {
    shared: Arc<Shared>,
    generation: Arc<Generation>,
}

impl RouteHold {
    /// The number of the generation that is held.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.number
    }

    /// The table of the held generation.
    pub(crate) fn registrations(&self) -> Arc<Registrations> {
        self.generation.registrations.clone()
    }

    /// The build id of the bundle of the held generation.
    pub(crate) fn build_id(&self) -> &str {
        self.generation.build_id()
    }
}

impl std::fmt::Debug for RouteHold {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RouteHold").field("generation", &self.generation.number).finish()
    }
}

impl PartialEq for RouteHold {
    fn eq(&self, other: &RouteHold) -> bool {
        self.generation.number == other.generation.number
    }
}

impl Drop for RouteHold {
    fn drop(&mut self) {
        self.shared.release(&self.generation);
    }
}

impl Generation {
    /// `stack` mapped through the source map of the bundle (spec 12.3).
    pub(crate) fn map_stack(&self, stack: &str) -> String {
        crate::stack::map_stack(self.stacks.as_deref(), stack)
    }

    /// The build id of the bundle, for the spans of the calls.
    pub(crate) fn build_id(&self) -> &str {
        &self.bundle.build_id
    }

    /// The package of the registration that `target` names: the package of the call (ruling 5 of plan 4a-2).
    pub(crate) fn package_of(&self, target: crate::CallTarget) -> Option<PackageName> {
        self.registrations.package_of(target.parts().1).cloned()
    }
}

/// The answer of a `Message::Prepare` for the take that waits for it (`Pool::prepare`): `Some(true)` when the runtime
/// is ready, `Some(false)` when its load failed, `None` when the thread dropped the reply with no answer (it ended).
/// Each change wakes the waits of the pool.
struct PrepareAnswer {
    answer: Arc<Mutex<Option<Option<bool>>>>,
    changes: Arc<Changes>,
}

impl PrepareAnswer {
    /// Keeps the first answer, and wakes the waits.
    fn give(&self, ready: Option<bool>) {
        let mut answer = self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        if answer.is_none() {
            *answer = Some(ready);
        }
        drop(answer);
        self.changes.bump();
    }
}

impl Drop for PrepareAnswer {
    fn drop(&mut self) {
        self.give(None);
    }
}

/// What a write of server code needs a session for.
#[derive(Debug, Clone, Copy)]
pub enum SessionFor<'a> {
    /// One record write: a session only when a client batch of these ops gets one.
    Write(&'a [Op]),
    /// An explicit transaction: a session when the bundle has a guard, a `before` hook or a `beforeCommit` hook.
    Transaction,
}

/// What the pool and its leases share.
pub(crate) struct Shared {
    /// The slots of the write runtimes and the sessions that wait. Each write thread holds a weak reference to it, for
    /// its settle wake.
    pub(crate) queue: Arc<Queue>,
    /// The clock of the deadlines of the calls.
    pub(crate) timer: Arc<dyn HookTimer>,
    /// The id of the next call; an id is not used again in the pool.
    next_call: AtomicU64,
    /// The current generation: each new lease and place takes it. Its lock is held while a swap installs a new
    /// generation (the last step of `Pool::swap_then`), and while the pool publishes the `after` hooks of a generation.
    current: Mutex<Arc<Generation>>,
    /// Each generation that was loaded, as a weak reference: the route memory of a call finds the bundle of its
    /// generation here (`Pool::route_memory_of`), and `Pool::kept_for_tests` counts those that live. A swap drops the
    /// entries of generations that are gone.
    generations: Mutex<Vec<Weak<Generation>>>,
    /// The limits of a write runtime. Its memory limit also bounds the reads of a lease (`Lease::serve`).
    pub(crate) runtime: RuntimeSettings,
    /// The settings of the packages: each runtime that restarts reads them (`config.get`).
    pub(crate) package_config: Arc<PackageConfig>,
    /// The seed source of the pool: each runtime that restarts gets it.
    pub(crate) seed: Option<Arc<ferrobase_data::seed::SeedSource>>,
    /// The counts of the start of the server: each runtime that restarts gets them.
    pub(crate) counts: Arc<EngineCounts>,
    /// The schema names of the pool (ruling 1 of plan user-sql-read): each runtime that restarts gets them. The schema
    /// and the peers of a pool do not change in its life.
    pub(crate) schema_names: Arc<SchemaNames>,
    /// The public URL of the server: each runtime that restarts gets it.
    public_url: Option<Arc<url::Url>>,
    /// The turn limit of a seed call (`PoolSettings::seed_turn_limit`).
    pub(crate) seed_turn_limit: Option<Duration>,
    /// The longest hold of the writer by a call of a shared thread, from its start on the pool's timer: the wall
    /// backstop of a transaction of the pool (`PoolSettings::guard_limits`, `HookLimits::transaction_wall`; G107,
    /// ruling R18, and G112).
    pub(crate) writer_hold: Duration,
    /// True while the one call of a serial pool waits for time only and its thread is parked (`Pool::stalled`).
    pub(crate) stalled: tokio::sync::watch::Sender<bool>,
    /// The subscriber of the log of the pool's threads: the one of the thread that started the pool.
    pub(crate) dispatch: tracing::Dispatch,
    /// The client sessions that can wait.
    pub(crate) queue_limit: usize,
    /// The longest wait of a client session.
    queue_wait: Duration,
    /// The shared threads.
    pub(crate) threads: Threads,
    /// The changes of the state of the pool, for `wait_for_counts`.
    pub(crate) changes: Arc<Changes>,
    /// Wakes the watchdog: at each start of a turn of a thread of the pool, at a new thread, and at the drop.
    pub(crate) watch: Arc<tokio::sync::Notify>,
    /// The number of the current generation, set after each swap (`Pool::swapped`): the scheduler of the cron waits on it.
    swaps: tokio::sync::watch::Sender<u64>,
    /// True after the drop of the pool: the watchdog ends.
    pub(crate) stopped: AtomicBool,
    /// The pool, for the primitives of the calls on the shared threads (the server sessions, the guards and the
    /// database). Weak: a call does not keep the pool alive.
    pub(crate) pool: OnceLock<Weak<Pool>>,
    /// The HTTP client of `fetch` and its limits: one for the pool.
    pub(crate) egress: Arc<Egress>,
    /// The pauses of the watchdog that a test asked for (`Pool::pause_watchdog_for_tests`).
    #[cfg(feature = "test-support")]
    pub(crate) watchdog_pause: Mutex<Option<Arc<watchdog::Pause>>>,
}

/// A failed load with the stack of its throw mapped through `map`.
fn mapped_load_error(error: LoadError, map: Option<&StackMap>) -> LoadError {
    match error {
        LoadError::Bundle(text) => LoadError::Bundle(crate::stack::map_stack(map, &text)),
        LoadError::Package { package, error } => LoadError::Package { package, error: Box::new(mapped_load_error(*error, map)) },
        other => other,
    }
}

impl Shared {
    /// A new call id.
    pub(crate) fn call_id(&self) -> u64 {
        self.next_call.fetch_add(1, Ordering::Relaxed)
    }

    /// The current generation.
    pub(crate) fn current(&self) -> Arc<Generation> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The lock of the current generation: while it is held no swap installs a new one.
    pub(crate) fn current_locked(&self) -> MutexGuard<'_, Arc<Generation>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The generation with the number `number`, while something still holds it.
    pub(crate) fn generation_of(&self, number: u64) -> Option<Arc<Generation>> {
        let generations = self.generations.lock().unwrap_or_else(PoisonError::into_inner);
        generations.iter().filter_map(Weak::upgrade).find(|generation| generation.number == number)
    }

    /// Adds `generation` to the generations of the pool, and drops the entries of those that are gone.
    fn register(&self, generation: &Arc<Generation>) {
        let mut generations = self.generations.lock().unwrap_or_else(PoisonError::into_inner);
        generations.retain(|weak| weak.strong_count() > 0);
        generations.push(Arc::downgrade(generation));
    }

    /// Counts one hold on `generation` (`Generation::holds`).
    pub(crate) fn hold(generation: &Generation) {
        generation.holds.fetch_add(1, Ordering::SeqCst);
    }

    /// Ends one hold on `generation`. The last hold of an old generation ends each of its shared threads that has no
    /// call (on a helper thread).
    pub(crate) fn release(&self, generation: &Generation) {
        if generation.holds.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        // Read after the count: a swap that makes the generation old after this read sees the count at 0 itself.
        if self.current().number == generation.number {
            return;
        }
        for thread in self.threads.end_idle(generation.number) {
            shared::drop_later(self, thread);
        }
        self.changes.bump();
    }

    /// Starts a new write thread of `generation` for a dead slot. Its table must be the table of the generation.
    fn restart(&self, generation: &Generation) -> Result<RuntimeThread, LoadError> {
        let (thread, raw) = tracing::dispatcher::with_default(&self.dispatch, || {
            RuntimeThread::start_mapped(
                &self.runtime,
                RuntimeKind::Write,
                self.timer.clone(),
                generation.stacks.clone(),
                self.shares(generation),
            )
        })?;
        if !same_table(&raw, &generation.table) {
            return Err(LoadError::RegistrationDiffers);
        }
        thread.on_turn(self.watch.clone());
        Ok(thread)
    }

    /// What each thread of the pool gets at its start: a restarted thread gets the same as the first one.
    pub(crate) fn shares(&self, generation: &Generation) -> PoolShares {
        PoolShares {
            bundle: generation.bundle.clone(),
            imports: generation.imports.clone(),
            package_config: self.package_config.clone(),
            seed: self.seed.clone(),
            counts: self.counts.clone(),
            schema_names: self.schema_names.clone(),
            public_url: self.public_url.clone(),
        }
    }
}

/// The threads of a new generation and the generation, before they serve a call.
struct Loaded {
    write: Vec<RuntimeThread>,
    shared: Vec<RuntimeThread>,
    generation: Arc<Generation>,
}

/// The memory that one runtime of a call can hold: its loaded size, the call memory, and the growth cap (a quarter of
/// the call memory; G125).
#[must_use]
pub fn place_bytes(loaded: usize, call_memory: usize) -> usize {
    loaded.saturating_add(call_memory).saturating_add(call_memory / 4)
}

/// The places of a shared thread of `thread_memory` bytes before the loaded size is known: one for each
/// `place_bytes(0, call_memory)`, and at least 1 when the thread holds the memory of one call. 0 when it does not.
#[must_use]
pub fn places_in(thread_memory: usize, call_memory: usize) -> usize {
    if call_memory == 0 || thread_memory < call_memory {
        return 0;
    }
    (thread_memory / place_bytes(0, call_memory)).max(1)
}

/// The places that a shared thread of `thread_memory` bytes gives at one time when its runtimes have `loaded` bytes:
/// each place holds the loaded size, the growth cap and the call memory (`place_bytes`, G125). At least 1, and at most
/// `places` (the places of a thread before the loaded size is known).
#[must_use]
pub fn places_at(thread_memory: usize, loaded: usize, call_memory: usize, places: usize) -> usize {
    (thread_memory / place_bytes(loaded, call_memory).max(1)).clamp(1, places.max(1))
}

/// The route cap of `places` places: `route_calls`, and at most half of the places. 2 or 3 places give 2, so that a held
/// `stream` call leaves a place for a normal route. At least 1.
#[must_use]
pub fn route_cap_of(route_calls: usize, places: usize) -> usize {
    route_calls.min((places / 2).max(places.min(2))).max(1)
}

/// The stream cap at the route cap `route_cap`: `stream_calls`, at most one less than the route cap, so that a normal
/// route always keeps a place. 1 at a route cap of 1: then a held `stream` call takes the only route place.
#[must_use]
pub fn stream_cap_of(stream_calls: usize, route_cap: usize) -> usize {
    if route_cap > 1 { stream_calls.min(route_cap - 1) } else { 1 }
}

/// Whether the `stream` calls of a package can run on a pool: the places of one call, and the caps that admit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFit {
    /// The places of one call of the package (its `routeMemoryMb`, cut as the pool cuts it).
    pub weight: usize,
    /// The stream cap (`stream_cap_of`).
    pub stream_cap: usize,
    /// The route cap (`route_cap_of`).
    pub route_cap: usize,
    /// The places of all the shared threads.
    pub places: usize,
}

impl StreamFit {
    /// False when each `stream` call of the package gets 503: its weight is above the stream cap while the route cap is
    /// above 1. At a route cap of 1, a call larger than the cap runs alone.
    #[must_use]
    pub fn servable(&self) -> bool {
        self.route_cap <= 1 || self.weight <= self.stream_cap
    }
}

impl PoolSettings {
    /// The fit of the `stream` calls of a package whose route calls have `memory` bytes, when the shared threads give
    /// `places` places in all.
    #[must_use]
    pub fn stream_fit(&self, memory: usize, places: usize) -> StreamFit {
        let memory = memory.min(route_memory_ceiling(self)).max(self.shared_call_memory_bytes);
        let route_cap = route_cap_of(self.route_calls, places);
        StreamFit {
            weight: crate::call::places_of(memory, self.shared_call_memory_bytes),
            stream_cap: stream_cap_of(self.stream_route_calls(), route_cap),
            route_cap,
            places,
        }
    }

    /// The places of all the shared threads when their runtimes have `loaded` bytes (`places_at`).
    #[must_use]
    pub fn places_at_loaded(&self, loaded: usize) -> usize {
        let one = places_at(self.shared_thread_memory_bytes, loaded, self.shared_call_memory_bytes, self.places_of_a_thread());
        // `places_in` gives 0 for a thread below the memory of one call (or a call memory of 0), and `places_at` gives at
        // least 1: such a thread has no place.
        if self.places_of_a_thread() == 0 { 0 } else { one.saturating_mul(self.shared_threads) }
    }
}

/// Writes one `warn` line for each package of `bundle` that has a `stream` route that cannot run on the threads
/// `shared` (`StreamFit::servable`): each call of such a route gets 503. The places count the loaded size of each thread.
fn warn_unservable_streams(bundle: &Bundle, routes: &Registrations, shared: &[RuntimeThread], settings: &PoolSettings) {
    let places: usize = shared
        .iter()
        .map(|thread| {
            places_at(
                settings.shared_thread_memory_bytes,
                thread.loaded_bytes(),
                settings.shared_call_memory_bytes,
                settings.places_of_a_thread(),
            )
        })
        .sum();
    for (package, memory) in &bundle.route_memory {
        let has_stream = routes.routes.get(package).is_some_and(crate::routes::RouteTable::has_stream);
        let fit = settings.stream_fit(*memory, places);
        if has_stream && !fit.servable() {
            tracing::warn!(
                package = %package,
                weight = fit.weight,
                stream_cap = fit.stream_cap,
                route_cap = fit.route_cap,
                places = fit.places,
                "stream_routes_unservable: a call of a stream route of the package takes more places (routeMemoryMb) than the stream cap; each call of its stream routes gets 503"
            );
        }
    }
}

/// A shared thread has the load limits of each runtime and the call memory of a shared call.
fn shared_start(settings: &PoolSettings) -> ThreadStart {
    ThreadStart {
        settings: RuntimeSettings { memory_bytes: settings.shared_call_memory_bytes, ..settings.runtime },
        kind: RuntimeKind::Shared {
            calls: settings.places_of_a_thread(),
            call_memory_bytes: settings.shared_call_memory_bytes,
            turn_limit: settings.turn_limit,
            idle_runtimes: settings.kept_runtimes(),
        },
    }
}

/// The most memory of the call of a route of `settings`: `call_memory_max_bytes`, at most the memory of the whole places
/// of a thread (a call takes whole places, and must fit one thread) and at least the memory of a call.
pub(crate) fn route_memory_ceiling(settings: &PoolSettings) -> usize {
    let whole_places = settings.places_of_a_thread().saturating_mul(settings.shared_call_memory_bytes);
    settings.call_memory_max_bytes.min(whole_places).max(settings.shared_call_memory_bytes)
}

/// Cuts each route memory of `bundle` above [`route_memory_ceiling`] to it, with one `error` line for each package (ruling
/// 16 of plan user-sql-read: fail closed, and the server still starts after the operator lowers the maximum). A value
/// below the memory of a call is raised to it: a route call never gets less than any other call.
fn cut_route_memory(bundle: &mut Bundle, settings: &PoolSettings) {
    let ceiling = route_memory_ceiling(settings);
    for (package, memory) in &mut bundle.route_memory {
        if *memory > ceiling {
            tracing::error!(
                package = %package,
                asked_bytes = *memory,
                given_bytes = ceiling,
                "route_memory_cut: the package asks more memory for the calls of its routes and rpc functions than --call-memory-max-mb allows; those calls get the maximum"
            );
            *memory = ceiling;
        }
        *memory = (*memory).max(settings.shared_call_memory_bytes);
    }
}

/// Loads `bundle` into the write runtimes and the shared threads of `settings`, as the generation `number`, and checks
/// its table against `schema`. Each load must give the same table. A refused bundle drops each thread that it started.
fn load(
    mut bundle: Bundle,
    (schema, names): (&Schema, &Arc<SchemaNames>),
    settings: &PoolSettings,
    timer: &Arc<dyn HookTimer>,
    dispatch: &tracing::Dispatch,
    number: u64,
) -> Result<Loaded, PoolError> {
    // A bundle that names a module twice or holds an entry that is no module is refused before a thread starts.
    bundle.check()?;
    tracing::dispatcher::with_default(dispatch, || cut_route_memory(&mut bundle, settings));
    // The map is read one time for the generation; a bundle with no map (a test) or a map that is too large maps
    // nothing.
    let stacks = tracing::dispatcher::with_default(dispatch, || StackMap::of_bundle(&bundle))?.map(Arc::new);
    let shared_start = shared_start(settings);
    let bundle = Arc::new(bundle);
    let imports = Arc::new(ImportTable::of(&bundle));
    let public_url = settings.public_url.clone().map(Arc::new);
    let kinds: Vec<(RuntimeSettings, RuntimeKind)> = std::iter::repeat_n((settings.runtime, RuntimeKind::Write), settings.write_runtimes)
        .chain(std::iter::repeat_n((shared_start.settings, shared_start.kind), settings.shared_threads))
        .collect();
    let started: Vec<Result<(RuntimeThread, Vec<RawRegistration>), LoadError>> = std::thread::scope(|scope| {
        let loads: Vec<_> = kinds
            .iter()
            .map(|(runtime, kind)| {
                let (timer, kind, stacks) = (timer.clone(), *kind, stacks.clone());
                let shares = PoolShares {
                    bundle: bundle.clone(),
                    imports: imports.clone(),
                    package_config: settings.package_config.clone(),
                    seed: settings.seed.clone(),
                    counts: settings.counts.clone(),
                    schema_names: names.clone(),
                    public_url: public_url.clone(),
                };
                ferrobase_log::spawn_scoped(scope, move || {
                    tracing::dispatcher::with_default(dispatch, || RuntimeThread::start_mapped(runtime, kind, timer, stacks, shares))
                })
            })
            .collect();
        loads
            .into_iter()
            .map(|load| load.join().unwrap_or_else(|_| Err(LoadError::Thread("the start of a runtime thread panicked".to_string()))))
            .collect()
    });
    let mut threads = Vec::with_capacity(started.len());
    let mut tables = Vec::with_capacity(started.len());
    for result in started {
        let (thread, raw) = result.map_err(|error| mapped_load_error(error, stacks.as_deref()))?;
        threads.push(thread);
        tables.push(raw);
    }
    let Some(table) = tables.first().cloned() else {
        return Err(PoolError::Settings("write_runtimes is 0".to_string()));
    };
    if tables.iter().any(|raw| !same_table(raw, &table)) {
        return Err(LoadError::RegistrationDiffers.into());
    }
    // The grants are those of this bundle, at the start and at each swap: a swap may change them (plan 3c-2, ruling 8).
    let mut checked =
        Registrations::check_with(table.clone(), schema, stacks.as_deref(), &settings.registries, &bundle.access, &bundle.grants)?;
    for routes in checked.routes.values_mut() {
        routes.set_generation(number);
    }
    checked.frames.set_generation(number);
    let registrations = Arc::new(checked);
    if let Some(refusal) = sessions_refusal(settings, &registrations) {
        return Err(PoolError::Settings(refusal));
    }
    let shared = threads.split_off(settings.write_runtimes);
    tracing::dispatcher::with_default(dispatch, || warn_unservable_streams(&bundle, &registrations, &shared, settings));
    let access = Arc::new(bundle.access.clone());
    let grants = Arc::new(bundle.grants.clone());
    let generation =
        Arc::new(Generation { number, bundle, imports, table, stacks, registrations, access, grants, holds: AtomicUsize::new(0) });
    Ok(Loaded { write: threads, shared, generation })
}

/// The refusal of a bundle with a job, an `after` hook or a function registry entry when the pool has no server session (review 8 of 3a, item 3):
/// each write with hooks of such a call would get `server_busy` at once. 0 server sessions is allowed for a bundle
/// with neither.
fn sessions_refusal(settings: &PoolSettings, registrations: &Registrations) -> Option<String> {
    // A function entry of a registry writes with `ctx.db`, as a job step does.
    let needs = !registrations.jobs.is_empty()
        || !registrations.hooks.after.is_empty()
        || registrations.registries.values().flatten().any(|entry| entry.value.is_none());
    (needs && settings.server_sessions == 0).then(|| {
        format!(
            "server_sessions is 0 (--server-sessions; the default is 0 with --write-runtimes 1, now {}), and the bundle has jobs, after hooks or function registry entries, whose writes with hooks need a server session: raise --write-runtimes to 2 or more, or give --server-sessions above 0",
            settings.write_runtimes
        )
    })
}

/// The build id of the bundle of a stored step module (`Pool::run_stored_step`).
const STORED_STEP_BUILD: &str = "stored-step";

/// The id of a pool ([`Pool::set_id`]): the random id of the start of the server that made the pool, and the index of the
/// pool in that start (`serve` gives the number of the generation that the pool serves). Two starts in one process have
/// two random start ids, so their pools do not share an id (plan 9-0, Task 4); the pools of one start keep their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolId {
    /// The random id of the start.
    pub start: u64,
    /// The index of the pool in its start.
    pub index: u64,
}

impl std::fmt::Display for PoolId {
    /// The two parts: the start id as 16 hex digits, a dash, and the index (`00c0ffee00c0ffee-2`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}-{}", self.start, self.index)
    }
}

/// The key of a pool ([`Pool::key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolKey {
    /// The id that its owner gave it.
    Id(PoolId),
    /// The address of a pool with no id.
    Address(usize),
}

impl std::fmt::Display for PoolKey {
    /// The id of the pool ([`PoolId`]'s form), or `address:` and the address in hex.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PoolKey::Id(id) => id.fmt(f),
            PoolKey::Address(address) => write!(f, "address:{address:x}"),
        }
    }
}

/// The server code of an app: its registration table and its runtimes.
pub struct Pool {
    shared: Arc<Shared>,
    /// The schema that each generation's table is checked against.
    schema: Arc<Schema>,
    /// The settings of each generation's threads.
    settings: PoolSettings,
    /// Held by a swap from its load to its end: one swap at a time.
    swapping: Mutex<()>,
    guard_limits: HookLimits,
    call_limit: Duration,
    call_wall_limit: Duration,
    database: Mutex<Option<Arc<Database>>>,
    /// True while the pool publishes the `after` hooks of its current generation to its database (ruling 4 of g88): at
    /// `attach` and at each swap. `Pool::defer_after_hooks` turns it off, `Pool::publish_after_hooks` on again.
    after_hooks: AtomicBool,
    /// The key of tokens and codes (`attach_token_key`).
    token_key: Mutex<Option<Arc<dyn TokenKey>>>,
    /// The files service of `files` (`attach_files`).
    files: Mutex<Option<Arc<Files>>>,
    /// The thumbnail service of `files.get` (`attach_thumbs`).
    thumbs: Mutex<Option<Arc<dyn AppThumbs>>>,
    /// The mail service of `mail` (`attach_mail`).
    mail: Mutex<Option<Arc<dyn AppMail>>>,
    /// The channel service of `channels.publish` (`attach_channels`).
    channels: Mutex<Option<Arc<dyn AppChannels>>>,
    /// The push service of `push` (`attach_push`).
    push: Mutex<Option<Arc<dyn AppPush>>>,
    /// The convert service of `convert` (`attach_convert`).
    convert: Mutex<Option<Arc<dyn AppConvert>>>,
    /// The service of the `yjs` functions (`attach_yjs`).
    yjs: Mutex<Option<Arc<dyn AppYjs>>>,
    /// The read of the auth event log of `ctx.auth.events` (`attach_auth_events`).
    auth_events: Mutex<Option<Arc<dyn AppAuthEvents>>>,
    /// The sessions service of `codes.issue` with a proof and of `ctx.auth` (`attach_sessions`).
    sessions: Mutex<Option<Arc<dyn AppSessions>>>,
    /// The user delete of `auth.admin.remove` and `auth.removeSelf` (`attach_auth_delete`).
    auth_delete: Mutex<Option<Arc<dyn crate::auth_delete::AppAuthDelete>>>,
    /// What the seed calls need from the binary (`attach_seed`).
    seed_services: Mutex<Option<Arc<dyn SeedServices>>>,
    /// The secrets of the packages (`attach_package_secrets`).
    package_secrets: Mutex<Option<Arc<dyn PackageSecrets>>>,
    /// The scripted bytes of the next codes (`script_code_bytes_for_tests`).
    #[cfg(feature = "test-support")]
    code_bytes: Mutex<Option<std::collections::VecDeque<u8>>>,
    /// Gets the name of the thread of the drop of the pool (`drop_thread_for_tests`).
    #[cfg(feature = "test-support")]
    drop_thread: Mutex<Option<std::sync::mpsc::Sender<String>>>,
    /// The limits of registries that a test set (`set_registry_limit_for_tests`).
    #[cfg(feature = "test-support")]
    registry_limits: Mutex<std::collections::BTreeMap<String, Duration>>,
    /// The id that its owner gave the pool (`Pool::set_id`): `serve` gives the random id of its start and the number of
    /// the live generation that the pool serves, so two pools of one process do not share one (M6 of the review of Task
    /// 12 of plan 4c; plan 9-0, Task 4).
    id: OnceLock<PoolId>,
}

impl Pool {
    /// Loads `bundle` into the write runtimes and the shared threads (a shared thread loads it one time, under the
    /// memory limit of a call), checks the table against `schema`, and starts the watchdog. Each load must give the
    /// same table. `PoolError::Settings` when `shared_threads` is above 0 and
    /// `places_of_a_thread()` is 0, and when `write_runtimes` is 0.
    ///
    /// # Errors
    ///
    /// The settings cannot work; a load fails (`LoadError`); two loads give different tables
    /// (`LoadError::RegistrationDiffers`); the table is refused (`LoadError::Registration`).
    pub fn start(bundle: Bundle, schema: Arc<Schema>, settings: PoolSettings) -> Result<Arc<Pool>, PoolError> {
        Pool::start_with_timer(bundle, schema, settings, Arc::new(SystemTimer))
    }

    /// As `start`, with the clock of the deadlines and of the turns.
    ///
    /// # Errors
    ///
    /// As for `start`.
    pub fn start_with_timer(
        bundle: Bundle,
        schema: Arc<Schema>,
        settings: PoolSettings,
        timer: Arc<dyn HookTimer>,
    ) -> Result<Arc<Pool>, PoolError> {
        if let Some(refusal) = settings.refusal() {
            return Err(PoolError::Settings(refusal));
        }
        if settings.always_reuse_runtimes {
            // A seed run starts a pool of its own with the same settings (`seed` is set only there).
            tracing::info!(
                seed_pool = settings.seed.is_some(),
                "always_reuse_runtimes: each clean runtime of a shared thread is kept for the next call (a dev and test setting)"
            );
        }
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let names = Arc::new(SchemaNames::new(schema.clone(), Arc::new(bundle.access.clone()), &settings.guard_limits));
        let Loaded { write, shared: shared_threads, generation } = load(bundle, (&schema, &names), &settings, &timer, &dispatch, 0)?;
        let egress = Arc::new(Egress::new(&settings.egress)?);
        let watch = Arc::new(tokio::sync::Notify::new());
        for thread in write.iter().chain(&shared_threads) {
            thread.on_turn(watch.clone());
        }
        let changes = Arc::new(Changes::default());
        let shared = Arc::new(Shared {
            queue: Queue::new(write, &generation, settings.server_sessions, changes.clone(), watch.clone()),
            timer,
            next_call: AtomicU64::new(1),
            threads: Threads::new(
                shared_threads,
                &generation,
                (settings.places_of_a_thread(), settings.shared_thread_memory_bytes),
                (
                    settings.after_calls,
                    settings.route_calls,
                    settings.stream_route_calls(),
                    settings.registry_calls,
                    settings.listener_calls,
                ),
                settings.serial,
                shared_start(&settings),
            ),
            generations: Mutex::new(vec![Arc::downgrade(&generation)]),
            current: Mutex::new(generation),
            runtime: settings.runtime,
            package_config: settings.package_config.clone(),
            seed: settings.seed.clone(),
            counts: settings.counts.clone(),
            schema_names: names,
            public_url: settings.public_url.clone().map(Arc::new),
            seed_turn_limit: settings.seed_turn_limit,
            writer_hold: settings.guard_limits.transaction_wall(),
            stalled: tokio::sync::watch::Sender::new(false),
            dispatch,
            queue_limit: settings.queue_limit,
            queue_wait: settings.queue_wait,
            changes,
            watch,
            swaps: tokio::sync::watch::Sender::new(0),
            stopped: AtomicBool::new(false),
            pool: OnceLock::new(),
            egress,
            #[cfg(feature = "test-support")]
            watchdog_pause: Mutex::new(None),
        });
        watchdog::spawn(&shared).map_err(PoolError::Spawn)?;
        let pool = Arc::new(Pool {
            shared,
            schema,
            settings: settings.clone(),
            swapping: Mutex::new(()),
            guard_limits: settings.guard_limits,
            call_limit: settings.call_limit,
            call_wall_limit: settings.call_wall_limit.unwrap_or_else(|| crate::call_backstop(settings.call_limit)),
            database: Mutex::new(None),
            after_hooks: AtomicBool::new(true),
            token_key: Mutex::new(None),
            files: Mutex::new(None),
            thumbs: Mutex::new(None),
            mail: Mutex::new(None),
            channels: Mutex::new(None),
            push: Mutex::new(None),
            convert: Mutex::new(None),
            yjs: Mutex::new(None),
            auth_events: Mutex::new(None),
            sessions: Mutex::new(None),
            auth_delete: Mutex::new(None),
            seed_services: Mutex::new(None),
            package_secrets: Mutex::new(None),
            #[cfg(feature = "test-support")]
            code_bytes: Mutex::new(None),
            #[cfg(feature = "test-support")]
            drop_thread: Mutex::new(None),
            #[cfg(feature = "test-support")]
            registry_limits: Mutex::new(std::collections::BTreeMap::new()),
            id: OnceLock::new(),
        });
        // Set one time, here: a new `OnceLock` has no value.
        let _ = pool.shared.pool.set(Arc::downgrade(&pool));
        Ok(pool)
    }

    /// Stops the publication of the `after` hooks of this pool (ruling 4 of g88): `attach` and a swap then leave the
    /// set of the database as it is. For a pool that is not the pool of the commits of its database: the seed pool of
    /// an in-place seed run (its `after` runs belong to the pool of the backend, ruling 45), and the next pool of an
    /// operation of `serve` until its swap (`Pool::publish_after_hooks`). Call it before `attach`.
    pub fn defer_after_hooks(&self) {
        self.after_hooks.store(false, Ordering::SeqCst);
    }

    /// Makes this pool the one whose `after` hooks the commits of its database store (ruling 4 of g88): it publishes the
    /// set of its current generation now, when a database is attached, and again at each swap.
    pub fn publish_after_hooks(&self) {
        self.after_hooks.store(true, Ordering::SeqCst);
        self.send_after_hooks();
    }

    /// Sends the `after` hooks of the current generation to the attached database, under the lock of the current
    /// generation, with a new stamp of the database: a swap cannot install a newer generation between the read of the
    /// table and the send. The send does not wait for the writer (`Database::set_after_hooks`). No database, or a pool
    /// whose publication is off, sends nothing.
    fn send_after_hooks(&self) {
        let current = self.shared.current_locked();
        self.send_after_hooks_of(&current);
    }

    /// As `send_after_hooks`, for `current`, which the caller holds under the lock of the current generation.
    fn send_after_hooks_of(&self, current: &Generation) {
        if !self.after_hooks.load(Ordering::SeqCst) {
            return;
        }
        let Some(database) = self.database() else { return };
        let set = Arc::new(current.registrations.after_set());
        database.set_after_hooks(set, database.next_after_stamp());
    }

    /// Loads `bundle` into a new generation (its write runtimes and its shared threads), checks its table, and makes it
    /// the current one (spec 7.6). New calls go to it, and so does each call that waits; the calls of the old
    /// generation end there, and each old runtime ends with its last call. A refused bundle changes nothing.
    ///
    /// # Errors
    ///
    /// As for `start`: a load fails, two loads give different tables, or the table is refused.
    pub fn swap(&self, bundle: Bundle) -> Result<(), PoolError> {
        self.swap_then(bundle, || ())
    }

    /// As `swap`; `last` runs while the swap holds the lock of the current generation, after the new generation is
    /// current and before any new call can take it: the caller replaces what must change at the same moment (the web
    /// files and the build id of the hub). Nothing runs when the bundle is refused.
    ///
    /// # Errors
    ///
    /// As for `swap`.
    pub fn swap_then(&self, bundle: Bundle, last: impl FnOnce()) -> Result<(), PoolError> {
        let _one_at_a_time = self.swapping.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = &self.shared;
        let number = shared.current().number + 1;
        if *shared.current().access != bundle.access {
            return Err(PoolError::PeersChanged);
        }
        // The load holds no lock of the queue or of the shared threads: calls go on while it runs.
        let Loaded { write, shared: shared_threads, generation } =
            load(bundle, (&self.schema, &shared.schema_names), &self.settings, &shared.timer, &shared.dispatch, number)?;
        for thread in write.iter().chain(&shared_threads) {
            thread.on_turn(shared.watch.clone());
        }
        shared.register(&generation);
        let (old_write, old_shared) = {
            let mut current = shared.current.lock().unwrap_or_else(PoisonError::into_inner);
            let old_write = shared.queue.retire_and_add(write, &generation);
            let old_shared = shared.threads.retire_and_add(shared_threads, &generation);
            *current = generation;
            // Before any new call can take it: each commit after this point stores the runs of the new table.
            self.send_after_hooks_of(&current);
            last();
            (old_write, old_shared)
        };
        tracing::dispatcher::with_default(&shared.dispatch, || {
            tracing::info!(generation = number, build_id = %shared.current().build_id(), "server_code_swapped: a new generation of the server code serves the new calls");
        });
        // The old runtimes that no call holds end now, on helper threads: a drop joins its thread.
        for thread in old_write {
            shared::drop_later(shared, thread);
        }
        for thread in old_shared {
            shared::drop_later(shared, thread);
        }
        shared.threads.wake();
        shared.changes.bump();
        shared.watch.notify_one();
        shared.swaps.send_replace(number);
        Ok(())
    }

    /// The generations that something of the pool still holds (a slot, a lease, a place, a run, or the current one),
    /// and the slots of the write runtimes and of the shared threads that the pool keeps.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn kept_for_tests(&self) -> (usize, usize, usize) {
        let generations = self.shared.generations.lock().unwrap_or_else(PoisonError::into_inner);
        let live = generations.iter().filter(|weak| weak.strong_count() > 0).count();
        drop(generations);
        (live, self.shared.queue.slots_for_tests(), self.shared.threads.slots_for_tests())
    }

    /// The write runtimes and the shared threads that have a thread now: (write, shared). Both are 0 after
    /// [`Pool::retire`].
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn threads_for_tests(&self) -> (usize, usize) {
        (self.shared.queue.threads_for_tests(), self.shared.threads.threads_for_tests())
    }

    /// The number of the current generation.
    pub(crate) fn current_generation(&self) -> u64 {
        self.shared.current().number
    }

    /// The registries of the pool (`PoolSettings::registries`).
    pub(crate) fn catalogue(&self) -> &Catalogue {
        &self.settings.registries
    }

    /// A receiver that changes after each swap, with the number of the new generation. A registration table that a
    /// reader took after a change is the table of that generation or of a later one.
    #[must_use]
    pub fn swapped(&self) -> tokio::sync::watch::Receiver<u64> {
        self.shared.swaps.subscribe()
    }

    /// The idle runtimes that each shared thread of this pool keeps (`PoolSettings::kept_runtimes`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn idle_runtimes_for_tests(&self) -> usize {
        self.settings.kept_runtimes()
    }

    /// The number of the current generation (0 at the start) and its build id.
    #[must_use]
    pub fn generation(&self) -> (u64, String) {
        let current = self.shared.current();
        (current.number, current.build_id().to_string())
    }

    /// The server bundle of the current generation. A grant change swaps this bundle with other grants (plan 4f): a reload
    /// can leave the pool newer than the inputs of its owner, so the owner reads the code from the pool.
    #[must_use]
    pub fn current_bundle(&self) -> Bundle {
        Bundle::clone(&self.shared.current().bundle)
    }

    /// The build identity of the current generation.
    #[must_use]
    pub fn current_build(&self) -> ferrobase_data::BuildIdentity {
        self.shared.current().bundle.build.clone()
    }

    /// Waits for a place of `class` on a shared thread. `None` when the pool ends. With no shared thread (the setting
    /// 0, or each slot empty) it waits. The limit of the call that `Place::run` runs on the place starts at the
    /// start of `run`, not at this request.
    pub async fn place(self: &Arc<Self>, class: Class) -> Option<Place> {
        shared::place(&self.shared, class).await
    }

    /// `place`, for a call whose runtime has the memory limit `memory`: a raised caller, which holds more than one place.
    #[cfg(feature = "test-support")]
    pub async fn place_with_memory_for_tests(self: &Arc<Self>, class: Class, memory: usize) -> Option<Place> {
        match self.place_wait_with_memory(class, self.current_generation(), Some(memory)).await {
            shared::PlaceWait::Place(place) => Some(place),
            shared::PlaceWait::Closed | shared::PlaceWait::Gone | shared::PlaceWait::Refused => None,
        }
    }

    /// Runs the registered job `job` as a top-level call on a shared thread, with the limit `settings.call_limit`.
    /// The function gets `{ payload: <input>, job: { id: null, name: <job>, attempt: 1 }, db }`; `input` is JSON text.
    /// The call is not a job run: it has no job id, and its writes have no key. A name that is not a registered job
    /// gives `CallError::UnknownJob`, and so does a name that two packages define (use `run_package_for_tests`).
    ///
    /// # Errors
    ///
    /// As for `Place::run`; `CallError::Recreated("thread_ended")` when the pool ends before the call gets a place.
    #[cfg(feature = "test-support")]
    pub async fn run_for_tests(self: &Arc<Self>, job: &str, input: &str) -> Result<String, CallError> {
        self.run_test_call((None, None), job, input).await
    }

    /// `run_for_tests` for the job `job` of the package `package`.
    ///
    /// # Errors
    ///
    /// As for `run_for_tests`.
    #[cfg(feature = "test-support")]
    pub async fn run_package_for_tests(self: &Arc<Self>, package: &PackageName, job: &str, input: &str) -> Result<String, CallError> {
        self.run_test_call((Some(package), None), job, input).await
    }

    /// `run_for_tests` as a run of the job with the id `id`: each write of the run has a key from the id and its order
    /// number (plan 2, Task 2B), and the function gets `job.id`. Task 3's runner makes such calls for the claimed jobs.
    ///
    /// # Errors
    ///
    /// As for `run_for_tests`.
    #[cfg(feature = "test-support")]
    pub async fn run_job_for_tests(self: &Arc<Self>, id: &str, job: &str, input: &str) -> Result<String, CallError> {
        self.run_test_call((None, Some(id)), job, input).await
    }

    /// The package of the job `job` for a test call: the one that is given, or the only package that defines the name.
    #[cfg(feature = "test-support")]
    fn package_of_job_for_tests(&self, given: Option<&PackageName>, job: &str) -> Option<PackageName> {
        if let Some(package) = given {
            return Some(package.clone());
        }
        let registrations = self.registrations();
        let mut owners = registrations.jobs.keys().filter(|(_, name)| name == job).map(|(package, _)| package);
        let owner = owners.next()?;
        owners.next().is_none().then(|| owner.clone())
    }

    #[cfg(feature = "test-support")]
    async fn run_test_call(
        self: &Arc<Self>,
        (package, id): (Option<&PackageName>, Option<&str>),
        job: &str,
        input: &str,
    ) -> Result<String, CallError> {
        let Some(package) = self.package_of_job_for_tests(package, job) else { return Err(CallError::UnknownJob(job.to_string())) };
        let Some(place) = self.place(Class::Job).await else { return Err(CallError::Recreated("thread_ended")) };
        let name = serde_json::to_string(job).unwrap_or_else(|_| "null".to_string());
        let id_text = id.map_or_else(|| "null".to_string(), |id| serde_json::to_string(id).unwrap_or_else(|_| "null".to_string()));
        let call = TopCall {
            target: crate::TopTarget::Job { package, name: job.to_string() },
            input: format!("{{\"payload\":{input},\"job\":{{\"id\":{id_text},\"name\":{name},\"attempt\":1}}}}"),
            origin: ferrobase_data::Origin::new("test".to_string(), None),
            limit: self.call_limit,
            wall_limit: self.call_wall_limit,
            job: id.map(str::to_string),
            route: None,
            seq: None,
            listener: None,
        };
        place.run(call).await
    }

    /// The number of calls on each shared thread.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn calls_of_shared_for_tests(&self) -> Vec<usize> {
        self.shared.threads.calls()
    }

    /// The most memory that the runtimes of each shared thread held at one time, by their memory limits: its calls, its
    /// idle runtimes and its kept runtimes.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn memory_peaks_of_shared_for_tests(&self) -> Vec<usize> {
        self.shared.threads.memory_peaks()
    }

    /// Opens the gate `name` of the test server of the shared calls: each request `wait:<name>` gets its answer, now
    /// and later.
    #[cfg(feature = "test-support")]
    pub fn open_for_tests(&self, name: &str) {
        self.shared.threads.open(name);
        self.shared.changes.bump();
    }

    /// Makes each request `wait:<name>` of a hook on a write runtime wait in the lease loop of its session until
    /// `open_for_tests(name)`: the hook then holds its write runtime, and the writer when it runs in a write. The
    /// request is recorded in `requests_for_tests`.
    #[cfg(feature = "test-support")]
    pub fn gate_hooks_for_tests(&self, name: &str) {
        self.shared.threads.gate_hooks(name);
    }

    /// Records `text` with the requests of the calls: a step of the pool that a test waits for.
    #[cfg(feature = "test-support")]
    pub fn note_for_tests(&self, text: &str) {
        self.shared.threads.note_for_tests(text, &self.shared.changes);
    }

    /// Waits until the receiver of the last open `Incoming` of `__test.incoming(chunks, { open: true })` is dropped:
    /// true when it was (the call released the stream), false when it was not in [`WAIT_GUARD`].
    ///
    /// # Panics
    ///
    /// No open `Incoming` was made, or the runtime of the wait did not start.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn incoming_released_for_tests(&self) -> bool {
        let Some(sender) = self.shared.threads.last_incoming_open() else {
            panic!("incoming_released_for_tests: no open Incoming was made")
        };
        match tokio::runtime::Builder::new_current_thread().enable_time().build() {
            Ok(runtime) => runtime.block_on(async { tokio::time::timeout(WAIT_GUARD, sender.closed()).await }).is_ok(),
            Err(error) => panic!("incoming_released_for_tests: no runtime: {error}"),
        }
    }

    /// The next event of the last `Outgoing` of `__test.outgoing()`, as its consumer sees it. It waits for the event.
    ///
    /// # Panics
    ///
    /// No `Outgoing` was made, or the runtime of the wait did not start.
    #[cfg(feature = "test-support")]
    pub fn outgoing_event_for_tests(&self) -> OutgoingEvent {
        let Some(mut body) = self.shared.threads.take_outgoing() else { panic!("outgoing_event_for_tests: no Outgoing was made") };
        let waited = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
            Ok(runtime) => runtime.block_on(async { tokio::time::timeout(WAIT_GUARD, body.next()).await }),
            Err(error) => panic!("outgoing_event_for_tests: no runtime: {error}"),
        };
        self.shared.threads.keep_outgoing(body);
        match waited {
            Err(_) => OutgoingEvent::Waiting,
            Ok(Some(Ok(bytes))) => OutgoingEvent::Chunk(bytes.to_vec()),
            Ok(Some(Err(_))) => OutgoingEvent::Cut,
            Ok(None) => OutgoingEvent::Complete,
        }
    }

    /// The compressors of `CompressionStream` of the runtimes of this pool's start: (open now, pieces compressed).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn compressors_for_tests(&self) -> (usize, usize) {
        self.settings.counts.compressors.read()
    }

    /// The text of each request of the shared calls so far.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn requests_for_tests(&self) -> Vec<String> {
        self.shared.threads.seen()
    }

    /// Blocks until a shared call made the request `text`.
    ///
    /// # Panics
    ///
    /// No call made it in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_request_for_tests(&self, text: &str) {
        self.wait_for_requests_for_tests(text, 1);
    }

    /// Blocks until the pool logged `count` events `runtime_queue_full` in all.
    ///
    /// # Panics
    ///
    /// The events did not come in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_queue_full_logs_for_tests(&self, count: u64) {
        let reached = self.shared.changes.wait_until(|| self.shared.queue.full_events() >= count, WAIT_GUARD);
        assert!(reached, "wait_for_queue_full_logs_for_tests: {} events, not {count}, in {WAIT_GUARD:?}", self.shared.queue.full_events());
    }

    /// Blocks until the shared calls made the request `text` at least `count` times in all.
    ///
    /// # Panics
    ///
    /// The requests did not come in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_requests_for_tests(&self, text: &str, count: usize) {
        let made = || self.shared.threads.seen().iter().filter(|seen| *seen == text).count();
        let reached = self.shared.changes.wait_until(|| made() >= count, WAIT_GUARD);
        assert!(
            reached,
            "wait_for_requests_for_tests: the shared calls made the request {text} {} times, not {count}, in {WAIT_GUARD:?}",
            made()
        );
    }

    /// Blocks until the text of `count` requests of the shared calls holds `part`, in all. For the requests whose handle
    /// (`h`) the test does not know: `"op":"timer"`.
    ///
    /// # Panics
    ///
    /// The requests did not come in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_requests_containing_for_tests(&self, part: &str, count: usize) {
        let made = || self.shared.threads.seen().iter().filter(|seen| seen.contains(part)).count();
        let reached = self.shared.changes.wait_until(|| made() >= count, WAIT_GUARD);
        assert!(reached, "wait_for_requests_containing_for_tests: {} requests hold {part}, not {count}, in {WAIT_GUARD:?}", made());
    }

    /// The gate `name` of `__test.block(name)` on the shared thread of the slot `slot`.
    ///
    /// # Panics
    ///
    /// The slot has no thread.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn shared_gate_for_tests(&self, slot: usize, name: &str) -> std::sync::mpsc::Sender<()> {
        match self.shared.threads.gate(slot, name) {
            Some(gate) => gate,
            None => panic!("the shared slot {slot} has no thread"),
        }
    }

    /// Makes each restart helper of a shared slot wait for `step_restarts_for_tests` in place of the load limit
    /// between two loads.
    #[cfg(feature = "test-support")]
    pub fn pace_restarts_for_tests(&self) {
        self.shared.threads.pace_restarts();
    }

    /// One step for the restart helpers that `pace_restarts_for_tests` paces: one waiting helper loads again.
    #[cfg(feature = "test-support")]
    pub fn step_restarts_for_tests(&self) {
        self.shared.threads.step_restarts();
    }

    /// The test counts of the shared threads now.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn shared_counts_for_tests(&self) -> SharedTestCounts {
        self.shared.threads.test_counts()
    }

    /// Blocks until `done` is true for the test counts of the shared threads.
    ///
    /// # Panics
    ///
    /// The counts did not come in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_shared_counts_for_tests(&self, done: impl Fn(&SharedTestCounts) -> bool) {
        let reached = self.shared.changes.wait_until(|| done(&self.shared.threads.test_counts()), WAIT_GUARD);
        assert!(
            reached,
            "wait_for_shared_counts_for_tests: the counts did not come in {WAIT_GUARD:?}; now {:?}",
            self.shared_counts_for_tests()
        );
    }

    /// Sets or clears a hold of the calls that a thread ended before it started them: such a call stops after the
    /// drop of its place, before its wait for a new place, until the hold is cleared.
    #[cfg(feature = "test-support")]
    pub fn hold_requeue_for_tests(&self, on: bool) {
        self.shared.threads.set_hold_requeue(on);
    }

    /// The receiver of the name of the thread on which the pool drops.
    #[cfg(feature = "test-support")]
    pub fn drop_thread_for_tests(&self) -> std::sync::mpsc::Receiver<String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        *self.drop_thread.lock().unwrap_or_else(PoisonError::into_inner) = Some(sender);
        receiver
    }

    /// Sets or clears a hold of the attempts of the shared calls before they handle the end of their thread (the events
    /// of the call closed): a step of a test that forces the order of a thread end and the restart of its slot.
    #[cfg(feature = "test-support")]
    pub fn hold_ends_for_tests(&self, on: bool) {
        self.shared.threads.set_hold_ends(on);
    }

    /// Makes the limit of each later call end only at `end_limits_for_tests`, or at `wake_limits_for_tests` when the
    /// pool's timer is past its end; not by wall time.
    #[cfg(feature = "test-support")]
    pub fn hold_limits_for_tests(&self) {
        self.shared.threads.hold_limits();
    }

    /// Ends each held limit whose end, on the clock of the pool's timer, is past: the test moves the timer, then wakes
    /// the limits.
    #[cfg(feature = "test-support")]
    pub fn wake_limits_for_tests(&self) {
        self.shared.threads.wake_limits();
        self.shared.queue.wake_for_tests();
        // The watchdog reads the timer again too: a turn or a load past its end and its grace is abandoned now.
        self.shared.watch.notify_one();
    }

    /// Stops the watchdog at each point of the abandonment of a write thread until the test lets it go on (see
    /// [`WatchdogPauses`](crate::WatchdogPauses)). A drop of the value ends the pauses.
    #[cfg(feature = "test-support")]
    pub fn pause_watchdog_for_tests(&self) -> crate::WatchdogPauses {
        let (pauses, pause) = crate::WatchdogPauses::new();
        *self.shared.watchdog_pause.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(pause));
        pauses
    }

    /// The count of the changes of the pool that wake the waits for the counts (`wait_for_counts`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn changes_for_tests(&self) -> u64 {
        self.shared.changes.count()
    }

    /// Blocks until the thread of the write runtime `slot` started `count` reloads of its runtime (the test event of
    /// `Engine::reload_write`): the end of the load is set, so the test can move the timer past the load limit.
    ///
    /// # Panics
    ///
    /// The slot has no thread, or the reloads did not start in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_write_reloads_for_tests(&self, slot: usize, count: u64) {
        let thread = self.shared.queue.threads().into_iter().find(|(at, _)| *at == slot).map(|(_, thread)| thread);
        let Some(thread) = thread else { panic!("the write slot {slot} has no thread") };
        let control = thread.lock().unwrap_or_else(PoisonError::into_inner).control();
        assert!(
            control.reload_starts.wait_for(count, WAIT_GUARD),
            "{count} reloads of the write slot {slot} did not start in {WAIT_GUARD:?}"
        );
    }

    /// The receiver of the name of the thread on which the runtime thread of the write slot `slot` is dropped.
    ///
    /// # Panics
    ///
    /// The slot has no thread.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn write_drop_witness_for_tests(&self, slot: usize) -> std::sync::mpsc::Receiver<String> {
        let Some(thread) = self.shared.queue.thread(slot) else { panic!("the write slot {slot} has no thread") };
        let control = thread.lock().unwrap_or_else(PoisonError::into_inner).control();
        let (sender, receiver) = std::sync::mpsc::channel();
        *control.drop_witness.lock().unwrap_or_else(PoisonError::into_inner) = Some(sender);
        receiver
    }

    /// The gate `name` of `__test.block(name)` on the thread of the write slot `slot`. A block in a load (no call) sends
    /// no request.
    ///
    /// # Panics
    ///
    /// The slot has no thread.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn write_gate_for_tests(&self, slot: usize, name: &str) -> std::sync::mpsc::Sender<()> {
        let Some(thread) = self.shared.queue.thread(slot) else { panic!("the write slot {slot} has no thread") };
        thread.lock().unwrap_or_else(PoisonError::into_inner).gate_for_tests(name)
    }

    /// Blocks until the JS on the thread of the write slot `slot` took the gate `name` of `__test.block`: it waits at
    /// the gate from then on, also in a load, where the block sends no request.
    ///
    /// # Panics
    ///
    /// The slot has no thread, or the gate was not taken in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_write_gate_taken_for_tests(&self, slot: usize, name: &str) {
        let Some(thread) = self.shared.queue.thread(slot) else { panic!("the write slot {slot} has no thread") };
        let control = thread.lock().unwrap_or_else(PoisonError::into_inner).control();
        assert!(control.wait_for_gate_taken(name, WAIT_GUARD), "the gate {name} of the write slot {slot} was not taken in {WAIT_GUARD:?}");
    }

    /// Sets or clears the flag `name` of `__test.flag(name)` on the thread of the write slot `slot` only.
    ///
    /// # Panics
    ///
    /// The slot has no thread.
    #[cfg(feature = "test-support")]
    pub fn set_write_flag_for_tests(&self, slot: usize, name: &str, on: bool) {
        let Some(thread) = self.shared.queue.thread(slot) else { panic!("the write slot {slot} has no thread") };
        thread.lock().unwrap_or_else(PoisonError::into_inner).set_flag_for_tests(name, on);
    }

    /// The loads of the bundle on the thread of the write slot `slot`: its first load and each new load of its runtime.
    ///
    /// # Panics
    ///
    /// The slot has no thread.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn write_loads_for_tests(&self, slot: usize) -> u64 {
        let Some(thread) = self.shared.queue.thread(slot) else { panic!("the write slot {slot} has no thread") };
        let control = thread.lock().unwrap_or_else(PoisonError::into_inner).control();
        control.loads.load(Ordering::SeqCst)
    }

    /// The loads of the bundle on the thread of the shared slot `slot` so far; `None` while the slot has no thread (a
    /// test that asserts on it then fails on its assertion, also after an abandon).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn shared_loads_for_tests(&self, slot: usize) -> Option<u64> {
        let thread = self.shared.threads.threads().into_iter().find(|(at, _)| *at == slot).map(|(_, thread)| thread);
        thread.and_then(|thread| thread.runtime().as_ref().map(RuntimeThread::loads_for_tests))
    }

    /// Blocks until the thread of the shared slot `slot` is parked: it took each message of its mailbox and has nothing
    /// to do (its count of the messages that it did not finish is 0, `RuntimeThread::parked`).
    ///
    /// # Panics
    ///
    /// The slot has no thread, or the thread did not park in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_shared_parked_for_tests(&self, slot: usize) {
        self.wait_for_shared_pending_for_tests(slot, |pending| pending == 0);
    }

    /// Blocks until `done` is true for the count of the messages that the thread of the shared slot `slot` did not
    /// finish since it last parked (`RuntimeThread::parked`): a message counts from its send into the mailbox. While the
    /// thread is held (at a gate of `__test.block`), the count only grows.
    ///
    /// # Panics
    ///
    /// The slot has no thread, or the count did not come in [`WAIT_GUARD`].
    #[cfg(feature = "test-support")]
    pub fn wait_for_shared_pending_for_tests(&self, slot: usize, done: impl Fn(usize) -> bool) {
        let thread = self.shared.threads.threads().into_iter().find(|(at, _)| *at == slot).map(|(_, thread)| thread);
        // The receiver is taken under the lock of the slot, and the wait runs after its release.
        let parked = thread.and_then(|thread| thread.runtime().as_ref().map(RuntimeThread::parked));
        let Some(mut parked) = parked else { panic!("the shared slot {slot} has no thread") };
        let reached = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
            Ok(runtime) => runtime
                .block_on(async { matches!(tokio::time::timeout(WAIT_GUARD, parked.wait_for(|pending| done(*pending))).await, Ok(Ok(_))) }),
            Err(error) => panic!("wait_for_shared_pending_for_tests: no runtime: {error}"),
        };
        assert!(
            reached,
            "wait_for_shared_pending_for_tests: the count of the shared slot {slot} is {}, not the one wanted, in {WAIT_GUARD:?}",
            *parked.borrow()
        );
    }

    /// The write slots that no session holds and whose runtime is not settled: a call still runs on it, or its new
    /// load runs. Such a slot takes no new session.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn settling_write_for_tests(&self) -> usize {
        self.shared.queue.settling_for_tests()
    }

    /// Ends the limit of each call whose limit started before now.
    #[cfg(feature = "test-support")]
    pub fn end_limits_for_tests(&self) {
        self.shared.threads.end_limits();
    }

    /// Sets or clears the flag `name` of `__test.flag(name)` for each runtime thread of the process, also for a thread
    /// that starts later.
    #[cfg(feature = "test-support")]
    pub fn set_flag_for_tests(&self, name: &str, on: bool) {
        crate::runtime::set_process_flag_for_tests(name, on);
    }

    /// Gives the pool the database that its primitives use outside a transaction, and that `guard` reads. The pool then
    /// publishes the `after` hooks of its current generation to it (ruling 4 of g88), unless `defer_after_hooks` ran.
    pub fn attach(&self, database: Arc<Database>) {
        *self.database.lock().unwrap_or_else(PoisonError::into_inner) = Some(database);
        // The commits of the database store the runs of the hooks of this pool, unless the pool defers them.
        self.send_after_hooks();
    }

    /// Gives the pool the key of `tokens` and `codes` (ruling 23). With no key attached, each of the four throws
    /// `unavailable_here` (ruling 35).
    pub fn attach_token_key(&self, key: Arc<dyn TokenKey>) {
        *self.token_key.lock().unwrap_or_else(PoisonError::into_inner) = Some(key);
    }

    /// Gives the pool the files service of `files` (ruling 25). With none attached, each of its four functions throws
    /// `unavailable_here`.
    pub fn attach_files(&self, files: Arc<Files>) {
        *self.files.lock().unwrap_or_else(PoisonError::into_inner) = Some(files);
    }

    /// Gives the pool the thumbnail service of `files.get` with `thumb`. With none attached, such a call throws
    /// `unavailable_here`.
    pub fn attach_thumbs(&self, thumbs: Arc<dyn AppThumbs>) {
        *self.thumbs.lock().unwrap_or_else(PoisonError::into_inner) = Some(thumbs);
    }

    /// The attached thumbnail service.
    pub(crate) fn thumbs(&self) -> Option<Arc<dyn AppThumbs>> {
        self.thumbs.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the pool the mail service of `mail` (plan 1e-3). With none attached, `mail.send` throws `unavailable_here`.
    pub fn attach_mail(&self, mail: Arc<dyn AppMail>) {
        *self.mail.lock().unwrap_or_else(PoisonError::into_inner) = Some(mail);
    }

    /// The attached mail service.
    pub(crate) fn mail(&self) -> Option<Arc<dyn AppMail>> {
        self.mail.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the pool the channel service of `channels.publish` (plan 2d-2, Task 6). With none attached,
    /// `channels.publish` throws `unavailable_here`.
    pub fn attach_channels(&self, channels: Arc<dyn AppChannels>) {
        *self.channels.lock().unwrap_or_else(PoisonError::into_inner) = Some(channels);
    }

    /// The attached channel service.
    pub(crate) fn channels(&self) -> Option<Arc<dyn AppChannels>> {
        self.channels.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the pool the push service of `push` (plan 1e-7). With none attached, `push.send` throws `unavailable_here`.
    pub fn attach_push(&self, push: Arc<dyn AppPush>) {
        *self.push.lock().unwrap_or_else(PoisonError::into_inner) = Some(push);
    }

    /// Gives the pool the read of the auth event log of `ctx.auth.events` (the read of the auth event log by managers, Task 4). With
    /// none attached, `ctx.auth.events` throws `unavailable_here`.
    pub fn attach_auth_events(&self, events: Arc<dyn AppAuthEvents>) {
        *self.auth_events.lock().unwrap_or_else(PoisonError::into_inner) = Some(events);
    }

    /// The attached read of the auth event log.
    pub(crate) fn auth_events(&self) -> Option<Arc<dyn AppAuthEvents>> {
        self.auth_events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the pool the sessions service (the package-sessions design): the checks and the mail of an email-proof code,
    /// class T of a redeem in a route call, and `ctx.auth`. With none attached, `codes.issue` with a proof throws
    /// `unavailable_here`.
    pub fn attach_sessions(&self, sessions: Arc<dyn AppSessions>) {
        *self.sessions.lock().unwrap_or_else(PoisonError::into_inner) = Some(sessions);
    }

    /// The attached sessions service. The HTTP side ends with it the session of a route call that no answer carries.
    #[must_use]
    pub fn sessions(&self) -> Option<Arc<dyn AppSessions>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the pool the user delete of `auth.admin.remove` and `auth.removeSelf` (plan offboard, rulings C4 and C6). With
    /// none attached, both throw `unavailable_here`.
    pub fn attach_auth_delete(&self, delete: Arc<dyn crate::auth_delete::AppAuthDelete>) {
        *self.auth_delete.lock().unwrap_or_else(PoisonError::into_inner) = Some(delete);
    }

    /// The attached user delete.
    pub(crate) fn auth_delete(&self) -> Option<Arc<dyn crate::auth_delete::AppAuthDelete>> {
        self.auth_delete.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the pool the services of the seed calls (plan 4d): `ctx.users` and `ctx.assets`. With none attached, a seed
    /// that uses them gets `unavailable_here`.
    pub fn attach_seed(&self, services: Arc<dyn SeedServices>) {
        *self.seed_services.lock().unwrap_or_else(PoisonError::into_inner) = Some(services);
    }

    /// The attached seed services.
    pub(crate) fn seed_services(&self) -> Option<Arc<dyn SeedServices>> {
        self.seed_services.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Runs the seed of `package` as a top-level call on a `Class::Job` place, with the call limit `limit` (the turn limit
    /// is `PoolSettings::seed_turn_limit` when set, ruling 46).
    ///
    /// # Errors
    ///
    /// `CallError` of the call; `UnknownJob("seed <package>")` when the package has no seed; `UnknownJob("seed_needs_seed_pool")`
    /// for a pool with no seed source (`PoolSettings::seed`, ruling 24).
    pub async fn run_seed(self: &Arc<Self>, package: &PackageName, run: SeedRunInfo, limit: Duration) -> Result<(), CallError> {
        if self.settings.seed.is_none() {
            return Err(CallError::UnknownJob("seed_needs_seed_pool".to_string()));
        }
        let Some(place) = self.place(Class::Job).await else { return Err(CallError::Recreated("thread_ended")) };
        let clock = serde_json::json!({ "day": run.clock.day, "utcOffsetMinutes": run.clock.utc_offset_minutes });
        let input = serde_json::json!({ "env": run.env.as_str(), "run": run.run, "clock": clock }).to_string();
        let call = TopCall {
            target: crate::TopTarget::Seed { package: package.clone(), run },
            input,
            origin: Origin::new("seed".to_string(), None),
            // A seed counts no CPU time: its limit is wall time alone (ruling 15 of g88).
            limit,
            wall_limit: limit,
            job: None,
            route: None,
            seq: None,
            listener: None,
        };
        place.run(call).await.map(drop)
    }

    /// Resolves when the pool is `serial` and its one running top-level call has only timer requests open (ruling 33): the
    /// run then moves the seed clock to the earliest time that a wait of the call has.
    pub fn stalled(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut stalled = self.shared.stalled.subscribe();
        async move {
            // A sender that is gone means a pool that is gone: the wait ends with it.
            let _ = stalled.wait_for(|stalled| *stalled).await;
        }
    }

    /// Gives the pool the secrets of the packages (plan 4b, ruling 15). With none attached, no package reads a secret.
    pub fn attach_package_secrets(&self, secrets: Arc<dyn PackageSecrets>) {
        *self.package_secrets.lock().unwrap_or_else(PoisonError::into_inner) = Some(secrets);
    }

    /// The attached secrets of the packages. Not public: a Rust package holds the pool (`PackageContext::pool`) and must not
    /// read the secrets of another package. The natives of the package instances read it (Task 6).
    #[must_use]
    pub(crate) fn package_secrets(&self) -> Option<Arc<dyn PackageSecrets>> {
        self.package_secrets.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The attached push service.
    pub(crate) fn push(&self) -> Option<Arc<dyn AppPush>> {
        self.push.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the pool the convert service of `convert` (plan 2d-4). With none attached, each of its four functions throws
    /// `unavailable_here`.
    pub fn attach_convert(&self, convert: Arc<dyn AppConvert>) {
        *self.convert.lock().unwrap_or_else(PoisonError::into_inner) = Some(convert);
    }

    /// Gives the pool the service of the `yjs` functions. With none attached, each of them is `unavailable_here`.
    pub fn attach_yjs(&self, yjs: Arc<dyn AppYjs>) {
        *self.yjs.lock().unwrap_or_else(PoisonError::into_inner) = Some(yjs);
    }

    /// The attached service of the `yjs` functions.
    pub(crate) fn yjs(&self) -> Option<Arc<dyn AppYjs>> {
        self.yjs.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The attached convert service.
    pub(crate) fn convert(&self) -> Option<Arc<dyn AppConvert>> {
        self.convert.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The attached files service.
    pub(crate) fn files(&self) -> Option<Arc<Files>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The attached key of tokens and codes.
    pub(crate) fn token_key(&self) -> Option<Arc<dyn TokenKey>> {
        self.token_key.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The digits of a new code: the random bytes of the system, or, in a test that scripted bytes, those bytes.
    pub(crate) fn new_code(&self, digits: usize) -> std::io::Result<zeroize::Zeroizing<String>> {
        #[cfg(feature = "test-support")]
        if let Some(script) = self.code_bytes.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            return crate::tokens::make_code(script, digits);
        }
        crate::tokens::make_code(&mut crate::tokens::SystemBytes::new(), digits)
    }

    /// Makes the next codes of `codes.issue` from `bytes` (by the rule of `digit_of`), not from random bytes, so that a
    /// test knows the code that it searches for.
    #[cfg(feature = "test-support")]
    pub fn script_code_bytes_for_tests(&self, bytes: &[u8]) {
        *self.code_bytes.lock().unwrap_or_else(PoisonError::into_inner) = Some(bytes.iter().copied().collect());
    }

    /// The hash of the raw registration table of the current generation: the hash that a call runtime compares with
    /// the table of its thread (`registration_differs`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn table_hash_for_tests(&self) -> u64 {
        crate::engine::table_hash(&self.shared.current().table)
    }

    /// The registration table of the current generation. A call that starts later can run on a later generation: it
    /// takes the table of its own runtime (`Place::registrations`).
    #[must_use]
    pub fn registrations(&self) -> Arc<Registrations> {
        self.shared.current().registrations.clone()
    }

    /// The stored step module of `key` (`<package>/<file stem>`) of the current generation (plan 4c, ruling 32): each
    /// generation keeps the modules of its own bundle.
    #[must_use]
    pub fn step_module(&self, key: &str) -> Option<Arc<str>> {
        self.shared.current().bundle.step_modules.get(key).map(|code| Arc::from(code.as_str()))
    }

    /// The stored module of `key` when the step registers a `down`, from one snapshot of the current generation: a swap
    /// cannot pair the registration of one generation with the module of another.
    #[must_use]
    pub fn step_down_module(&self, key: &str) -> Option<Arc<str>> {
        let generation = self.shared.current();
        let has_down = generation.registrations.migration_steps.get(key).is_some_and(|(_, down)| down.is_some());
        if !has_down {
            return None;
        }
        generation.bundle.step_modules.get(key).map(|code| Arc::from(code.as_str()))
    }

    /// Runs the `down` of the stored step module `code` of `key` (`<package>/<file stem>`) in one new runtime, against the
    /// transaction of `conn` (as `PoolDataSteps` does), within `limit`. The module loads as the entry of its package, so the
    /// `sql` of the step carries the package. The runtime lives in a pool (2 write runtimes and a server session, as `migrate down`) that loads only this module,
    /// with the settings and the clock of this pool, and ends with the call.
    ///
    /// # Errors
    /// The message of the failure of the step: the module does not load, it registers no `down` for `key`, or the `down`
    /// throws or runs past `limit`.
    pub fn run_stored_step(&self, conn: &Connection, package: &PackageName, key: &str, code: &str, limit: Duration) -> Result<(), String> {
        let Some(migration) = key.strip_prefix(package.as_str()).and_then(|rest| rest.strip_prefix('/')) else {
            return Err(format!("the data step {key} is not a step of the package {package}"));
        };
        let mut settings = self.settings.clone();
        // As `steps_pool` of `migrate down`: a module inlines the top-level code of what it imports, which can register a
        // job or an `after` hook, and the pool refuses such a bundle with no server session. The memory is the one of a
        // write runtime, the one that runs the same step from the file.
        settings.write_runtimes = 2;
        settings.server_sessions = 1;
        settings.shared_threads = 0;
        settings.serial = false;
        let bundle = self.stored_step_bundle(package, code);
        let stored = Pool::start_with_timer(bundle, self.schema.clone(), settings, self.shared.timer.clone())
            .map_err(|error| format!("the stored module of the data step {key} does not load: {error}"))?;
        let Some(index) = stored.registrations().migration_steps.get(key).and_then(|&(_, down)| down) else {
            return Err(format!("the stored module of the data step {key} registers no `down` function for it"));
        };
        crate::migration_step::call_step(&stored, conn, package, migration, index, limit)
    }

    /// The bundle of the stored step module `code` of `package` (`run_stored_step`).
    fn stored_step_bundle(&self, package: &PackageName, code: &str) -> Bundle {
        let mut bundle = Bundle::single(package.clone(), code, None, STORED_STEP_BUILD);
        // The step gets the access that the same step has from the file: its package with its peers.
        let access = self.access();
        if access.is_installed(package.as_str()) {
            bundle.access = (*access).clone();
        }
        // A data step needs no grant, and `single` would give an operator package each capability (plan 4f, ruling 35).
        bundle.grants = ferrobase_data::PackageGrants::default();
        // The `build` of `ferrobase:server` in the step is the one of the server that runs it (plan G85).
        bundle.build = self.shared.current().bundle.build.clone();
        bundle
    }

    /// The bundle that `run_stored_step` loads for the step module `code` of `package`: tests read its grants.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn stored_step_bundle_for_tests(&self, package: &PackageName, code: &str) -> Bundle {
        self.stored_step_bundle(package, code)
    }

    /// The installed packages and the peers of each, in the current generation.
    #[must_use]
    pub fn access(&self) -> Arc<PackageAccess> {
        self.shared.current().access.clone()
    }

    /// The registration table and the installed packages of the current generation, as one snapshot of it: the scheduler
    /// makes the rows of each package equal to the schedules of the table.
    pub(crate) fn schedules_snapshot(&self) -> (Arc<Registrations>, Arc<PackageAccess>) {
        let current = self.shared.current();
        (current.registrations.clone(), current.access.clone())
    }

    /// The route of `method` and `path` (the part after `/api/<package>`) of `package` in the table of the current
    /// generation (`RouteTable::find`); `NotFound` for a package with no routes or a text that is not a package name.
    /// The match carries the number of that generation, which the table itself names, so the table and the number are
    /// one value. It also holds the generation (`Generation::holds`) until `route` takes a place: a swap in between does
    /// not end the idle threads that the call needs.
    #[must_use]
    pub fn find_route(&self, package: &str, method: &str, path: &str) -> RouteLookup {
        let Ok(package) = PackageName::parse(package) else { return RouteLookup::NotFound };
        let hold = Arc::new(self.hold_current());
        let Some(routes) = hold.generation.registrations.routes.get(&package) else { return RouteLookup::NotFound };
        match routes.find(method, path) {
            RouteLookup::Found(mut found) => {
                found.hold = Some(hold);
                RouteLookup::Found(found)
            }
            other => other,
        }
    }

    /// A hold on the current generation, taken under the lock of the current generation (as `find_route` takes it): until
    /// its drop, the threads of the generation stay, also after a swap. The hold is counted under that lock: a swap cannot
    /// install a new generation between the read and the count, so it sees the hold (`Shared::release` reads the count
    /// after a swap).
    pub(crate) fn hold_current(&self) -> RouteHold {
        let generation = {
            let current = self.shared.current_locked();
            let generation = current.clone();
            Shared::hold(&generation);
            generation
        };
        RouteHold { shared: self.shared.clone(), generation }
    }

    /// Sets the limit of the registry `name` for the calls after this one (a test of a limit: zero, and its twin of one
    /// hour).
    #[cfg(feature = "test-support")]
    pub fn set_registry_limit_for_tests(&self, name: &str, limit: Duration) {
        self.registry_limits.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_string(), limit);
    }

    /// The limit of one call of an entry of `decl`: its declaration's, or the one that a test set.
    pub(crate) fn registry_limit(&self, decl: &crate::registries::RegistryDecl) -> Duration {
        #[cfg(feature = "test-support")]
        if let Some(limit) = self.registry_limits.lock().unwrap_or_else(PoisonError::into_inner).get(decl.name) {
            return *limit;
        }
        decl.limit
    }

    /// The longest wait of a function entry for a place (`PoolSettings::registry_wait`).
    pub(crate) fn registry_wait(&self) -> Duration {
        self.settings.registry_wait
    }

    /// Waits for a place of `class` on a thread of the generation `generation`, old or current (ruling 31: the call never
    /// runs on another table); else the reason that there is no place: the pool ended (`Closed`) or no thread of the
    /// generation is left (`Gone`).
    pub(crate) async fn place_wait_in(self: &Arc<Self>, class: Class, generation: u64) -> shared::PlaceWait {
        shared::place_of(&self.shared, class, generation).await
    }

    /// `place_wait_in`, for a call whose runtime has the memory limit `memory` (`None`: the one of a place).
    pub(crate) async fn place_wait_with_memory(
        self: &Arc<Self>,
        class: Class,
        generation: u64,
        memory: Option<usize>,
    ) -> shared::PlaceWait {
        shared::place_of_memory(&self.shared, class, generation, memory).await
    }

    /// The memory limit of an `after` run whose context has `input` bytes of JSON text; `None` (the memory of a place)
    /// for a small one. The run holds the text and the values that it parses from it, each at most 2 bytes for one byte
    /// of the text, so it gets 4 bytes for each above the memory of a call, at most [`route_memory_ceiling`].
    pub(crate) fn after_memory_of(&self, input: usize) -> Option<usize> {
        let call = self.settings.shared_call_memory_bytes;
        (input > call / 8).then(|| input.saturating_mul(4).saturating_add(call).min(route_memory_ceiling(&self.settings)))
    }

    /// The most memory of an `after` run ([`route_memory_ceiling`]) when a run with the memory `memory` (`None`: the
    /// memory of a place) had less; else `None`.
    pub(crate) fn after_memory_above(&self, memory: Option<usize>) -> Option<usize> {
        let ceiling = route_memory_ceiling(&self.settings);
        (memory.unwrap_or(self.settings.shared_call_memory_bytes) < ceiling).then_some(ceiling)
    }

    /// The memory limit of a route call or an `rpc.define` call of the registration `index` in the generation
    /// `generation`: the route memory of
    /// its package (`Bundle::route_memory`, which the pool cut), or `None` for a package with none (the memory of a
    /// place). A generation that is gone has no thread either: the wait for the place then ends with no place.
    pub(crate) fn route_memory_of(&self, generation: u64, index: usize) -> Option<usize> {
        let generation = self.shared.generation_of(generation)?;
        let package = generation.registrations.package_of(index)?;
        generation.bundle.route_memory.get(package).copied()
    }

    /// The route calls at one time (`PoolSettings::route_calls`): the HTTP side caps the bytes that wait for a place by it.
    #[must_use]
    pub fn route_calls(&self) -> usize {
        self.settings.route_calls
    }

    /// The limit of an `after` hook run and of a job step (`PoolSettings::call_limit`): the `limit` of their `TopCall`.
    #[must_use]
    pub fn call_limit(&self) -> Duration {
        self.call_limit
    }

    /// The wall backstop of an `after` hook run and of a job step (`PoolSettings::call_wall_limit`, else three call
    /// limits): the `wall_limit` of their `TopCall`.
    #[must_use]
    pub fn call_wall_limit(&self) -> Duration {
        self.call_wall_limit
    }

    /// Takes a write runtime for the session of a client batch. It waits at most `queue_wait`; `Busy` beyond the
    /// queue limit or the wait.
    ///
    /// # Errors
    ///
    /// `Busy`: the queue is full, the wait ended, the pool is dropped, or the new thread of a slot whose thread ended
    /// did not start.
    pub fn lease(self: &Arc<Self>) -> Result<Lease, Busy> {
        self.take_lease(Kind::Client, self.shared.queue_wait)
    }

    /// A write runtime for the guards and hooks of a write or a transaction that a call on a shared thread makes (spec
    /// sections 7.5, 8.4 and 8.5). `Ok(None)`: no hook can run, so no runtime is taken. It waits until `until` at
    /// most (on the clock of the pool's timer), and `queue_wait` at most. At most `server_sessions` such leases are
    /// held at one time; one beyond that number waits, also when a write runtime is free, and it joins the arrival
    /// order of the queue when one of its kind ends. A waiting server session does not count in `queue_limit`.
    ///
    /// The wait is a future on an event of the queue: it holds no thread (spec 7.5). Only the start of a new thread for
    /// a slot whose thread ended runs on tokio's blocking pool, as it loads the bundle. A caller takes its server session
    /// before its command goes to the writer, and never while its command holds the writer (the lock order of spec
    /// 8.2). A drop of the future while it waits takes its place in the line away.
    ///
    /// # Errors
    ///
    /// `Busy`: `until` is past, the wait ended, the pool is dropped, or the new thread of a slot whose thread ended
    /// did not start.
    pub async fn server_session(self: &Arc<Self>, what: SessionFor<'_>, until: Instant) -> Result<Option<Lease>, Busy> {
        // The hooks of the current generation, whatever the generation of the call (spec 7.6; spec 18.1, Q25).
        let needed = {
            let current = self.shared.current();
            let hooks = &current.registrations.hooks;
            match what {
                SessionFor::Write(ops) => needs_session(hooks, ops),
                SessionFor::Transaction => transaction_needs_session(hooks),
            }
        };
        if !needed {
            return Ok(None);
        }
        // The end of the call is on the timer's clock; the wait of the queue is wall time (or the timer's clock when it
        // is held), so the rest is read once.
        let rest = until.saturating_duration_since(self.shared.timer.now());
        if rest.is_zero() {
            return Err(Busy);
        }
        let shared = self.shared.clone();
        let grant = shared.queue.take_async(Kind::Server, shared.queue_limit, rest.min(shared.queue_wait), shared.timer.as_ref()).await?;
        match grant {
            Grant::Live { prepare: false, .. } => Pool::lease_of(&shared, grant, Kind::Server).map(Some),
            // The start of a new thread, or a new load of a runtime whose last load failed. A panic of it is `Busy`, as
            // a load that failed.
            Grant::Live { prepare: true, .. } | Grant::Dead { .. } => {
                ferrobase_log::spawn_blocking(move || Pool::lease_of(&shared, grant, Kind::Server)).await.map_err(|_| Busy)?.map(Some)
            }
        }
    }

    /// `server_session` for a caller with no async context: it blocks the thread on a runtime of its own. For tests.
    ///
    /// # Errors
    ///
    /// As `server_session`; also `Busy` when the runtime does not start.
    #[cfg(feature = "test-support")]
    pub fn server_session_blocking(self: &Arc<Self>, what: SessionFor<'_>, until: Instant) -> Result<Option<Lease>, Busy> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| Busy)?;
        runtime.block_on(self.server_session(what, until))
    }

    /// A session with the table of the pool and no runtime, for a transaction when `server_session` gave `None`: the
    /// table has no guard, no `before` hook, no `beforeCommit` hook and no seat rule, so the writer never calls it. Its
    /// `call` returns `HookError::Failed`.
    #[must_use]
    pub fn no_hooks_session(&self) -> Box<dyn HookSession> {
        let current = self.shared.current();
        debug_assert!(
            !transaction_needs_session(&current.registrations.hooks) || current.number > 0,
            "no_hooks_session is only for a table with no guard, no before hook, no beforeCommit hook and no seat rule"
        );
        // A swap between `server_session` and here can give a table with hooks: the transaction runs none, as it
        // would have a moment before, so the writer never calls the session. The seat rules stay: a write that grants a
        // seat then calls this session, which fails, and the write is refused with `seat_check_failed` (fail closed). A
        // seat rule is never skipped.
        let mut table = current.registrations.hooks.clone();
        table.guard.clear();
        table.before.clear();
        table.before_commit.clear();
        Box::new(NoRuntime { table })
    }

    /// A lease for a session of `kind`, which waits at most `wait`; it needs no `Arc` of the pool, so that a lease does
    /// not keep the pool alive.
    fn take_lease(&self, kind: Kind, wait: Duration) -> Result<Lease, Busy> {
        let shared = &self.shared;
        let grant = shared.queue.take(kind, shared.queue_limit, wait, shared.timer.as_ref())?;
        Pool::lease_of(shared, grant, kind)
    }

    /// The lease of `grant` for a session of `kind`. A slot whose thread ended gets a new thread first, and a slot whose
    /// last load failed loads its runtime again first: a load of the bundle, which blocks. So no load is left for the
    /// writer or for a hook limit.
    ///
    /// On the real clock, [`Pool::prepare`] waits up to the wall backstop of the load limit, not up to the rest of the
    /// queue wait, as the restart of a dead slot does. Under `serve --test-held-limits` the held timer never moves, so a
    /// prepare that hangs waits [`WAIT_GUARD`] (60 s); then the take fails with `Busy`.
    fn lease_of(shared: &Arc<Shared>, grant: Grant, kind: Kind) -> Result<Lease, Busy> {
        let (slot, thread, generation) = match grant {
            Grant::Live { slot, thread, generation, prepare } => {
                if prepare && let Err(gone) = Pool::prepare(shared, &thread) {
                    // A thread that ended makes the slot dead: the next take starts a new thread.
                    if let Some(ended) = shared.queue.give_back(slot, kind, gone) {
                        crate::shared::drop_later(shared, ended);
                    }
                    shared.release(&generation);
                    return Err(Busy);
                }
                (slot, thread, generation)
            }
            Grant::Dead { slot, generation } => match shared.restart(&generation) {
                Ok(thread) => match shared.queue.install(slot, thread) {
                    Ok(thread) => {
                        tracing::warn!(
                            kind = "write",
                            reason = "thread_ended",
                            calls = 0,
                            slot,
                            "runtime_recreated: the thread of a write runtime ended; a new thread loaded the bundle"
                        );
                        (slot, thread, generation)
                    }
                    Err(thread) => {
                        drop(thread);
                        shared.queue.give_back(slot, kind, false);
                        shared.release(&generation);
                        return Err(Busy);
                    }
                },
                Err(error) => {
                    tracing::error!(
                        slot,
                        code = error.code(),
                        "runtime_start_failed: the new thread of a write runtime did not start; the next lease tries again: {error}"
                    );
                    shared.queue.give_back(slot, kind, false);
                    shared.release(&generation);
                    return Err(Busy);
                }
            },
        };
        Ok(Lease::new(shared.clone(), slot, kind, thread, generation))
    }

    /// Loads the write runtime of the thread `thread` again (`Message::Prepare`), for the take of a slot whose last load
    /// failed. The take waits until the wall backstop of the load limit, from before the load starts: a load past it is
    /// stuck in native code, and the watchdog takes its thread out a grace later. The slot then stays `Busy` until the
    /// thread settles or the watchdog takes it out. With a held timer (`HookTimer::held`) the end is on the clock of the
    /// timer, and the wait ends only when the test moves the timer past it (then `Pool::wake_limits_for_tests`), or at
    /// [`WAIT_GUARD`], a failure path. `Err(true)`: the thread ended; `Err(false)`: the load failed or did not end in
    /// the wait.
    fn prepare(shared: &Shared, thread: &Weak<Mutex<RuntimeThread>>) -> Result<(), bool> {
        let held = ferrobase_data::timer_is_held(shared.timer.as_ref());
        let backstop = crate::engine::load_backstop(shared.runtime.load_limit);
        // The end is read before the load can start, so the load starts inside the wait.
        let held_end = backstop.and_then(|backstop| shared.timer.now().checked_add(backstop));
        let answer = Arc::new(Mutex::new(None));
        let reply = PrepareAnswer { answer: answer.clone(), changes: shared.changes.clone() };
        let asked = match thread.upgrade() {
            Some(thread) => thread.lock().unwrap_or_else(PoisonError::into_inner).prepare(Box::new(move |ready| reply.give(Some(ready)))),
            None => return Err(true),
        };
        if asked.is_err() {
            return Err(true);
        }
        let answered = || answer.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        let past = || held && held_end.is_some_and(|end| shared.timer.now() >= end);
        // A backstop too large for a `Duration` is a wait with no end.
        let guard = if held { WAIT_GUARD } else { backstop.unwrap_or(Duration::MAX) };
        shared.changes.wait_until(|| answered() || past(), guard);
        match *answer.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(Some(true)) => Ok(()),
            Some(None) => Err(true),
            Some(Some(false)) | None => Err(false),
        }
    }

    /// The settings that the pool started with: its sizes and its limits.
    #[must_use]
    pub fn settings(&self) -> &PoolSettings {
        &self.settings
    }

    /// The counts of the pool now.
    #[must_use]
    pub fn counts(&self) -> PoolCounts {
        let queue = self.shared.queue.counts();
        let threads = self.shared.threads.counts();
        PoolCounts {
            free_write: queue.free,
            waiting_sessions: queue.waiting,
            server_sessions: queue.server_held,
            waiting_server_sessions: queue.server_waiting,
            shared_calls: threads.calls,
            waiting_calls: threads.waiting,
            write_recreations: queue.recreations,
            shared_recreations: threads.recreations,
            abandoned: threads.abandoned,
            old_write: queue.old,
            old_shared: threads.old,
        }
    }

    /// Blocks until `done` is true for the counts. It waits on the condition variable of the pool, which each change
    /// of the queue and of the shared threads wakes. For tests.
    ///
    /// # Panics
    ///
    /// The counts did not come in [`WAIT_GUARD`] (a hang guard: no passing test reaches it).
    pub fn wait_for_counts(&self, done: impl Fn(&PoolCounts) -> bool) {
        let reached = self.shared.changes.wait_until(|| done(&self.counts()), WAIT_GUARD);
        assert!(reached, "wait_for_counts: the counts did not come in {WAIT_GUARD:?}; now {:?}", self.counts());
    }

    /// Makes the thread of the write runtime `slot` end by a panic in a native function, and waits for the end of
    /// the thread.
    ///
    /// # Panics
    ///
    /// The slot has no thread, or the thread did not end in 60 s.
    #[cfg(feature = "test-support")]
    pub fn panic_runtime_for_tests(&self, slot: usize) {
        let Some(thread) = self.shared.queue.thread(slot) else {
            panic!("the slot {slot} has no thread");
        };
        let guard = thread.lock().unwrap_or_else(PoisonError::into_inner);
        let ended = guard.ended_for_tests();
        let _ = guard.panic_in_host_for_tests();
        // The end of the thread settles it, and its wake takes the lock of the queue, which holds a thread lock in its
        // reads: the wait for the end holds no thread lock (the lock order is the queue, then the thread).
        drop(guard);
        if let Some(ended) = ended {
            assert!(
                matches!(ended.recv_timeout(Duration::from_secs(60)), Err(std::sync::mpsc::RecvTimeoutError::Disconnected)),
                "the thread of the slot {slot} did not end after its panic"
            );
        }
    }

    /// The attached database.
    pub(crate) fn database(&self) -> Option<Arc<Database>> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The memory limit of a call on a shared thread: the byte cap of the answer of `read.all` (ruling 17 of plan
    /// user-sql-read).
    pub(crate) fn call_memory_bytes(&self) -> usize {
        self.settings.shared_call_memory_bytes
    }

    /// The hold of a read as a user with no `holdMs`: `default`, at most the operator's longest hold
    /// (`HookLimits::read_hold_max`), so a lower `--read-hold-max-ms` never refuses a read that names no hold.
    pub(crate) fn read_hold(&self, default: Duration) -> Duration {
        default.min(self.guard_limits.read_hold_max)
    }

    /// The default work budget of a statement of a read as a user (`HookLimits::read_statement`).
    pub(crate) fn read_statement(&self) -> Duration {
        self.guard_limits.read_statement
    }

    /// The clock that the calls of the pool use for their timers: the clock of the database, or, for the seed pool of an
    /// in-place run (`PoolSettings::seed_timers`), the seed clock with the waits of the inner clock.
    pub(crate) fn call_clock(&self) -> Option<Arc<dyn ferrobase_data::Clock>> {
        if let (Some(source), Some(timers)) = (&self.settings.seed, &self.settings.seed_timers) {
            return Some(Arc::new(ferrobase_data::seed::SeedRealTimers::new(source.clock(), timers.0.clone())));
        }
        self.database().map(|database| database.clock())
    }
}

impl Pool {
    /// Stops the pool while other holders keep its `Arc` (ruling 30 of plan 4c): the work of the drop. The stop flag is
    /// set, the queues close, the threads are joined, and each new call is refused (a route call with `pool_retired`, a
    /// session or a place with no runtime). An `after` run that it cuts stays `running` on disk, and the next start runs
    /// it again (ruling 8 of g88). A second call, and the drop after it, do nothing more. It joins threads: call it on a
    /// blocking thread, never on an async worker.
    pub fn retire(&self) {
        if self.shared.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.watch.notify_one();
        tracing::dispatcher::with_default(&self.shared.dispatch, || {
            // The count of refusals of a full queue whose period has not ended (review 5 of 3a, item 7).
            self.shared.queue.log_full_when_due(self.shared.queue_limit, self.shared.timer.now(), true);
        });
        let write = self.shared.queue.close();
        let shared = self.shared.threads.close();
        drop(write);
        drop(shared);
        self.shared.changes.bump();
    }

    /// Blocks until no call of the pool runs (no place of a shared thread is held, no session or lease of a write runtime
    /// is held or waited for), until `limit`, or until `cancel` is true: true when the pool is idle. The caller that sets
    /// `cancel` calls [`Pool::wake_waits`]. The drain of an old pool (ruling 30 of plan 4c) runs it on a blocking thread
    /// before it retires the pool, after the after runner and the job runner end their runs on it (`Jobs::ended_on`).
    pub fn wait_idle(&self, limit: Duration, cancel: &AtomicBool) -> bool {
        let idle = || {
            let threads = self.shared.threads.counts();
            threads.calls == 0 && threads.waiting == 0 && self.shared.queue.all_free()
        };
        self.shared.changes.wait_until(|| cancel.load(Ordering::SeqCst) || idle(), limit) && idle()
    }

    /// Wakes each [`Pool::wait_idle`], which reads its `cancel` again.
    pub fn wake_waits(&self) {
        self.shared.changes.bump();
    }

    /// Gives the pool the id `id` (the first call wins; a later one changes nothing). The job runner and the scheduler key
    /// the pool by it ([`Pool::key`]).
    pub fn set_id(&self, id: PoolId) {
        let _ = self.id.set(id);
    }

    /// The key of the pool for the job runner and the scheduler: its id, or, with none, its address (a pool with no id is
    /// the one pool of its runner, so no other pool can take its address while the runner counts it).
    #[must_use]
    pub fn key(self: &Arc<Self>) -> PoolKey {
        match self.id.get() {
            Some(id) => PoolKey::Id(*id),
            None => PoolKey::Address(Arc::as_ptr(self) as usize),
        }
    }

    /// True after [`Pool::retire`] or the start of the drop: the pool takes no new call.
    #[must_use]
    pub fn is_retired(&self) -> bool {
        self.shared.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for Pool {
    /// Drops each thread of the pool ([`Pool::retire`], when no retire ran before): the stop flag of a thread stops a call
    /// that runs before the join. A lease that still exists keeps its place in the queue until its own drop, and its
    /// calls fail. An `after` run that the drop cuts stays `running` on disk, and the next start runs it again.
    fn drop(&mut self) {
        #[cfg(feature = "test-support")]
        if let Some(sender) = self.drop_thread.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = sender.send(std::thread::current().name().unwrap_or("").to_string());
        }
        self.retire();
    }
}

/// True when the client batch `ops` can need a session: a collection and operation of `ops` has a guard or a `before`
/// hook, the bundle has a `beforeCommit` hook (a foreign-key action can change another collection), or an op is an
/// insert or update of `users` and the bundle has a seat rule. The write then checks the seat on its own session, and
/// takes no second runtime for it (`ServerCode::seat_session`).
pub(crate) fn needs_session(table: &HookTable, ops: &[Op]) -> bool {
    !table.before_commit.is_empty()
        || (!table.seat.is_empty() && ops.iter().any(ferrobase_data::is_seat_op))
        || ops.iter().any(|op| {
            let key = (collection_of(op).clone(), Operation::of(op));
            table.guard.contains_key(&key) || table.before.contains_key(&key)
        })
}

/// True when an explicit transaction can need a session: the bundle has a guard, a `before` hook, a `beforeCommit`
/// hook (spec section 8.5) or a seat rule (a write of `users` in the transaction can grant a seat). An `after` hook runs
/// after the commit, with no session.
pub(crate) fn transaction_needs_session(table: &HookTable) -> bool {
    !table.guard.is_empty() || !table.before.is_empty() || !table.before_commit.is_empty() || !table.seat.is_empty()
}

fn collection_of(op: &Op) -> &ferrobase_data::CollectionName {
    match op {
        Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. } => collection,
    }
}

impl ServerCode for Pool {
    fn yjs_triggers(&self) -> Vec<YjsTrigger> {
        let registrations = self.shared.current().registrations.clone();
        let entries = registrations.yjs_triggers.values();
        let code = entries.map(|entry| YjsTrigger { collection: entry.collection.clone(), field: entry.field.clone(), delay: entry.delay });
        // The triggers of the Rust packages that started: they are not of the bundle.
        code.chain(self.yjs().map_or_else(Vec::new, |service| service.native_triggers())).collect()
    }

    fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        // A retired pool takes no new call (ruling 30 of plan 4c): the write is refused as busy, and its client sends it
        // again to the current generation.
        if self.is_retired() {
            return Err(Busy);
        }
        if !needs_session(&self.shared.current().registrations.hooks, ops) {
            return Ok(None);
        }
        Ok(Some(Box::new(self.take_lease(Kind::Client, self.shared.queue_wait)?)))
    }

    /// The session of the seat rules of a write that has no session of its own (a system write, a write of a Rust
    /// package). `Ok(None)` with no runtime taken when the bundle has no seat rule; `Busy` when the pool is retired, or
    /// when no write runtime is free in `queue_wait`.
    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        if self.is_retired() {
            return Err(Busy);
        }
        if self.shared.current().registrations.hooks.seat.is_empty() {
            return Ok(None);
        }
        Ok(Some(Box::new(self.take_lease(Kind::Client, self.shared.queue_wait)?)))
    }

    /// The session of the offboard hooks of a user delete (plan offboard, F2): a write runtime of the current generation.
    /// `Ok(None)` with no runtime taken when no package has an offboard hook of either phase; `Busy` when the pool is
    /// retired, or when no write runtime is free in `queue_wait`.
    fn offboard_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        if self.is_retired() {
            return Err(Busy);
        }
        let current = self.shared.current();
        let hooks = &current.registrations.hooks;
        if hooks.offboard.is_empty() && hooks.offboard_before.is_empty() {
            return Ok(None);
        }
        Ok(Some(Box::new(self.take_lease(Kind::Client, self.shared.queue_wait)?)))
    }

    /// Runs the guards of each op, in order, before the transaction (spec section 9.1). The guards of one op have
    /// `guard_limits.guard` together; the guards of the batch have `guard_limits.transaction` together, with their own
    /// count. A guard reads through the attached database as `user`, and cannot write.
    fn guard(
        &self,
        session: &mut dyn HookSession,
        user: &User,
        origin: &Origin,
        ops: &[Op],
        old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        self.guard_ending(session, user, origin, (ops, old), None)
    }
}

impl Pool {
    /// `guard_until` for the tests of the guards (feature `test-support`): the guards of `ops` of `user`, which also end
    /// at `until` on the clock of the pool's timer, as for a `db.as(user)` write of a call.
    ///
    /// # Errors
    ///
    /// As `guard_until`.
    #[cfg(feature = "test-support")]
    pub fn guard_until_for_tests(
        &self,
        session: &mut dyn HookSession,
        user: &User,
        ops: &[Op],
        old: &[Option<Row>],
        until: Instant,
    ) -> Result<(), WriteError> {
        self.guard_until(session, user, &Origin::new("guard-until-test".to_string(), Some(user.clone())), ops, old, until)
    }

    /// `ServerCode::guard` for a `db.as(user)` write of a call on a shared thread: the guards also end at the end of
    /// the call, `until` on the clock of the pool's timer (part 1 fixes, M6), so that a guard does not hold its write
    /// runtime after the call ended.
    ///
    /// # Errors
    ///
    /// As `ServerCode::guard`; a guard that the end of the call stops is `hook_timeout` (limit `guard_batch`).
    pub(crate) fn guard_until(
        &self,
        session: &mut dyn HookSession,
        user: &User,
        origin: &Origin,
        ops: &[Op],
        old: &[Option<Row>],
        until: Instant,
    ) -> Result<(), WriteError> {
        // The deadlines of the guards are on the clock of the session (`session_now`); the rest of the call is read once
        // from the pool's timer. With a held timer the two clocks are one.
        if ferrobase_data::timer_is_held(self.shared.timer.as_ref()) {
            return self.guard_ending(session, user, origin, (ops, old), Some(until));
        }
        let rest = until.saturating_duration_since(self.shared.timer.now());
        self.guard_ending(session, user, origin, (ops, old), Instant::now().checked_add(rest))
    }

    /// The clock of the deadlines that a session gets: the real clock, or the pool's timer when it is held
    /// (`HookTimer::held`).
    fn session_now(&self) -> Instant {
        if ferrobase_data::timer_is_held(self.shared.timer.as_ref()) { self.shared.timer.now() } else { Instant::now() }
    }

    /// The timer of the limits of the pool. A second pool on the same database (the seed pool of an in-place run) takes it,
    /// so that the limits of its hooks and the limits of the writer are on one clock.
    #[must_use]
    pub fn hook_timer(&self) -> Arc<dyn HookTimer> {
        self.shared.timer.clone()
    }

    /// True when the timer of the pool is held (a test): no wait of the pool ends by the wall clock.
    pub(crate) fn timer_is_held(&self) -> bool {
        ferrobase_data::timer_is_held(self.shared.timer.as_ref())
    }

    /// The guards of `ServerCode::guard`; `call_end` (on the clock of `session_now`) also ends the guards of the batch.
    ///
    /// The limits count CPU time (the plan of hook limits that count CPU time, ruling 1): the guards of one op have a CPU
    /// budget of `guard_limits.guard` together (limit `guard`), and the guards of the batch a CPU budget of
    /// `guard_limits.transaction` together (limit `guard_batch`). The wall time of the guards of the batch has
    /// `guard_limits.wall` together (limit `hook_wall`), and `call_end` ends them too (limit `guard_batch`).
    fn guard_ending(
        &self,
        session: &mut dyn HookSession,
        user: &User,
        write: &Origin,
        (ops, old): (&[Op], &[Option<Row>]),
        call_end: Option<Instant>,
    ) -> Result<(), WriteError> {
        let limits = &self.guard_limits;
        // The CPU time and the wall time of the guards of the batch so far.
        let (mut batch_cpu, mut batch_wall) = (Duration::ZERO, Duration::ZERO);
        let mut reader = Reader { database: self.database(), user };
        // The request id and the source of the write; `user` as the caller, as for each guard call before.
        let origin = Origin { source: write.source, ..Origin::new(write.request_id.clone(), Some(user.clone())) };
        for (place, op) in ops.iter().enumerate() {
            let collection = collection_of(op);
            let operation = Operation::of(op);
            let Some(indexes) = session.table().guard.get(&(collection.clone(), operation)).cloned() else {
                continue;
            };
            // The CPU time of the guards of this op so far.
            let mut op_cpu = Duration::ZERO;
            let values = match op {
                Op::Insert { row, .. } => Some(row.clone()),
                Op::Update { set, .. } => Some(set.clone()),
                Op::Delete { .. } => None,
            };
            let stored = old.get(place).cloned().flatten();
            for index in indexes {
                // The wall end of the session is on the clock of `session_now`; the wall sum of the batch is on the
                // pool's timer, as the writer sums the wall time of the hooks on its hook timer.
                let (now, started) = (self.session_now(), self.shared.timer.now());
                let (cpu, cpu_limit) = guard_budget(limits.guard.saturating_sub(op_cpu), limits.transaction.saturating_sub(batch_cpu));
                let (wall, wall_limit) = guard_wall_end(now, limits.wall.saturating_sub(batch_wall), call_end);
                let used_up = if cpu.is_zero() { Some(cpu_limit) } else { (now >= wall).then_some(wall_limit) };
                if let Some(limit) = used_up {
                    tracing::error!(event = "hook_timeout", collection = %collection, kind = "guard", limit = limit.as_str(), "the time of the guards was used up before a guard; the batch fails");
                    return Err(WriteError::HookTimeout { limit, op: OpKind::Write });
                }
                let call = HookCall {
                    kind: HookKind::Guard,
                    index,
                    collection: collection.clone(),
                    operation: Some(operation),
                    input: HookInput::Guard { user: user.clone(), values: values.clone(), old: stored.clone() },
                    origin: origin.clone(),
                    // A guard runs only for a user's op.
                    authority: HookAuthority::User,
                };
                let outcome = session.call(call, &mut reader, HookDeadline { cpu: Some(cpu), wall });
                op_cpu = op_cpu.saturating_add(outcome.cpu);
                batch_cpu = batch_cpu.saturating_add(outcome.cpu);
                batch_wall = batch_wall.saturating_add(self.shared.timer.now().saturating_duration_since(started));
                match outcome.reply {
                    Ok(HookReply::Done) => {}
                    Ok(HookReply::Record(_) | HookReply::Counts(_)) => {
                        tracing::error!(collection = %collection, operation = operation.as_str(), "a guard returned a value");
                        return Err(WriteError::ServerError(format!(
                            "collection \"{collection}\", {}: a guard returned a value; it can only reject",
                            operation.as_str()
                        )));
                    }
                    Err(error) => {
                        let thrown = error.thrown();
                        let error = write_error(error, (cpu_limit, wall_limit), collection);
                        match (&error, thrown) {
                            (WriteError::HookTimeout { limit, .. }, _) => {
                                tracing::error!(event = "hook_timeout", collection = %collection, kind = "guard", limit = limit.as_str(), "a guard did not end in time; the batch fails");
                            }
                            (WriteError::ServerError(_), Some((message, stack))) => {
                                tracing::error!(event = "hook_failed", collection = %collection, kind = "guard", detail = %message, stack = %stack, "a guard failed; the batch fails");
                            }
                            (WriteError::ServerError(detail), None) => {
                                tracing::error!(event = "hook_failed", collection = %collection, kind = "guard", detail = %detail, "a guard failed; the batch fails");
                            }
                            _ => {}
                        }
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    }
}

/// The CPU budget of a guard: the smaller of the rest of the op (`guard`) and the rest of the batch (`guard_batch`); on a
/// tie, the op's.
fn guard_budget(op: Duration, batch: Duration) -> (Duration, Limit) {
    if batch < op { (batch, Limit::GuardBatch) } else { (op, Limit::Guard) }
}

/// The wall end of a guard at `now`: the rest of the wall limit of the batch (`hook_wall`), or the end of the call
/// (`guard_batch`) when it comes first. A wall end too far for an `Instant` is one year away (the wall end of a guard
/// is never "no end").
fn guard_wall_end(now: Instant, rest: Duration, call_end: Option<Instant>) -> (Instant, Limit) {
    const FAR: Duration = Duration::from_secs(365 * 24 * 3600);
    let wall = now.checked_add(rest).or_else(|| now.checked_add(FAR)).unwrap_or(now);
    match call_end {
        Some(call_end) if call_end < wall => (call_end, Limit::GuardBatch),
        _ => (wall, Limit::HookWall),
    }
}

/// The database of a guard: `get` and `find` as the user of the write, on the attached database; each other request
/// gets `unavailable_here` (spec section 9.1).
struct Reader<'a> {
    database: Option<Arc<Database>>,
    user: &'a User,
}

fn unavailable(message: &str) -> TxReply {
    TxReply::Failed(DbError { code: "unavailable_here", message: message.to_string(), field: None, reason: None })
}

impl TxServer for Reader<'_> {
    fn serve(&mut self, request: TxRequest, _session: &mut dyn HookSession) -> TxReply {
        let Some(database) = &self.database else {
            return unavailable("the database of a guard is not attached to the pool");
        };
        // The guard reads as the user of the write, whatever authority the request names.
        let authority = Authority::User(self.user.clone());
        match request {
            TxRequest::Get { collection, id, fields, memory_bytes, .. } => {
                match database.get_record_shaped(&authority, &collection, &id, fields.as_deref(), memory_bytes) {
                    Ok(record) => TxReply::Record(record),
                    Err(error) => TxReply::Failed(DbError::from(&error)),
                }
            }
            TxRequest::Find { collection, filter, order, limit, expand, shape, .. } => {
                let query = FindQuery { filter: filter.as_ref(), order: &order, limit, expand: expand.as_ref(), shape: &shape };
                match database.find_records_shaped(&authority, &collection, &query) {
                    Ok(records) => TxReply::Records(records),
                    Err(error) => TxReply::Failed(DbError::from(&error)),
                }
            }
            _ => unavailable("a guard reads as the user of the write and cannot write"),
        }
    }
}

/// True when two raw tables are the same. `attempts`, `public` and `stream` are compared by their bits, so that two NaN values are the same.
pub(crate) fn same_table(left: &[RawRegistration], right: &[RawRegistration]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.kind == right.kind
                && left.package == right.package
                && left.collection == right.collection
                && left.operation == right.operation
                && left.job == right.job
                && left.name == right.name
                && left.spec == right.spec
                && left.payload == right.payload
                && left.attempts.map(f64::to_bits) == right.attempts.map(f64::to_bits)
                && left.method == right.method
                && left.path == right.path
                && left.public.map(f64::to_bits) == right.public.map(f64::to_bits)
                && left.stream.map(f64::to_bits) == right.stream.map(f64::to_bits)
                && left.scope == right.scope
                && left.function == right.function
                && left.position == right.position
                && left.too_long == right.too_long
        })
}

#[cfg(test)]
mod tests {
    use ferrobase_data::PackageName;

    use super::same_table;
    use crate::table::{RawRegistration, RegistrationKind};

    fn route() -> RawRegistration {
        RawRegistration {
            package: PackageName::parse("notes").unwrap(),
            kind: RegistrationKind::Route,
            collection: None,
            operation: None,
            job: None,
            name: None,
            spec: None,
            payload: None,
            attempts: None,
            concurrency: None,
            method: Some("GET".to_string()),
            path: Some("/a".to_string()),
            public: Some(1.0),
            stream: Some(0.0),
            scope: None,
            function: true,
            position: "server/index.js:1:1".to_string(),
            too_long: None,
        }
    }

    /// RT9: two loads that differ in one field of a route are not the same table (`registration_differs`), also in the
    /// options that decide who may call it.
    #[test]
    fn a_table_that_differs_in_one_route_field_is_not_the_same() {
        let base = route();
        let variants: Vec<(&str, RawRegistration)> = vec![
            ("public", RawRegistration { public: Some(0.0), ..route() }),
            ("public none", RawRegistration { public: None, ..route() }),
            ("public nan", RawRegistration { public: Some(f64::NAN), ..route() }),
            ("stream", RawRegistration { stream: Some(1.0), ..route() }),
            ("stream none", RawRegistration { stream: None, ..route() }),
            ("method", RawRegistration { method: Some("POST".to_string()), ..route() }),
            ("path", RawRegistration { path: Some("/b".to_string()), ..route() }),
            ("function", RawRegistration { function: false, ..route() }),
            ("position", RawRegistration { position: "server/index.js:2:1".to_string(), ..route() }),
            ("package", RawRegistration { package: PackageName::parse("crm").unwrap(), ..route() }),
            ("scope", RawRegistration { scope: Some("read".to_string()), ..route() }),
        ];
        for (field, other) in variants {
            assert!(!same_table(std::slice::from_ref(&base), std::slice::from_ref(&other)), "{field}");
            assert!(!same_table(std::slice::from_ref(&other), std::slice::from_ref(&base)), "{field}");
        }
        assert!(!same_table(std::slice::from_ref(&base), &[base.clone(), base.clone()]));
    }

    #[test]
    fn an_identical_table_is_the_same_also_with_nan() {
        let nan = RawRegistration { public: Some(f64::NAN), stream: Some(f64::NAN), ..route() };
        assert!(same_table(std::slice::from_ref(&nan), std::slice::from_ref(&nan.clone())));
        assert!(same_table(&[route()], &[route()]));
    }
}
