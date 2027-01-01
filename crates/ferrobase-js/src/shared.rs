//! The shared threads of the pool (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1, 7.4 and 7.5): their
//! places, the route of a top-level call, and the end and the restart of a shared thread.
//!
//! A shared thread has `places` places: one call runtime each. The free places of a thread are its places less its
//! calls and less the runtimes that the engine kept aside on it. A call takes the thread with the fewest calls that has
//! a free place; a call that finds none waits on a `Notify` of the pool (an event, not a poll).
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::pin::Pin;
#[cfg(feature = "test-support")]
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use ferrobase_data::{Origin, PackageName, WriteClaim};

use crate::RouteChannels;
use crate::call::end_after;
use crate::pool::{Generation, Shared, same_table};
use crate::primitives::{CallScope, JobRun, Outside, is_primitive, serve_outside};
use crate::side::{Side, SideContext, SideKind, StreamTable, Taken, refused_in_transaction, side_kind};
use crate::{
    CallEnd, CallEvent, CallStart, CallTarget, EventSink, LoadError, RawRegistration, Registrations, RuntimeKind, RuntimeSettings,
    RuntimeThread, TimeoutOf, TraceContext,
};

/// The class of a call on the shared threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// An `after` hook run: at most `PoolSettings::after_calls` at one time.
    After,
    /// A job step: no cap here (the job runner has its permit).
    Job,
    /// A route call: at most `PoolSettings::route_calls` at one time.
    Route,
    /// A call of a route with `stream`: a route call that also counts against `PoolSettings::stream_route_calls`
    /// (`routes.streamCalls`, at most the route cap), so that streams that hold their places while their bodies arrive
    /// cannot take all places of the routes.
    StreamRoute,
    /// A function entry of a registry (part 3c-1): at most `PoolSettings::registry_calls` at one time, and with route
    /// calls at most `route_calls`.
    Registry,
    /// A call of a JS listener (part 3c-2): at most `PoolSettings::listener_calls` at one time, and with route calls and
    /// registry calls at most `route_calls`, so that `after` runs keep the other half (plan 3c-2, ruling 11).
    Listener,
}

impl Class {
    /// The place of the class in the counts of each class.
    fn index(self) -> usize {
        match self {
            Class::After => 0,
            Class::Job => 1,
            Class::Route => 2,
            Class::StreamRoute => 3,
            Class::Registry => 4,
            Class::Listener => 5,
        }
    }

    /// True for a route call, of a normal route or of a `stream` route.
    fn is_route(self) -> bool {
        matches!(self, Class::Route | Class::StreamRoute)
    }

    /// True for a class whose calls a thread starts before the `after` runs and jobs that wait on it (G105, ruling
    /// R12): a client waits for each of these calls, and the route cap (half of the places) bounds them. Each class has
    /// its own arm: a new class does not compile until it is placed.
    fn is_ahead(self) -> bool {
        match self {
            Class::Route => true,
            Class::StreamRoute => true,
            Class::Registry => true,
            Class::Listener => true,
            Class::After => false,
            Class::Job => false,
        }
    }
}

/// The function of a top-level call.
#[derive(Debug, Clone, PartialEq)]
pub enum TopTarget {
    /// An `after` hook, by the reference that its stored run holds (ruling 2 of g88): each attempt finds the hook in the
    /// table of the generation of its own place (`Registrations::after_of`), or fails with `CallError::UnknownJob`. It
    /// never runs a hook of another package, of another collection or operation, or of another kind.
    After {
        /// The package, the ordinal and the fingerprint of the hook.
        hook: ferrobase_data::HookRef,
        /// The collection of the change.
        collection: ferrobase_data::CollectionName,
        /// The operation of the change.
        operation: ferrobase_data::Operation,
    },
    /// A job function, by its package and its name: each attempt finds it in the table of the generation of its own place,
    /// so a job that a thread end moved to a new generation runs its own function there, or fails with
    /// `CallError::UnknownJob`. Two packages can define the same name: each is a job of its own.
    Job {
        /// The package that defined the job.
        package: PackageName,
        /// The name of `jobs.define`.
        name: String,
    },
    /// The job of a `yjs.onAppend` trigger: a [`TopTarget::Job`] whose own appends the run records.
    Trigger {
        /// The package of the trigger.
        package: PackageName,
        /// The reserved name of its job.
        name: String,
        /// The appends of this run.
        run: Arc<crate::yjs::TriggerRun>,
    },
    /// A route function: the entry that the request matched. The attempt compares it with the entry at its index in the
    /// table of the generation of its place, and fails closed on any difference (ruling 31).
    Route {
        /// The entry of the match: method, pattern, `public`, `stream` and the index of the registration.
        entry: crate::RouteEntry,
    },
    /// A function of `rpc.define`: the entry that `Pool::find_function` found. The attempt compares it with the entry at
    /// its index in the table of the generation of its place, and fails closed on any difference.
    Rpc {
        /// The entry of the function.
        entry: crate::rpc::FunctionEntry,
    },
    /// The function of `pages.frameAncestors`: the entry of the table of page patterns that the page path matched. The
    /// attempt compares it with the entry at its index in the table of the generation of its place, and fails closed on
    /// any difference.
    FrameAncestors {
        /// The entry of the match: the page pattern and the index of the registration.
        entry: crate::RouteEntry,
    },
    /// The function of a rule of `channels.define`: the index of its registration, and the channel and the use that the
    /// lookup found it for. The attempt compares them with the registration at that index in the table of the generation
    /// of its place, and fails closed on any difference.
    ChannelRule {
        /// The index of the registration.
        index: usize,
        /// The channel and the use of the rule.
        of: crate::channels::ChannelRuleOf,
    },
    /// A function entry of a registry: the name of the registry and the index of the registration. The attempt finds the
    /// entry in the table of its own place's generation, and fails closed when it is not a function entry of that
    /// registry.
    Registry {
        /// The name of the registry.
        name: String,
        /// The index of the registration.
        index: usize,
    },
    /// A JS listener (part 3c-2): the full name of the listener and the index of its registration. The attempt finds the
    /// listener in the table of its own place's generation, and fails closed when that table has no listener of the name
    /// at the index.
    Listener {
        /// The full name `<package>.<name>`.
        name: String,
        /// The index of the registration.
        index: usize,
    },
    /// The seed of a package (plan 4d, ruling 10): each attempt finds it in the table of its own place's generation, or
    /// fails with `CallError::UnknownJob("seed <package>")`. The run is the one of `_seed_runs`: the attempt serves
    /// `ctx.users` and `ctx.assets` for this package and this run, and never for a package or a run that the JS names.
    Seed {
        /// The package whose seed runs.
        package: PackageName,
        /// The environment and the run number.
        run: crate::seed::SeedRunInfo,
    },
    /// The build hook of a package (`hooks.build`): each attempt finds it in the table of its own place's generation, or
    /// fails with `CallError::UnknownJob("build <package>")`. `build.done` takes the package and the build id from here,
    /// never from the JS text.
    Build {
        /// The package whose hook runs.
        package: PackageName,
        /// The build whose hook runs.
        build_id: String,
    },
}

/// One top-level call for a shared thread.
#[derive(Debug, Clone)]
pub struct TopCall {
    /// The function of the call.
    pub target: TopTarget,
    /// The context object of the function, as JSON text.
    pub input: String,
    /// Where the call comes from.
    pub origin: Origin,
    /// The CPU limit of the call: the CPU time of its own turns on the shared thread (ruling 14 of g88). The load of
    /// the call's new runtime is not in a turn, so this limit does not count it: the load limit (CPU, with its wall
    /// backstop) and `wall_limit` bound it. A `stream` route and a seed count no CPU time (ruling 15): their limit is
    /// `wall_limit` alone, and a constructor gives the two the same value. Each attempt of the call (`Place::attempt`)
    /// gets the whole of this budget again: a call that moves to a new thread after its thread ended runs again from
    /// its start, so the CPU time of the earlier attempt does not count. The wall backstop (`wall_limit`, from the first
    /// attempt) still bounds the call, so the attempts together cannot run past it (an `after` run and a job: see
    /// `wall_limit`).
    pub limit: Duration,
    /// The wall backstop of the call, from its first attempt (when it first has a place): `--call-wall-limit-ms` for a
    /// call that uses `--call-limit-ms` (ruling 16 of g88), else [`call_backstop`] of `limit` (a listener call, a
    /// registry call). It covers each later attempt of the call and each wait for a new place when a thread ended before it
    /// started the call. An `after` run and a job (not a seed) get it again from their start on their thread: from the
    /// place it bounds only the wait for the start (G105).
    pub wall_limit: Duration,
    /// The id of the job (`_jobs.id`) of a job run: each write of the run has a key from it and its order number in the
    /// attempt (plan 2, Task 2B). `None` for a call that is not a job run.
    pub job: Option<String>,
    /// The body, the head sender and the caller of a route call; `None` for each other call.
    pub route: Option<Arc<RouteChannels>>,
    /// The record of a call of `rpc.define`, of a route or of a function rule of a channel (its commits, and a caller that
    /// a recheck found gone), and of a listener call (its caller-gone mark); `None` for each other call.
    pub seq: Option<Arc<crate::rpc::CallSeq>>,
    /// The connection of a listener call: its output, its identity and its frame (`listener.write`,
    /// `listener.authenticate`, `listener.frame`). `None` for each other call: then those requests are refused.
    pub listener: Option<Arc<crate::listener_call::ListenerCallSide>>,
}

/// The wall backstop of the call limit `limit` (`TopCall::wall_limit`): three limits. The one rule is in
/// `ferrobase-data`, which the router reads too.
pub use ferrobase_data::call_backstop;

impl TopCall {
    /// The CPU budget of an attempt of the call (`CallStart::cpu`): `limit`, except for a `stream` route and a seed,
    /// which count wall time only (ruling 15 of g88).
    fn cpu_limit(&self) -> Option<Duration> {
        match &self.target {
            TopTarget::Seed { .. } => None,
            TopTarget::Route { entry } if entry.stream => None,
            _ => Some(self.limit),
        }
    }
}

/// Why a top-level call failed.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// A thrown value.
    Thrown {
        /// The code of a `FerrobaseError`.
        code: Option<String>,
        /// The reason of a `FerrobaseError`.
        reason: Option<String>,
        /// The field of a `FerrobaseError`.
        field: Option<String>,
        /// The message of the thrown value.
        message: String,
        /// The stack of the thrown value; empty when it has none.
        stack: String,
    },
    /// A limit of time ended the call.
    Timeout(TimeoutOf),
    /// The call reached the memory limit of its own runtime.
    OutOfMemory,
    /// The promise of the call is pending, and nothing can resolve it.
    NeverEnds,
    /// The load of the runtime of the call failed; the text is the reason.
    LoadFailed(String),
    /// The thread of the call ended, and the runtime of the call with it; the text is the reason: `panic`,
    /// `thread_ended` or `thread_abandoned`.
    Recreated(&'static str),
    /// The call ran in a thread that was abandoned.
    Abandoned,
    /// A listener call ended with work in flight (spec 8.7): a `ctx.write` or another request that it did not await. A
    /// listener call only: each other call gives its own result (3a section 7.3).
    Floating,
    /// The generation of the place defines no job with the name of the call (a job that moved to a new generation
    /// whose bundle dropped it); the text is the name.
    UnknownJob(String),
    /// The generation of the place has no function entry at the index of a registry call: the call fails closed and
    /// never runs another function.
    UnknownRegistryEntry {
        /// The name of the registry.
        registry: String,
        /// The index of the registration.
        index: usize,
    },
}

impl CallError {
    /// The `outcome` of the span: `error`, `timeout`, `out_of_memory`, `recreated` or `abandoned`.
    #[must_use]
    pub fn outcome(&self) -> &'static str {
        match self {
            CallError::Thrown { .. }
            | CallError::NeverEnds
            | CallError::LoadFailed(_)
            | CallError::UnknownJob(_)
            | CallError::UnknownRegistryEntry { .. }
            | CallError::Floating => "error",
            CallError::Timeout(_) => "timeout",
            CallError::OutOfMemory => "out_of_memory",
            CallError::Recreated(_) => "recreated",
            CallError::Abandoned => "abandoned",
        }
    }

    /// The `reason` of the span: `call`, `cpu`, `turn` or `load` for a time-out; the text of `Recreated`; else `None`.
    #[must_use]
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            CallError::Timeout(TimeoutOf::Call) => Some("call"),
            CallError::Timeout(TimeoutOf::Cpu) => Some("cpu"),
            CallError::Timeout(TimeoutOf::Turn) => Some("turn"),
            CallError::Timeout(TimeoutOf::Load) => Some("load"),
            CallError::Recreated(reason) => Some(reason),
            CallError::UnknownRegistryEntry { .. } => Some("unknown_registry_entry"),
            CallError::Floating => Some("floating"),
            CallError::Thrown { .. }
            | CallError::OutOfMemory
            | CallError::NeverEnds
            | CallError::LoadFailed(_)
            | CallError::Abandoned
            | CallError::UnknownJob(_) => None,
        }
    }
}

/// The result of a call from its end. A stack (of a throw, or in the text of a failed load) is mapped through the
/// source map of the bundle (spec 12.3).
fn result_of(end: CallEnd, generation: &Generation) -> Result<String, CallError> {
    match end {
        CallEnd::Done { result, .. } => Ok(result),
        CallEnd::Floating(inner) => result_of(*inner, generation),
        CallEnd::Thrown { code, reason, field, message, stack } => {
            Err(CallError::Thrown { code, reason, field, message, stack: generation.map_stack(&stack) })
        }
        CallEnd::OutOfMemory => Err(CallError::OutOfMemory),
        CallEnd::Timeout(of) => Err(CallError::Timeout(of)),
        CallEnd::NeverEnds => Err(CallError::NeverEnds),
        CallEnd::LoadFailed(reason) => Err(CallError::LoadFailed(generation.map_stack(&reason))),
        CallEnd::Recreated(reason) => Err(CallError::Recreated(reason)),
    }
}

/// How a shared thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadEnd {
    /// The watchdog abandoned it while the call `running` ran.
    Abandoned { running: u64 },
}

/// One shared thread. The pool takes its `RuntimeThread` out when the thread ends or is abandoned, or at the drop of
/// the pool; a place that still has the `Arc` then finds no thread.
pub(crate) struct SharedThread {
    runtime: Mutex<Option<RuntimeThread>>,
    end: Mutex<Option<ThreadEnd>>,
}

impl SharedThread {
    fn new(runtime: RuntimeThread) -> SharedThread {
        SharedThread { runtime: Mutex::new(Some(runtime)), end: Mutex::new(None) }
    }

    /// The runtime thread, when the pool did not take it out.
    pub(crate) fn runtime(&self) -> MutexGuard<'_, Option<RuntimeThread>> {
        self.runtime.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self) -> Option<ThreadEnd> {
        *self.end.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `RuntimeThread` taken out, for its drop.
    fn take(&self) -> Option<RuntimeThread> {
        self.runtime().take()
    }
}

/// The services that an attempt takes from the pool: the clock of the database, the files, the mail, the push and the
/// convert service.
#[derive(Default)]
struct AttachedServices {
    clock: Option<Arc<dyn ferrobase_data::Clock>>,
    files: Option<Arc<ferrobase_data::files::Files>>,
    thumbs: Option<Arc<dyn crate::AppThumbs>>,
    mail: Option<Arc<dyn crate::mail::AppMail>>,
    push: Option<Arc<dyn crate::push::AppPush>>,
    convert: Option<Arc<dyn crate::convert::AppConvert>>,
    auth_events: Option<Arc<dyn crate::auth_events::AppAuthEvents>>,
    sessions: Option<Arc<dyn crate::package_sessions::AppSessions>>,
    auth_delete: Option<Arc<dyn crate::auth_delete::AppAuthDelete>>,
    seed: Option<Arc<dyn crate::seed::SeedServices>>,
}

/// One slot of a shared thread.
struct Slot {
    /// The thread; `None` when it ended and its restart did not succeed yet.
    thread: Option<Arc<SharedThread>>,
    /// The calls of the slot that hold a place (also a call that did not start).
    calls: usize,
    /// The places that those calls hold: each call holds the places of its memory (`call::places_of`, ruling 16 of
    /// user-sql-read).
    places: usize,
    /// True while a new thread starts in the slot.
    restarting: bool,
    /// The generation of the slot: a new thread of the slot loads its bundle.
    generation: Arc<Generation>,
    /// True for a slot of an old generation (spec 7.6): it takes no new call, its thread ends with its last call, and
    /// it is never started again.
    old: bool,
}

impl Slot {
    fn new(thread: RuntimeThread, generation: &Arc<Generation>) -> Slot {
        Slot {
            thread: Some(Arc::new(SharedThread::new(thread))),
            calls: 0,
            places: 0,
            restarting: false,
            generation: generation.clone(),
            old: false,
        }
    }

    /// True while the generation of the slot has a hold (`Generation::holds`): an old thread of it stays for the `after`
    /// runs of its generation.
    fn held(&self) -> bool {
        self.generation.holds.load(std::sync::atomic::Ordering::SeqCst) > 0
    }
}

/// The slots of the shared threads by their number. A swap adds the slots of the new generation with new numbers; a
/// number is never used again, so a place or a restart helper of a slot that left the map names no other slot. An old
/// slot leaves the map when it has no thread, no call and no restart (review 7 of 3a, item 1); each slot that a place
/// or a restart helper names stays until then, so the index of a number that the pool holds always finds its slot.
#[derive(Default)]
struct Slots {
    map: BTreeMap<usize, Slot>,
    next: usize,
}

impl Slots {
    fn push(&mut self, slot: Slot) {
        self.map.insert(self.next, slot);
        self.next += 1;
    }

    fn iter(&self) -> impl Iterator<Item = (usize, &Slot)> {
        self.map.iter().map(|(number, slot)| (*number, slot))
    }

    fn values(&self) -> impl Iterator<Item = &Slot> {
        self.map.values()
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut Slot> {
        self.map.values_mut()
    }

    fn get(&self, number: usize) -> Option<&Slot> {
        self.map.get(&number)
    }

    fn get_mut(&mut self, number: usize) -> Option<&mut Slot> {
        self.map.get_mut(&number)
    }

    #[cfg(feature = "test-support")]
    fn len(&self) -> usize {
        self.map.len()
    }

    /// Takes the old slots that have no thread, no call and no restart out of the map.
    fn forget_done(&mut self) {
        self.map.retain(|_, slot| !(slot.old && slot.thread.is_none() && slot.calls == 0 && !slot.restarting));
    }
}

impl std::ops::Index<usize> for Slots {
    type Output = Slot;

    fn index(&self, number: usize) -> &Slot {
        match self.map.get(&number) {
            Some(slot) => slot,
            None => panic!("the shared slot {number} left the map while the pool named it"),
        }
    }
}

impl std::ops::IndexMut<usize> for Slots {
    fn index_mut(&mut self, number: usize) -> &mut Slot {
        match self.map.get_mut(&number) {
            Some(slot) => slot,
            None => panic!("the shared slot {number} left the map while the pool named it"),
        }
    }
}

/// The state of the shared threads, behind its lock.
struct State {
    slots: Slots,
    /// The callers of `place` that wait.
    waiting: usize,
    /// The calls of each class (`After`, `Job`, `Route`, `StreamRoute`, `Registry`, `Listener`) that wait to start again,
    /// at the head of their class: their thread ended before it started them.
    head: [usize; 6],
    /// The places that `after` runs hold.
    after: usize,
    /// The places that route calls hold (`Route` and `StreamRoute`).
    route: usize,
    /// The places that registry calls hold.
    registry: usize,
    /// The places that listener calls hold.
    listener: usize,
    /// The places that calls of `stream` routes hold.
    route_stream: usize,
    /// The id of the next place.
    next_place: u64,
    /// The number of the next caller of `place`: callers of a class get their places in this order when a raised call
    /// waits (`held`).
    next_arrival: u64,
    /// The arrival numbers of the raised calls (more than one place) of each class that wait because their places are
    /// not free. A later caller of that class waits behind the first of them, so lighter calls cannot take its places
    /// one at a time for ever; an earlier caller does not wait for it.
    held: [BTreeSet<u64>; 6],
    /// The waiting callers that are not route calls, by arrival number (`Threads::claimed`).
    claims: BTreeMap<u64, Claim>,
    /// The places whose call has not started (no `Started` event seen yet): their slot and class.
    unstarted: HashMap<u64, (usize, Class)>,
    /// The places that the end of their thread counted at the head of their class (`thread_ended`): the call takes the
    /// count over when it waits for a new place, or gives it back when it had started after all or its place drops.
    reserved: HashSet<u64>,
    /// True after the drop of the pool.
    closed: bool,
    /// The new threads of shared slots.
    recreations: u64,
    /// The threads that this pool abandoned (shared and write).
    abandoned: usize,
    /// The test server of the requests of the calls (feature `test-support`).
    #[cfg(feature = "test-support")]
    tests: TestRequests,
}

/// What a waiting `after` run, job, registry call or listener call asks for.
#[derive(Clone, Copy)]
struct Claim {
    class: Class,
    /// As `only` of `Threads::choose`.
    only: Option<u64>,
    weight: usize,
    /// True at the head of its class.
    head: bool,
    /// The one slot that a raised caller (`weight` above 1) reserves (`Threads::aim`); `None` while no slot can run it,
    /// and for a caller of 1 place.
    target: Option<usize>,
}

/// Arrival order in a class: a caller waits behind the calls at the head of its class and behind a raised call of its
/// class that came first and waits for its places (`State::held`). A caller at the head waits for neither.
fn in_order(state: &State, class: Class, head: bool, arrival: u64) -> bool {
    head || (state.head[class.index()] == 0 && state.held[class.index()].first().is_none_or(|first| *first >= arrival))
}

/// True when a caller with `only` (`Threads::choose`) can take a place of `slot`.
fn wanted(slot: &Slot, only: Option<u64>) -> bool {
    match only {
        Some(number) => slot.generation.number == number,
        None => !slot.old,
    }
}

/// A request that the test server holds until the test opens its gate.
#[cfg(feature = "test-support")]
struct HeldRequest {
    gate: String,
    thread: Arc<SharedThread>,
    call: u64,
    request: u64,
    text: String,
    bytes: Option<bytes::Bytes>,
}

/// What the test server of the shared calls holds.
#[cfg(feature = "test-support")]
#[derive(Default)]
struct TestRequests {
    /// The text of each request, in order.
    seen: Vec<String>,
    /// The names of `__test.wait(name)` that the test opened.
    opened: HashSet<String>,
    /// The requests `wait:<name>` and the `test.echo` with a `hold` that wait for their gate: the name, the thread, the
    /// call, the request, and the answer (its text and its bytes).
    pending: Vec<HeldRequest>,
    /// True when the test steps the wait of a restart helper between two loads (`Pool::pace_restarts_for_tests`).
    paced: bool,
    /// The steps that the test gave and that no helper took yet.
    steps: usize,
    /// The restart helpers that wait for a step now.
    parked: usize,
    /// The loads of a new thread in a shared slot so far.
    attempts: u64,
    /// True when a call put back at the head stops after the drop of its place, until the test clears it.
    hold_requeue: bool,
    /// The calls that stop there now.
    held: usize,
    /// True when the limits of the calls end only when the test ends them.
    hold_limits: bool,
    /// The count of `end_limits`: a limit ends when this count is above its value at the start of the limit.
    limits_ended: u64,
    /// The held limits that started so far (`SharedTestCounts::started_limits`).
    started_limits: u64,
    /// The checks of held limits after a wake so far (`SharedTestCounts::woken_limits`).
    woken_limits: u64,
    /// The names of the gates of hooks on write runtimes (`Pool::gate_hooks_for_tests`).
    hook_gates: HashSet<String>,
    /// True when the attempt of a call stops before it handles the end of its events (its thread ended), until the
    /// test clears it (`Pool::hold_ends_for_tests`).
    hold_ends: bool,
    /// The attempts that stop there now.
    held_ends: usize,
    /// The attempts whose begin went to their thread so far (`SharedTestCounts::begun_calls`).
    begun: u64,
    /// The answers "begun" of a transaction that went to their thread so far (`SharedTestCounts::begun_transactions`).
    begun_transactions: u64,
    /// The receiver of the last `Outgoing` that `__test.outgoing()` made: the test reads the chunks that the JS wrote.
    outgoing: Option<crate::side::OutgoingBody>,
    /// The `body.write` requests (call, request) that wait for their answer (`track_write`).
    writes: HashSet<(u64, u64)>,
    /// The senders of the `Incoming` streams that `__test.incoming(chunks, { open: true })` made: kept so that the stream
    /// does not end.
    incoming_open: Vec<tokio::sync::mpsc::Sender<Result<bytes::Bytes, crate::side::StreamError>>>,
}

/// The test counts of the shared threads (feature `test-support`).
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SharedTestCounts {
    /// The loads of a new thread in a shared slot so far, failed or not.
    pub restart_attempts: u64,
    /// The slots whose restart helper runs now (it loads, or it waits before the next load).
    pub restart_helpers: usize,
    /// The restart helpers that wait for a step of the test (`Pool::pace_restarts_for_tests`).
    pub paced_restarts: usize,
    /// The calls put back at the head that the test holds after the drop of their place.
    pub held_requeues: usize,
    /// The attempts that the test holds before they handle the end of their thread (`Pool::hold_ends_for_tests`).
    pub held_ends: usize,
    /// The held limits of calls that started so far. A call reads the start of its limit (its first attempt, on the
    /// pool's timer) before its limit starts: after this count, a move of the timer is inside the limit.
    pub started_limits: u64,
    /// The checks of held limits after a wake of the test (`Pool::wake_limits_for_tests`) so far, ended or not. A check
    /// is counted before it reads the clock, in the poll that ends the limit when it ends: after this count, the end of
    /// that limit, if it ends, is in its call's result.
    pub woken_limits: u64,
    /// The attempts whose begin went to their thread so far. A place comes before the begin of its call, from the task
    /// of the caller: after this count, an end of the thread reaches the attempt as the end of its events.
    pub begun_calls: u64,
    /// The answers "begun" of a transaction (`db.transaction`) that went to their thread so far. The hold of the writer
    /// of the call (G107) is set before its answer: after this count, the thread sees the hold.
    pub begun_transactions: u64,
}

/// What a new shared thread needs.
pub(crate) struct ThreadStart {
    pub(crate) settings: RuntimeSettings,
    pub(crate) kind: RuntimeKind,
}

/// The shared threads of a pool.
pub(crate) struct Threads {
    state: Mutex<State>,
    /// Wakes the callers of `place` that wait.
    changed: tokio::sync::Notify,
    /// Wakes a restart helper that waits before its next load: at the close of the pool, and at a step of a test.
    retry: Condvar,
    /// Wakes the limits of the calls that the test holds (feature `test-support`).
    #[cfg(feature = "test-support")]
    limits: tokio::sync::Notify,
    /// The places of one thread, before the loaded size of its runtimes (`Threads::capacity`).
    places: usize,
    /// The memory of the call runtimes of one thread.
    thread_memory: usize,
    /// The memory of one place: the memory limit of a call runtime of the thread (`RuntimeKind::Shared`).
    call_memory: usize,
    /// The places that `after` runs take at most.
    after_calls: usize,
    /// The places that route calls take at most.
    route_calls: usize,
    /// The places that calls of `stream` routes take at most.
    stream_calls: usize,
    /// The places that registry calls take at most.
    registry_calls: usize,
    /// The places that listener calls take at most.
    listener_calls: usize,
    /// True for the pool of a fresh seed run (`PoolSettings::serial`): at most one place at a time over all classes.
    serial: bool,
    /// How a new thread starts.
    start: ThreadStart,
}

/// The counts of the shared threads.
pub(crate) struct ThreadCounts {
    pub(crate) calls: usize,
    pub(crate) waiting: usize,
    pub(crate) recreations: u64,
    pub(crate) abandoned: usize,
    /// The slots of old generations that still have a thread.
    pub(crate) old: usize,
}

impl Threads {
    pub(crate) fn new(
        threads: Vec<RuntimeThread>,
        generation: &Arc<Generation>,
        (places, thread_memory): (usize, usize),
        (after_calls, route_calls, stream_calls, registry_calls, listener_calls): (usize, usize, usize, usize, usize),
        serial: bool,
        start: ThreadStart,
    ) -> Threads {
        let mut slots = Slots::default();
        for thread in threads {
            slots.push(Slot::new(thread, generation));
        }
        let call_memory = match start.kind {
            RuntimeKind::Shared { call_memory_bytes, .. } => call_memory_bytes,
            RuntimeKind::Write => start.settings.memory_bytes,
        };
        Threads {
            state: Mutex::new(State {
                slots,
                waiting: 0,
                head: [0; 6],
                after: 0,
                route: 0,
                registry: 0,
                listener: 0,
                route_stream: 0,
                next_place: 0,
                next_arrival: 0,
                held: Default::default(),
                claims: BTreeMap::new(),
                unstarted: HashMap::new(),
                reserved: HashSet::new(),
                closed: false,
                recreations: 0,
                abandoned: 0,
                #[cfg(feature = "test-support")]
                tests: TestRequests::default(),
            }),
            changed: tokio::sync::Notify::new(),
            retry: Condvar::new(),
            #[cfg(feature = "test-support")]
            limits: tokio::sync::Notify::new(),
            places,
            thread_memory,
            call_memory,
            after_calls,
            route_calls,
            stream_calls,
            registry_calls,
            listener_calls,
            serial,
            start,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn counts(&self) -> ThreadCounts {
        let state = self.state();
        ThreadCounts {
            calls: state.slots.values().map(|slot| slot.calls).sum(),
            waiting: state.waiting + state.head.iter().sum::<usize>(),
            recreations: state.recreations,
            abandoned: state.abandoned,
            old: state.slots.values().filter(|slot| slot.old && slot.thread.is_some()).count(),
        }
    }

    /// The swap of a generation (spec 7.6): each slot of now is old, and the threads `threads` of `generation` are new
    /// slots after them. The thread of an old slot with no call is given back for its drop; each other one ends at the
    /// end of its last call (`Place::drop`). The callers that wait take a place of the new slots.
    pub(crate) fn retire_and_add(&self, threads: Vec<RuntimeThread>, generation: &Arc<Generation>) -> Vec<RuntimeThread> {
        let ended: Vec<Arc<SharedThread>> = {
            let mut state = self.state();
            let mut ended = Vec::new();
            for slot in state.slots.values_mut() {
                if slot.old {
                    continue;
                }
                slot.old = true;
                if slot.calls == 0
                    && !slot.held()
                    && let Some(thread) = slot.thread.take()
                {
                    ended.push(thread);
                }
            }
            state.slots.forget_done();
            for thread in threads {
                state.slots.push(Slot::new(thread, generation));
            }
            ended
        };
        // A restart helper of an old slot that waits before its next load stops.
        self.retry.notify_all();
        ended.iter().filter_map(|thread| thread.take()).collect()
    }

    /// The last hold of the old generation `number` ended: each old thread of it with no call is given back for its
    /// drop.
    pub(crate) fn end_idle(&self, number: u64) -> Vec<RuntimeThread> {
        let ended: Vec<Arc<SharedThread>> = {
            let mut state = self.state();
            let ended = state
                .slots
                .values_mut()
                .filter(|slot| slot.old && slot.calls == 0 && slot.generation.number == number && !slot.held())
                .filter_map(|slot| slot.thread.take())
                .collect();
            state.slots.forget_done();
            ended
        };
        self.changed.notify_waiters();
        ended.iter().filter_map(|thread| thread.take()).collect()
    }

    /// Wakes the callers of `place` that wait: they choose a slot again.
    pub(crate) fn wake(&self) {
        self.changed.notify_waiters();
    }

    /// The slot and the thread of each slot that has one, for the watchdog.
    pub(crate) fn threads(&self) -> Vec<(usize, Arc<SharedThread>)> {
        self.state().slots.iter().filter_map(|(slot, entry)| entry.thread.clone().map(|thread| (slot, thread))).collect()
    }

    /// Counts a thread that the watchdog abandoned (a write runtime or a shared thread), then wakes each wait for the
    /// counts through `changes`. The count is a change of the pool of its own: a wait that woke at the take-out of the
    /// thread and read the count before it would wait for one more change, which may never come.
    pub(crate) fn count_abandoned(&self, changes: &crate::queue::Changes) {
        self.state().abandoned += 1;
        changes.bump();
    }

    /// Closes the shared threads at the drop of the pool: each wait for a place ends, and each thread is given back for
    /// its drop.
    pub(crate) fn close(&self) -> Vec<RuntimeThread> {
        let threads: Vec<Arc<SharedThread>> = {
            let mut state = self.state();
            state.closed = true;
            state.slots.values_mut().filter_map(|slot| slot.thread.take()).collect()
        };
        self.changed.notify_waiters();
        self.retry.notify_all();
        threads.iter().filter_map(|thread| thread.take()).collect()
    }

    /// True for the threads of a serial pool (`PoolSettings::serial`).
    pub(crate) fn is_serial(&self) -> bool {
        self.serial
    }

    /// The places of a call of `memory` bytes (`None`: the memory of a place) on a thread: `call::places_of`, the same
    /// function that the engine of the thread counts with. The pool cuts a route memory to the whole places of a thread
    /// (`pool::route_memory_ceiling`), so a call never needs more places than a thread has.
    fn weight(&self, memory: Option<usize>) -> usize {
        crate::call::places_of(memory.unwrap_or(self.call_memory), self.call_memory)
    }

    /// The places that a thread whose runtimes have `loaded` bytes gives at one time: each place holds the loaded size,
    /// the growth cap and the call memory (`pool::place_bytes`, G125). At least 1, and at most `places`.
    fn capacity(&self, loaded: usize) -> usize {
        crate::pool::places_at(self.thread_memory, loaded, self.call_memory, self.places)
    }

    /// The places that route calls, registry calls and listener calls take at most now (`pool::route_cap_of`) of the
    /// places that the threads of the current generation give at the loaded size of their runtimes. A pool with only 2
    /// or 3 places (an org of a shard) gives routes 2, so that a held `stream` call leaves a normal route a place; its
    /// `after` runs and jobs then wait while 2 routes run, and get their turn by `claimed`. A slot whose thread is gone
    /// (it ended, or a new one loads) gives no places until its new thread is in the slot.
    fn route_cap(&self, state: &State) -> usize {
        let places: usize = state
            .slots
            .iter()
            .filter(|(_, slot)| !slot.old)
            .filter_map(|(_, slot)| slot.thread.as_ref())
            .map(|thread| thread.runtime().as_ref().map_or(0, |runtime| self.capacity(runtime.loaded_bytes())))
            .sum();
        crate::pool::route_cap_of(self.route_calls, places)
    }

    /// The places that `stream` route calls take at most when the route cap is `route_cap` (`pool::stream_cap_of`).
    fn stream_cap(&self, route_cap: usize) -> usize {
        crate::pool::stream_cap_of(self.stream_calls, route_cap)
    }

    /// True when a `stream` call of `weight` places can never run at the places of now: the route cap is above 1, and
    /// the weight is above the stream cap (`pool::StreamFit::servable`).
    fn stream_unservable(&self, state: &State, weight: usize) -> bool {
        let route_cap = self.route_cap(state);
        route_cap > 1 && weight > self.stream_cap(route_cap)
    }

    /// True when the caps admit a call of `class` and `weight` places now, at the route cap `route_cap`.
    fn under_caps(&self, state: &State, class: Class, weight: usize, route_cap: usize) -> bool {
        // A cap of `cap` places takes `weight` more places when they fit, or when the class holds none: a call that is
        // larger than the cap runs alone in it, and never waits for ever.
        let fits = |taken: usize, cap: usize| taken.saturating_add(weight) <= cap || (taken == 0 && cap > 0);
        // Route calls, registry calls and listener calls share one half of the places, so `after` runs keep the other
        // (ruling 5 of 3c-1, ruling 11 of 3c-2), also when the loaded size leaves fewer places than `route_calls` counts.
        let half_free = fits(state.route + state.registry + state.listener, route_cap);
        match class {
            Class::After => fits(state.after, self.after_calls),
            Class::Job => true,
            Class::Route => half_free,
            // A stream call has no exception for a call larger than the cap while the route cap is above 1: such a call
            // would take the place that the stream cap keeps for normal routes, for all the time that its body arrives.
            Class::StreamRoute => {
                let stream_cap = self.stream_cap(route_cap);
                let stream_fits = if route_cap > 1 {
                    state.route_stream.saturating_add(weight) <= stream_cap
                } else {
                    fits(state.route_stream, stream_cap)
                };
                half_free && stream_fits
            }
            Class::Registry => half_free && fits(state.registry, self.registry_calls),
            Class::Listener => half_free && fits(state.listener, self.listener_calls),
        }
    }

    /// The kept places of the thread of `slot` and the places that it gives at one time; `None` with no thread.
    fn room(&self, slot: &Slot) -> Option<(usize, usize)> {
        let thread = slot.thread.as_ref()?;
        // The kept places of a thread only grow: a kept runtime is never dropped, so its places come free only with a new
        // thread in the slot, and each path that ends or adds a thread wakes the waiters.
        let kept = thread.runtime().as_ref().map_or(usize::MAX, RuntimeThread::kept_places);
        let capacity = thread.runtime().as_ref().map_or(0, |runtime| self.capacity(runtime.loaded_bytes()));
        Some((kept, capacity))
    }

    /// True when a caller of `claim` could run on `slot` with no call there: it is of a generation that the caller takes,
    /// and its kept runtimes leave the places.
    fn could_run(&self, slot: &Slot, claim: Claim) -> bool {
        let Some((kept, capacity)) = self.room(slot) else { return false };
        wanted(slot, claim.only) && kept.saturating_add(claim.weight.min(capacity)) <= capacity
    }

    /// Gives each raised claim its target: of the slots where it could run, the one with the fewest places taken (the
    /// lowest number at a tie). A claim gets it at its first poll and keeps it: a target that moved to a thread with fewer
    /// places could reach one that took later calls while it was not reserved, with no end. It gets another slot only
    /// when its own can never run it (its generation is not wanted or ended, or kept runtimes leave too few places); a
    /// slot whose new thread loads stays.
    fn aim(&self, state: &mut State) {
        let State { claims, slots, .. } = state;
        for claim in claims.values_mut().filter(|claim| claim.weight > 1) {
            let wish = *claim;
            let keeps = wish
                .target
                .and_then(|number| slots.get(number))
                .is_some_and(|slot| if slot.thread.is_some() { self.could_run(slot, wish) } else { wanted(slot, wish.only) && !slot.old });
            if !keeps {
                claim.target = slots
                    .iter()
                    .filter(|(_, slot)| self.could_run(slot, wish))
                    .min_by_key(|(number, slot)| (slot.places, *number))
                    .map(|(number, _)| number);
            }
        }
    }

    /// True when a caller that is not a route call, and that waits since before `arrival`, is owed the next free places
    /// of the slot `number`. Without this, route calls that do not stop take each place of a small pool (2 places, route
    /// cap 2) before an `after` run or a job that waits. A waiter that its class cap or the order in its class stops, or
    /// that could run on no such slot, is owed nothing: the places would stay empty. A waiter of 1 place is owed each
    /// slot where it could run. A raised waiter is owed its target only (`aim`), so that the other threads go on. The
    /// target takes no later call, but it takes the registry entries of its own calls (`slot_of_holder`): its places can
    /// rise for them, and each entry ends before its caller, so the calls that it had still end it in their limits.
    fn claimed(&self, state: &State, number: usize, arrival: u64, route_cap: usize) -> bool {
        state.claims.range(..arrival).any(|(&earlier, &claim)| {
            if !in_order(state, claim.class, claim.head, earlier) || !self.under_caps(state, claim.class, claim.weight, route_cap) {
                return false;
            }
            (claim.weight == 1 || claim.target == Some(number)) && state.slots.get(number).is_some_and(|slot| self.could_run(slot, claim))
        })
    }

    /// The slot with `weight` free places and the fewest places taken, when the class is under its cap: a slot of the
    /// generation `only` (old or not), or with `None` a slot of the current generation. Each cap counts places. A caller
    /// of arrival number `arrival` gets no slot that an earlier waiter is owed (`claimed`), so a waiting `after` run or
    /// job of 1 place starts, at the latest, when the calls that held or waited for places at the start of its wait have
    /// ended.
    /// `None` for a caller at the head of its class, which waited before. A caller that a call with a place waits for
    /// (`slot_of_holder`) waits for no claim on the slot `holder` of that call, and for each claim on the other slots.
    fn choose(
        &self,
        state: &State,
        class: Class,
        only: Option<u64>,
        weight: usize,
        arrival: Option<u64>,
        holder: Option<usize>,
    ) -> Option<usize> {
        // A serial pool (a fresh seed run) runs one call at a time, of any class: the seed gives the same rows only if no
        // two calls draw ids or time in an order that the scheduler picks (ruling 32).
        if self.serial && state.slots.iter().any(|(_, slot)| slot.calls > 0) {
            return None;
        }
        let route_cap = self.route_cap(state);
        if !self.under_caps(state, class, weight, route_cap) {
            return None;
        }
        let mut best: Option<(usize, usize)> = None;
        for (index, slot) in state.slots.iter() {
            if !wanted(slot, only) {
                continue;
            }
            let Some((kept, capacity)) = self.room(slot) else { continue };
            // A call that needs more places than the thread has takes them all, so that it does not wait for ever.
            if slot.places.saturating_add(kept).saturating_add(weight.min(capacity)) > capacity {
                continue;
            }
            if holder != Some(index) && arrival.is_some_and(|arrival| self.claimed(state, index, arrival, route_cap)) {
                continue;
            }
            if best.is_none_or(|(_, places)| slot.places < places) {
                best = Some((index, slot.places));
            }
        }
        best.map(|(index, _)| index)
    }
}

/// One place on a shared thread: the right to one call runtime there. Dropping it frees the place.
pub struct Place {
    shared: Arc<Shared>,
    /// The id of the place in `State::unstarted` and `State::reserved`.
    id: u64,
    slot: usize,
    class: Class,
    thread: Arc<SharedThread>,
    /// The generation of the thread: its table, its source map and its build id.
    generation: Arc<Generation>,
    /// The memory limit of the runtime of the call (`CallStart::memory_bytes`); `None`: the one of the thread.
    memory: Option<usize>,
    /// The places of the thread that the call holds (`Threads::weight` of `memory`).
    weight: usize,
}

impl Place {
    /// The table of the generation of the place: a call on the place names its function by an index of this table.
    #[must_use]
    pub fn registrations(&self) -> Arc<Registrations> {
        self.generation.registrations.clone()
    }

    /// The build id of the generation of the place, for the span of its call.
    #[must_use]
    pub fn build_id(&self) -> &str {
        self.generation.build_id()
    }

    /// The key of the pool of the place, for the `pool` field of the span of its call (plan 9-1, Task 10: each log line
    /// of a call names the pool that ran it). `None` after the drop of the pool began.
    pub(crate) fn pool_key(&self) -> Option<crate::PoolKey> {
        self.shared.pool.get().and_then(Weak::upgrade).map(|pool| pool.key())
    }

    /// The number of the generation of the place.
    pub(crate) fn generation(&self) -> &Arc<Generation> {
        &self.generation
    }

    /// The pool of the place; `None` after the drop of the pool began.
    pub(crate) fn pool(&self) -> Option<Arc<crate::Pool>> {
        self.shared.pool.get().and_then(Weak::upgrade)
    }

    /// The memory limit that the place was given for (`None`: the one of the thread).
    pub(crate) fn memory(&self) -> Option<usize> {
        self.memory
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let threads = &self.shared.threads;
        let ended = {
            let mut state = threads.state();
            // The last call of an old thread ends the thread (spec 7.6).
            let mut ended = None;
            let weight = self.weight;
            if let Some(slot) = state.slots.get_mut(self.slot) {
                slot.calls = slot.calls.saturating_sub(1);
                slot.places = slot.places.saturating_sub(weight);
                // An old thread whose generation has a hold stays for the `after` runs of that generation; the last
                // hold ends it (`Threads::end_idle`).
                if slot.old && slot.calls == 0 && !slot.held() {
                    ended = slot.thread.take();
                }
            }
            state.slots.forget_done();
            if self.class == Class::After {
                state.after = state.after.saturating_sub(weight);
            }
            if self.class.is_route() {
                state.route = state.route.saturating_sub(weight);
            }
            if self.class == Class::StreamRoute {
                state.route_stream = state.route_stream.saturating_sub(weight);
            }
            if self.class == Class::Registry {
                state.registry = state.registry.saturating_sub(weight);
            }
            if self.class == Class::Listener {
                state.listener = state.listener.saturating_sub(weight);
            }
            state.unstarted.remove(&self.id);
            // A count at the head that no wait took over (the future of the call was dropped) is given back.
            if state.reserved.remove(&self.id) {
                let head = &mut state.head[self.class.index()];
                *head = head.saturating_sub(1);
            }
            ended
        };
        if let Some(runtime) = ended.and_then(|thread| thread.take()) {
            // The drop joins the thread: not here, where an async task drops its place.
            drop_later(&self.shared, runtime);
        }
        threads.changed.notify_waiters();
        self.shared.changes.bump();
    }
}

/// Counts a caller of `place` that waits, until its drop.
struct Waiting<'a> {
    shared: &'a Shared,
    class: Class,
    head: bool,
    /// The arrival number of a raised call that holds its class (`State::held`); the drop gives it back.
    held: Option<u64>,
    /// The arrival number of its claim (`State::claims`); the drop takes the claim away.
    claim: Option<u64>,
}

impl<'a> Waiting<'a> {
    /// Counts a caller of `class` that waits, at the head of its class or not.
    fn count(shared: &'a Shared, state: &mut State, class: Class, head: bool) -> Waiting<'a> {
        if head {
            state.head[class.index()] += 1;
        } else {
            state.waiting += 1;
        }
        Waiting { shared, class, head, held: None, claim: None }
    }

    /// Records what a caller that is not a route call asks for, at its arrival number. A later poll keeps the record,
    /// with its target.
    fn claim(&mut self, state: &mut State, arrival: u64, claim: Claim) {
        if !claim.class.is_route() {
            state.claims.entry(arrival).or_insert(claim);
            self.claim = Some(arrival);
        }
    }

    /// Holds the class for the raised caller of arrival number `arrival`: later callers of the class wait behind it.
    fn hold(&mut self, state: &mut State, arrival: u64) {
        if self.held.is_none() {
            state.held[self.class.index()].insert(arrival);
            self.held = Some(arrival);
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        {
            let mut state = self.shared.threads.state();
            if self.head {
                let head = &mut state.head[self.class.index()];
                *head = head.saturating_sub(1);
            } else {
                state.waiting = state.waiting.saturating_sub(1);
            }
            // A raised caller that took its place, or whose wait ended (its limit, a cancel, the end of the pool),
            // lets the later callers of its class go; the notify below wakes them.
            if let Some(arrival) = self.held {
                state.held[self.class.index()].remove(&arrival);
            }
            if let Some(arrival) = self.claim {
                state.claims.remove(&arrival);
            }
        }
        // A call at the head that took its place lets the others try again.
        self.shared.threads.changed.notify_waiters();
        self.shared.changes.bump();
    }
}

/// The stall of the one call of a serial pool: the call waits for time only. The wait that it holds is registered with
/// the clock, so the clock knows the time that the run moves it to. Anything else that the call does, or its end, ends
/// the stall.
struct Stall<'a> {
    signal: &'a tokio::sync::watch::Sender<bool>,
    held: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Stall<'_> {
    fn engage(&mut self, wait: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>) {
        self.held = Some(wait);
        self.signal.send_replace(true);
    }

    fn release(&mut self) {
        if self.held.take().is_some() {
            self.signal.send_replace(false);
        }
    }
}

impl Drop for Stall<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

/// Cuts a call at its drop while it is armed: the future of `Place::run` was dropped before the end of the call.
struct CutOnDrop {
    thread: Arc<SharedThread>,
    call: u64,
    armed: bool,
}

impl Drop for CutOnDrop {
    fn drop(&mut self) {
        if self.armed
            && let Some(runtime) = self.thread.runtime().as_ref()
        {
            let _ = runtime.cut(self.call);
        }
    }
}

/// The hold of the writer by one attempt of a call (G107): while it is held, the thread of the call starts no new call.
enum Hold {
    /// The call holds no open transaction.
    Free,
    /// The call holds an open transaction; the future ends at the bound of the hold (`hold_end`).
    Held(Pin<Box<dyn Future<Output = ()> + Send>>),
    /// The bound of the hold passed while the transaction stays open: no new hold for this transaction.
    Spent,
}

impl Hold {
    /// Ends at the bound of a held hold; never for another state.
    async fn bound(&mut self) {
        match self {
            Hold::Held(end) => end.as_mut().await,
            Hold::Free | Hold::Spent => std::future::pending().await,
        }
    }
}

/// Ends the hold of the writer of the call `call` at the end of its attempt, on every path (fail-closed). The end of the
/// call on its thread also ends it (`Control::forget`, `Control::end`); this covers a hold that the attempt set after
/// that end.
struct ReleaseOnDrop {
    thread: Arc<SharedThread>,
    call: u64,
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        if let Some(runtime) = self.thread.runtime().as_ref() {
            runtime.release_writer(self.call, false);
        }
    }
}

/// Ends at the bound of a hold of the writer that ends at `end` on the clock of the pool's timer. In a test that holds
/// the limits (or on a held timer), it ends at a wake of the test (`wake_limits`) when the timer is past `end`. Unlike
/// `call_limit`, it does not count in `started_limits`. Such a held hold notes `writer_hold:waits` at each check before
/// its end and `writer_hold:ends` at its end, so that a test knows the answer of the check of a wake.
async fn hold_end(shared: Arc<Shared>, end: Instant) {
    #[cfg(feature = "test-support")]
    {
        let threads = &shared.threads;
        let held = threads.state().tests.hold_limits || ferrobase_data::timer_is_held(shared.timer.as_ref());
        if held {
            loop {
                let notified = threads.limits.notified();
                let mut notified = std::pin::pin!(notified);
                notified.as_mut().enable();
                if shared.timer.now() >= end {
                    threads.note_for_tests("writer_hold:ends", &shared.changes);
                    return;
                }
                threads.note_for_tests("writer_hold:waits", &shared.changes);
                notified.await;
            }
        }
    }
    tokio::time::sleep(end.saturating_duration_since(shared.timer.now())).await;
}

tokio::task_local! {
    /// The pool (the address of its `Shared`) and the slot of the call that the task runs on a place. A service that the
    /// call waits for runs in the same task (`side.rs`): a place that it asks for on that slot, for example for a
    /// registry entry, must not wait for a claim, because the claim can wait for the place of this call. A claim on
    /// another slot waits for no place of this call, so it applies.
    static HOLDER: (usize, usize);
}

/// The slot of the place that the call of this task holds in the pool `shared`; `None` in each other task.
fn slot_of_holder(shared: &Arc<Shared>) -> Option<usize> {
    HOLDER.try_with(|&(pool, slot)| (pool == Arc::as_ptr(shared).addr()).then_some(slot)).ok().flatten()
}

/// How one attempt of a call on a thread ended.
enum Attempt {
    Ended(Result<String, CallError>),
    /// The thread ended before it started the call: the call starts again on a thread that lives.
    NotStarted,
}

/// Waits for a place of `class`. `None` when the pool ends.
pub(crate) async fn place(shared: &Arc<Shared>, class: Class) -> Option<Place> {
    match wait_for_place(shared, class, None, None, None).await {
        PlaceWait::Place(place) => Some(place),
        PlaceWait::Closed | PlaceWait::Gone | PlaceWait::Refused => None,
    }
}

/// How a wait for a place ended.
pub(crate) enum PlaceWait {
    /// The place.
    Place(Place),
    /// The pool ended.
    Closed,
    /// No thread of the generation that the wait asked for is left, and none starts (an old generation whose threads
    /// ended).
    Gone,
    /// The call can never get its places now (`Threads::stream_unservable`): only a `stream` route call gets this.
    Refused,
}

/// Waits for a place of `class` on a thread of the generation `generation`, old or current: the place of an `after`
/// run, which keeps the generation of its commit (the ruling after review 6 of 3a).
pub(crate) async fn place_of(shared: &Arc<Shared>, class: Class, generation: u64) -> PlaceWait {
    wait_for_place(shared, class, None, Some(generation), None).await
}

/// As [`place_of`], for a call whose runtime has the memory limit `memory` (`None`: the one of the thread): the place
/// holds the places of that memory (ruling 16 of user-sql-read).
pub(crate) async fn place_of_memory(shared: &Arc<Shared>, class: Class, generation: u64, memory: Option<usize>) -> PlaceWait {
    wait_for_place(shared, class, None, Some(generation), memory).await
}

/// Waits for a place of `class` for the caller `waiting`, when it is counted already. A caller at the head of its
/// class (a call whose thread ended before it started) goes before each other caller of that class; a caller of the
/// other class does not wait for it. A raised caller (more than one place) whose places are not free holds its class:
/// each caller of that class that came after it waits until it has its places or leaves its wait; a caller that came
/// before it does not wait for it. The caller starts a new thread in each slot whose thread ended and whose restart
/// helper does not run; while callers wait, that helper itself tries again (`restart`).
async fn wait_for_place<'a>(
    shared: &'a Arc<Shared>,
    class: Class,
    mut waiting: Option<Waiting<'a>>,
    only: Option<u64>,
    memory: Option<usize>,
) -> PlaceWait {
    let threads = &shared.threads;
    let head = waiting.as_ref().is_some_and(|waiting| waiting.head);
    let weight = threads.weight(memory);
    let holder = slot_of_holder(shared);
    let mut arrival: Option<u64> = None;
    loop {
        let notified = threads.changed.notified();
        let mut notified = std::pin::pin!(notified);
        notified.as_mut().enable();
        let restarts: Vec<usize> = {
            let mut state = threads.state();
            if state.closed {
                return PlaceWait::Closed;
            }
            let arrival = match arrival {
                Some(arrival) => arrival,
                None => {
                    let next = state.next_arrival;
                    state.next_arrival += 1;
                    *arrival.insert(next)
                }
            };
            threads.aim(&mut state);
            // A stream call that can never run is refused before it waits: a wait would hold the stream class (below) for
            // all of the wait of the route, and each other stream call would wait behind it.
            if class == Class::StreamRoute && threads.stream_unservable(&state, weight) {
                drop(state);
                drop(waiting);
                return PlaceWait::Refused;
            }
            if in_order(&state, class, head, arrival)
                && let Some(slot) = threads.choose(&state, class, only, weight, (!head).then_some(arrival), holder)
                && let Some(thread) = state.slots[slot].thread.clone()
            {
                state.slots[slot].calls += 1;
                state.slots[slot].places += weight;
                if class == Class::After {
                    state.after += weight;
                }
                if class.is_route() {
                    state.route += weight;
                }
                if class == Class::StreamRoute {
                    state.route_stream += weight;
                }
                if class == Class::Registry {
                    state.registry += weight;
                }
                if class == Class::Listener {
                    state.listener += weight;
                }
                let id = state.next_place;
                state.next_place += 1;
                state.unstarted.insert(id, (slot, class));
                let generation = state.slots[slot].generation.clone();
                // The order of the grants, which spec 7.5 sets (the JS of two calls with places can start in either
                // order), for a test.
                #[cfg(feature = "test-support")]
                state.tests.seen.push(format!("place:{class:?}{}", if head { ":head" } else { "" }));
                drop(state);
                drop(waiting);
                shared.changes.bump();
                return PlaceWait::Place(Place { shared: shared.clone(), id, slot, class, thread, generation, memory, weight });
            }
            let waiter = waiting.get_or_insert_with(|| Waiting::count(shared, &mut state, class, false));
            // A raised caller (more than one place) holds its class while it waits: else lighter callers that come
            // later take each place that frees, and it never gets its places together. A caller at the head goes
            // first anyway.
            if weight > 1 && !head {
                waiter.hold(&mut state, arrival);
            }
            waiter.claim(&mut state, arrival, Claim { class, only, weight, head, target: None });
            threads.aim(&mut state);
            let empty: Vec<usize> = state
                .slots
                .iter()
                .filter(|(_, entry)| entry.thread.is_none() && !entry.restarting && !entry.old)
                .map(|(slot, _)| slot)
                .collect();
            for slot in &empty {
                state.slots[*slot].restarting = true;
            }
            // An old generation is never started again: with no thread of it left, the wait is over.
            if let Some(number) = only
                && !state.slots.values().any(|slot| slot.generation.number == number && (slot.thread.is_some() || slot.restarting))
            {
                drop(state);
                drop(waiting);
                for slot in empty {
                    restart(shared.clone(), slot, None);
                }
                return PlaceWait::Gone;
            }
            empty
        };
        shared.changes.bump();
        for slot in restarts {
            restart(shared.clone(), slot, None);
        }
        notified.await;
    }
}

/// The thread of `slot` ended (`reason`): the pool takes it out of the slot, drops it on a helper thread, and starts
/// a new thread in the slot. A thread that is not in the slot any more is left.
///
/// Under the same lock, before the slot loses its thread and before the restart, each place of the slot whose call
/// has not started is counted at the head of its class (spec 7.5): no other call of that class can take a place, on
/// the new thread or another one, before those calls, whichever attempt sees the end of the thread first.
pub(crate) fn thread_ended(shared: &Arc<Shared>, slot: usize, thread: &Arc<SharedThread>, reason: &'static str) {
    let calls = {
        let mut state = shared.threads.state();
        let here = state.slots.get(slot).and_then(|entry| entry.thread.as_ref()).is_some_and(|current| Arc::ptr_eq(current, thread));
        if !here || state.closed {
            return;
        }
        let unstarted: Vec<(u64, Class)> =
            state.unstarted.iter().filter(|(_, (of, _))| *of == slot).map(|(id, (_, class))| (*id, *class)).collect();
        for (id, class) in unstarted {
            if state.reserved.insert(id) {
                state.head[class.index()] += 1;
            }
        }
        let entry = &mut state.slots[slot];
        entry.thread = None;
        // An old thread is not started again (spec 7.6): its jobs that did not start go to the current generation.
        entry.restarting = !entry.old;
        let ended = (entry.calls, entry.old);
        state.slots.forget_done();
        ended
    };
    let (calls, old) = calls;
    drop_later(shared, thread.take());
    if old {
        tracing::warn!(
            kind = "shared",
            reason,
            calls,
            slot,
            "runtime_recreated: a shared thread of an old generation ended; it is not started again"
        );
        shared.threads.changed.notify_waiters();
        shared.changes.bump();
        return;
    }
    restart(shared.clone(), slot, Some((reason, calls)));
}

/// The watchdog found the shared thread of `slot` stuck in a turn of the call `running`.
pub(crate) fn abandon(shared: &Arc<Shared>, slot: usize, thread: &Arc<SharedThread>, running: u64) {
    *thread.end.lock().unwrap_or_else(PoisonError::into_inner) = Some(ThreadEnd::Abandoned { running });
    shared.threads.count_abandoned(&shared.changes);
    thread_ended(shared, slot, thread, "thread_abandoned");
}

/// Drops a runtime thread (or the last handle of one) on a helper thread: a drop waits for the end of the thread, at
/// most `THREAD_GRACE`, and then abandons it (with the log of the pool).
pub(crate) fn drop_later<T: Send + 'static>(shared: &Shared, thread: T) {
    let dispatch = shared.dispatch.clone();
    let spawned = ferrobase_log::thread("ferrobase-js-drop").spawn(move || {
        tracing::dispatcher::with_default(&dispatch, || drop(thread));
    });
    if let Err(error) = spawned {
        tracing::error!("a helper thread for the drop of a runtime thread did not start; the runtime thread is left: {error}");
    }
}

/// What one load of a restart helper did.
enum Loaded {
    /// The slot has its new thread.
    Installed,
    /// The pool closed: the new thread is dropped.
    Closed(RuntimeThread),
    /// The load failed while callers wait: the helper waits one load limit and tries again.
    FailedWhileWaited(LoadError),
    /// The load failed and no caller waits: the slot stays empty, and the next caller of `place` tries again.
    Failed(LoadError),
}

/// Starts a new thread in the shared slot `slot` on a helper thread, at most one helper for each slot. On success the
/// slot gets the thread, the restart is counted, and `ended` (the reason and the calls of the thread before) is logged.
/// A load that fails is logged one time. While callers of `place` wait, the helper waits the load limit and loads
/// again, so that a slot whose callers all wait is never left empty; with no caller that waits the slot stays empty,
/// and the next caller of `place` starts a helper.
fn restart(shared: Arc<Shared>, slot: usize, ended: Option<(&'static str, usize)>) {
    let dispatch = shared.dispatch.clone();
    let helper = shared.clone();
    let spawned = ferrobase_log::thread("ferrobase-js-restart").spawn(move || {
        let shared = helper;
        tracing::dispatcher::with_default(&dispatch, || {
            loop {
                let loaded = load_slot(&shared, slot);
                let again = match loaded {
                    Loaded::Installed => {
                        let (reason, calls) = ended.unwrap_or(("thread_ended", 0));
                        tracing::warn!(
                            kind = "shared",
                            reason,
                            calls,
                            slot,
                            "runtime_recreated: a shared thread ended; a new thread loaded the bundle"
                        );
                        false
                    }
                    Loaded::Closed(thread) => {
                        drop(thread);
                        false
                    }
                    Loaded::FailedWhileWaited(error) => {
                        tracing::error!(
                            slot,
                            code = error.code(),
                            "runtime_start_failed: the new shared thread did not start; calls wait, and the pool tries again after the load limit: {error}"
                        );
                        true
                    }
                    Loaded::Failed(error) => {
                        tracing::error!(
                            slot,
                            code = error.code(),
                            "runtime_start_failed: the new shared thread did not start; the next call tries again: {error}"
                        );
                        false
                    }
                };
                shared.threads.changed.notify_waiters();
                shared.changes.bump();
                shared.watch.notify_one();
                if !again || !pace(&shared, slot) {
                    return;
                }
            }
        });
    });
    if let Err(error) = spawned {
        tracing::error!(slot, "a helper thread for the restart of a shared thread did not start: {error}");
        shared.threads.state().slots[slot].restarting = false;
        shared.threads.changed.notify_waiters();
        shared.changes.bump();
    }
}

/// One load of a new thread for the slot `slot`. The slot stays `restarting` only when the helper loads again.
fn load_slot(shared: &Shared, slot: usize) -> Loaded {
    let generation = shared.threads.state().slots[slot].generation.clone();
    let started = start_shared(shared, &generation);
    let mut state = shared.threads.state();
    #[cfg(feature = "test-support")]
    {
        state.tests.attempts += 1;
    }
    let waited = state.waiting + state.head.iter().sum::<usize>() > 0;
    // A slot that a swap made old while it loaded takes no thread (spec 7.6).
    let old = state.slots[slot].old;
    let (loaded, again) = match started {
        Ok(thread) if state.closed || old => (Loaded::Closed(thread), false),
        Ok(thread) => {
            thread.on_turn(shared.watch.clone());
            state.slots[slot].thread = Some(Arc::new(SharedThread::new(thread)));
            state.recreations += 1;
            (Loaded::Installed, false)
        }
        Err(error) if waited && !state.closed && !old => (Loaded::FailedWhileWaited(error), true),
        Err(error) => (Loaded::Failed(error), false),
    };
    state.slots[slot].restarting = again;
    state.slots.forget_done();
    loaded
}

/// The wait of a restart helper of `slot` before its next load: the load limit, so that a load that fails fast does
/// not run in a loop. In a test that paces the restarts, one step of the test. False when the pool closed (the slot is
/// then no longer `restarting`).
fn pace(shared: &Shared, slot: usize) -> bool {
    let threads = &shared.threads;
    let mut state = threads.state();
    #[cfg(feature = "test-support")]
    if state.tests.paced {
        state.tests.parked += 1;
        drop(state);
        shared.changes.bump();
        state = threads.state();
        while state.tests.steps == 0 && !state.closed && !state.slots[slot].old {
            state = threads.retry.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        state.tests.steps = state.tests.steps.saturating_sub(1);
        state.tests.parked -= 1;
        return still_open(shared, state, slot);
    }
    // A load limit too large for an `Instant` is a wait that ends only at the close.
    let end = Instant::now().checked_add(threads.start.settings.load_limit);
    while !state.closed && !state.slots[slot].old {
        let Some(end) = end else {
            state = threads.retry.wait(state).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let rest = end.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            break;
        }
        state = threads.retry.wait_timeout(state, rest).unwrap_or_else(PoisonError::into_inner).0;
    }
    still_open(shared, state, slot)
}

/// True when the pool is open; else the slot `slot` is no longer `restarting`.
fn still_open(shared: &Shared, mut state: MutexGuard<'_, State>, slot: usize) -> bool {
    if state.closed || state.slots[slot].old {
        state.slots[slot].restarting = false;
        state.slots.forget_done();
        drop(state);
        shared.changes.bump();
        return false;
    }
    true
}

/// Starts one shared thread of `generation`; its table must be the table of the generation.
pub(crate) fn start_shared(shared: &Shared, generation: &Generation) -> Result<RuntimeThread, LoadError> {
    let (thread, raw): (RuntimeThread, Vec<RawRegistration>) = RuntimeThread::start_mapped(
        &shared.threads.start.settings,
        shared.threads.start.kind,
        shared.timer.clone(),
        generation.stacks.clone(),
        shared.shares(generation),
    )?;
    if !same_table(&raw, &generation.table) {
        return Err(LoadError::RegistrationDiffers);
    }
    Ok(thread)
}

/// Moves each event that waits in `events` to the end of `later`, in its order. True when a `Started` is among them.
fn started_in_channel(events: &mut tokio::sync::mpsc::UnboundedReceiver<CallEvent>, later: &mut VecDeque<CallEvent>) -> bool {
    let mut started = false;
    while let Ok(event) = events.try_recv() {
        started |= matches!(event, CallEvent::Started);
        later.push_back(event);
    }
    started
}

/// True when `text` is a request of the database primitive: a JSON object that is not a side request.
fn is_database(text: &str) -> bool {
    is_primitive(text) && side_kind(text).is_none()
}

/// True for a request that the call serves while a request of the database primitive waits: a side request, and in a
/// build with the feature `test-support` the note `mark:<name>` (an event that no one answers, so no order holds it).
fn is_at_once(text: &str) -> bool {
    #[cfg(feature = "test-support")]
    if text.starts_with("mark:") {
        return true;
    }
    side_kind(text).is_some()
}

/// The limit of the pool side of one call, which the attempts of the call share. It ends at the limit of the call from
/// its first attempt; an `after` run or a job that starts gets a new end (`rearm`), its start plus its limit (G105).
struct CallLimit {
    shared: Arc<Shared>,
    limit: Duration,
    /// In a test that holds the limits: the count of `end_limits` that the first poll of the limit read (`None` when the
    /// limits are not held). A rearm keeps it: an `end_limits` after the first poll still ends the call, and the rearm
    /// does not count as a new limit in `started_limits`.
    #[cfg(feature = "test-support")]
    held: Arc<std::sync::OnceLock<Option<u64>>>,
    ended: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl CallLimit {
    /// The limit `limit` of a call, which ends at `end` on the clock of the pool's timer.
    fn new(shared: Arc<Shared>, limit: Duration, end: Instant) -> CallLimit {
        let mut call_limit = CallLimit {
            shared,
            limit,
            #[cfg(feature = "test-support")]
            held: Arc::new(std::sync::OnceLock::new()),
            ended: Box::pin(std::future::pending()),
        };
        call_limit.ended = call_limit.ending_at(end);
        call_limit
    }

    /// The limit now ends at `end`. Its wall time runs again from its first poll: the next poll of the attempt, or, in a
    /// build with `test-support`, the poll of `prime` here at the rearm. A held limit of such a build does not run by wall
    /// time: it ends at an `end_limits` of the test after the first poll of the limit before the rearm (a rearm keeps that
    /// start), or at a wake of the test when the pool's timer is past `end`.
    fn rearm(&mut self, end: Instant) {
        self.ended = self.ending_at(end);
        #[cfg(feature = "test-support")]
        self.prime();
    }

    /// The future of the limit that ends at `end`.
    fn ending_at(&self, end: Instant) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        #[cfg(feature = "test-support")]
        let ended = call_limit(self.shared.clone(), self.limit, end, self.held.clone());
        #[cfg(not(feature = "test-support"))]
        let ended = call_limit(self.shared.clone(), self.limit, end);
        Box::pin(ended)
    }

    /// Polls the rearmed limit once, at the rearm: in a test that holds the limits, it waits for a wake of the test from
    /// here, so that a wake after the start of the call (which the test sees by a request of the call) reaches it,
    /// also when the attempt has not polled it again yet. The next poll of the attempt gives it its own waker.
    #[cfg(feature = "test-support")]
    fn prime(&mut self) {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        if self.ended.as_mut().poll(&mut context).is_ready() {
            // An ended future must not be polled again; the next poll of the attempt sees the end.
            self.ended = Box::pin(std::future::ready(()));
        }
    }

    /// Ends when the limit has passed. A drop of this future keeps the limit: the next call goes on with it.
    async fn ended(&mut self) {
        self.ended.as_mut().await;
    }
}

/// The note of the requests of the calls (`Pool::wait_for_requests_for_tests`) that a held limit of a call records when a
/// wake of the test (`wake_limits`) found it not past its end: a test waits for it to know that the wake did not end the
/// call.
#[cfg(feature = "test-support")]
pub const LIMIT_HELD_AFTER_WAKE: &str = "limit_held_after_wake";

/// Ends when the limit `limit` of a call has passed: wall time from the first poll, which `Place::run` makes at its
/// first attempt (and the attempt that started an `after` run or a job, after its rearm). In a test that holds the
/// limits, it ends at the next `end_limits` of the test after the first poll of the limit (`held`), or at a wake of the
/// test (`wake_limits`) when the pool's timer is past `end`.
async fn call_limit(
    shared: Arc<Shared>,
    limit: Duration,
    end: Instant,
    #[cfg(feature = "test-support")] held: Arc<std::sync::OnceLock<Option<u64>>>,
) {
    #[cfg(feature = "test-support")]
    {
        let threads = &shared.threads;
        // A held timer (`HookTimer::held`) holds the limits too: no limit ends by real time.
        let held_timer = ferrobase_data::timer_is_held(shared.timer.as_ref());
        // Only the first poll of the limit of a call reads the start and counts it; a rearm reads the same start.
        let start = *held.get_or_init(|| {
            let mut state = threads.state();
            let start = (state.tests.hold_limits || held_timer).then_some(state.tests.limits_ended);
            if start.is_some() {
                state.tests.started_limits += 1;
            }
            start
        });
        if let Some(start) = start {
            // The event that the test waits for before it moves the timer: the end of this limit is set.
            shared.changes.bump();
            let mut woken = false;
            loop {
                let notified = threads.limits.notified();
                let mut notified = std::pin::pin!(notified);
                notified.as_mut().enable();
                // The count comes before the check: when the test sees it, this poll has read the clock and ends the
                // limit, or not, by that read alone.
                if woken {
                    threads.state().tests.woken_limits += 1;
                    shared.changes.bump();
                }
                if threads.state().tests.limits_ended > start || shared.timer.now() >= end {
                    return;
                }
                if woken {
                    // The event that a test waits for to know that a wake did not end this limit.
                    threads.note_for_tests(LIMIT_HELD_AFTER_WAKE, &shared.changes);
                }
                notified.await;
                woken = true;
            }
        }
    }
    // A build without the feature `test-support` has no held timer.
    #[cfg(not(feature = "test-support"))]
    drop((shared, end));
    tokio::time::sleep(limit).await;
}

impl Place {
    /// Runs one call and gives its result as JSON text. A call that left work behind gives its own result. At the limit
    /// of the call, or when this future is dropped before the end, the call is cut (also while it waits and runs no JS).
    /// The CPU limit (`TopCall::limit`) counts in the engine. The wall backstop (`TopCall::wall_limit`) runs from the
    /// first attempt (the start of `run`, on the clock of the pool's timer): it covers each later attempt of the call and
    /// each wait for a new place after a thread that ended before it started the call. The wait for the first place is
    /// not in the limit. For an `after` run and a job that backstop is only the bound of the wait for the start: when the
    /// call starts on its thread, its backstop runs again from that start (G105). The other classes keep one backstop from
    /// the first attempt, because a client waits for their answer.
    ///
    /// # Errors
    ///
    /// The call threw, ran out of time or memory, could never end, its load failed, or its thread ended
    /// (`CallError::Recreated`) or was abandoned while it ran (`CallError::Abandoned`).
    pub async fn run(mut self, call: TopCall) -> Result<String, CallError> {
        let shared = self.shared.clone();
        let first = shared.timer.now();
        // The one wall backstop of the call (or, for an `after` run and a job, its start bound) runs from here; a new
        // place after a thread end does not start it again.
        let start_by = end_after(first, call.wall_limit);
        let mut limit = CallLimit::new(shared.clone(), call.wall_limit, start_by);
        loop {
            let holder = (Arc::as_ptr(&shared).addr(), self.slot);
            match HOLDER.scope(holder, self.attempt(&call, start_by, &mut limit)).await {
                Attempt::Ended(result) => return result,
                Attempt::NotStarted => {
                    let class = self.class;
                    // The end of the thread counted the call at the head of its class (`thread_ended`), before the
                    // slot could restart and before its place is freed: the wait takes that count over. A call that
                    // the end did not count (none is known) is counted here, still before the drop of its place.
                    let waiting = {
                        let mut state = shared.threads.state();
                        if state.reserved.remove(&self.id) {
                            Waiting { shared: &shared, class, head: true, held: None, claim: None }
                        } else {
                            Waiting::count(&shared, &mut state, class, true)
                        }
                    };
                    // A route call stays on the generation whose table it matched (ruling 31), a registry entry on the
                    // generation of its consumer call (ruling 7), and a listener call on the generation of its connection
                    // (spec 8.9); a job and an `after` run go to the current generation (ruling 3 of g88).
                    let only = (class.is_route() || class == Class::Registry || class == Class::Listener).then_some(self.generation.number);
                    // The new place holds the places of the same memory.
                    let memory = self.memory;
                    drop(self);
                    let next = async {
                        #[cfg(feature = "test-support")]
                        shared.threads.hold_requeue(&shared.changes).await;
                        wait_for_place(&shared, class, Some(waiting), only, memory).await
                    };
                    tokio::select! {
                        next = next => match next {
                            PlaceWait::Place(next) => self = next,
                            // A `stream` call that a new thread with fewer places can never take ends as well.
                            PlaceWait::Closed | PlaceWait::Gone | PlaceWait::Refused => {
                                return Err(CallError::Recreated("thread_ended"));
                            }
                        },
                        () = limit.ended() => return Err(CallError::Timeout(TimeoutOf::Call)),
                    }
                }
            }
        }
    }

    /// One attempt of `call` on the thread of the place, with the engine deadline `start_by` (on the clock of the pool's
    /// timer) and the limit of the pool `limit`, which the attempts of the call share. For an `after` run and a job,
    /// `start_by` bounds only the wait for the start: at its start the call gets its limit again from there (G105).
    async fn attempt(&self, call: &TopCall, start_by: Instant, limit: &mut CallLimit) -> Attempt {
        let shared = &self.shared;
        let target = match &call.target {
            // The table of this place's generation: the hook of the reference there, or the call fails closed.
            TopTarget::After { hook, collection, operation } => {
                match self.generation.registrations.after_of(&hook.package, collection, *operation, hook.ordinal, &hook.fingerprint) {
                    Some(index) => CallTarget::After { index },
                    None => {
                        let name = format!("after {collection}:{}:{}", operation.as_str(), hook.ordinal);
                        return Attempt::Ended(Err(CallError::UnknownJob(name)));
                    }
                }
            }
            // The table of this place's generation, not the one of the first place of the call.
            TopTarget::Job { package, name } | TopTarget::Trigger { package, name, .. } => {
                match self.generation.registrations.job_of(package, name) {
                    Some(index) => CallTarget::Job { index },
                    None => return Attempt::Ended(Err(CallError::UnknownJob(name.clone()))),
                }
            }
            // The entry is of the table that the request matched. The table of this place must have the same entry at
            // the same index (method, pattern, `public`, `stream`), else the call fails: it must never run another
            // function than the one that the request matched.
            TopTarget::Route { entry } => {
                let held = self.generation.registrations.all.get(entry.index).and_then(|registration| registration.route.as_ref());
                if held != Some(entry) {
                    return Attempt::Ended(Err(CallError::UnknownJob(format!("route {} {}", entry.method.as_str(), entry.pattern.text()))));
                }
                CallTarget::Route { index: entry.index }
            }
            // The same fail-closed rule as a route: the function of the table of this place must be the one that was found.
            TopTarget::Rpc { entry } => {
                let held = self.generation.registrations.all.get(entry.index).and_then(|registration| registration.rpc.as_ref());
                if held != Some(entry) {
                    return Attempt::Ended(Err(CallError::UnknownJob(format!("rpc {}", entry.full_name()))));
                }
                CallTarget::Rpc { index: entry.index }
            }
            // The same rule: the registration at the index has the page pattern that the page path matched.
            TopTarget::FrameAncestors { entry } => {
                let held = self.generation.registrations.all.get(entry.index).and_then(|registration| registration.frame.as_ref());
                if held != Some(entry) {
                    return Attempt::Ended(Err(CallError::UnknownJob(format!("frame ancestors {}", entry.pattern.text()))));
                }
                CallTarget::FrameAncestors { index: entry.index }
            }
            // The same rule: the registration at the index is the function of this rule of this channel.
            TopTarget::ChannelRule { index, of } => {
                let held = self.generation.registrations.all.get(*index).and_then(|registration| registration.channel_rule.as_ref());
                if held != Some(of) {
                    return Attempt::Ended(Err(CallError::UnknownJob(format!("channel rule {} {}", of.channel, of.rule.as_str()))));
                }
                CallTarget::ChannelRule { index: *index }
            }
            // The entry is a function entry of the registry in the table of this place's generation, or the call fails
            // closed: it never runs another function.
            TopTarget::Registry { name, index } => {
                let function = self
                    .generation
                    .registrations
                    .registries
                    .get(name)
                    .is_some_and(|entries| entries.iter().any(|entry| entry.index == *index && entry.value.is_none()));
                if !function {
                    return Attempt::Ended(Err(CallError::UnknownRegistryEntry { registry: name.clone(), index: *index }));
                }
                CallTarget::Registry { index: *index }
            }
            // The listener of the table of this place's generation, at the same index, or the call fails closed: it never
            // runs the handlers of another listener.
            TopTarget::Listener { name, index } => {
                let held = self.generation.registrations.listeners.get(name).is_some_and(|entry| entry.index == *index);
                if !held {
                    return Attempt::Ended(Err(CallError::UnknownJob(format!("listener {name}"))));
                }
                CallTarget::Listener { index: *index }
            }
            // The seed of the package in the table of this place's generation.
            TopTarget::Seed { package, .. } => match self.generation.registrations.seeds.get(package) {
                Some(index) => CallTarget::Seed { index: *index },
                None => return Attempt::Ended(Err(CallError::UnknownJob(format!("seed {package}")))),
            },
            // The build hook of the package in the table of this place's generation.
            TopTarget::Build { package, .. } => match self.generation.registrations.builds.get(package) {
                Some(index) => CallTarget::Build { index: *index },
                None => return Attempt::Ended(Err(CallError::UnknownJob(format!("build {package}")))),
            },
        };
        // The package of the call is the package of the registration of its target: a request of a global (the shared
        // natives) has no package of its own, and Rust serves it for this one.
        let Some(call_package) = self.generation.package_of(target) else {
            return Attempt::Ended(Err(CallError::UnknownJob("a call whose registration has no package".to_string())));
        };
        let id = shared.call_id();
        let services = self.attached_services();
        // The engine sends the events of the call to this future's tokio channel: no thread waits for them.
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        // The limit of an `after` run and of a job runs from its start on the thread, not from its place: a wait in the
        // mailbox of the thread does not take its time (G105). A client waits for the answer of each other class (a
        // route, a function, a registry entry, a listener call), so its one limit runs from its place. A seed keeps
        // its one limit too.
        let run_limit =
            (matches!(self.class, Class::After | Class::Job) && !matches!(call.target, TopTarget::Seed { .. })).then_some(call.wall_limit);
        // The deadline of the requests of the database primitive of this attempt: the run deadline after the start.
        let mut deadline = start_by;
        let start = CallStart {
            id,
            parent: None,
            target,
            input: call.input.clone(),
            origin: call.origin.clone(),
            deadline: start_by,
            run_limit,
            // The CPU time of the call's own turns (ruling 14 of g88); the deadline is the wall backstop.
            cpu: call.cpu_limit(),
            events: EventSink::Tokio(sender),
            // The caller polls `run` in the span of the call (`ferrobase.after`, `ferrobase.job`).
            trace: TraceContext::capture(),
            clock: services.clock.clone(),
            // `clock` is the clock of `Date` too.
            date_clock: None,
            // The permits of the fetches, the sends and the files of the call: the thread takes them as the JS asks.
            permits: Some(Arc::new(tokio::sync::Semaphore::new(self.shared.egress.per_call()))),
            // Only a seed call has a turn limit of its own (ruling 46).
            turn_limit: if matches!(call.target, TopTarget::Seed { .. }) { self.shared.seed_turn_limit } else { None },
            // The memory for which the place was given.
            memory_bytes: self.memory,
            ahead: self.class.is_ahead(),
        };
        let begun = match self.thread.runtime().as_ref() {
            Some(runtime) => runtime.begin(start).is_ok(),
            None => false,
        };
        if !begun {
            thread_ended(shared, self.slot, &self.thread, "thread_ended");
            return Attempt::NotStarted;
        }
        #[cfg(feature = "test-support")]
        shared.threads.count_begun(&shared.changes);
        let mut guard = CutOnDrop { thread: self.thread.clone(), call: id, armed: true };
        let mut started = false;
        // The writer scope of this call (spec 8.6): its own, not its thread's. Its drop at the end of the attempt drops
        // an open transaction, which the writer then rolls back.
        let mut scope = CallScope::Outside;
        // The hold of the writer of this call (G107): set from the pool's own writer scope only, never from the JS.
        let mut hold = Hold::Free;
        let _release = ReleaseOnDrop { thread: self.thread.clone(), call: id };
        // The writes of a job run count from 0 in each attempt (plan 2, Task 2B): an attempt whose thread ended before
        // the call started made no write.
        let trigger = match &call.target {
            TopTarget::Trigger { run, .. } => Some(run.clone()),
            _ => None,
        };
        let job = call.job.clone().map(|id| JobRun::new(id, trigger));
        // The side requests of the call that are in flight (ruling 11). Declared after `guard`, so that its drop (the
        // futures in flight) comes before the cut of the call, and no side answer reaches a call after its end.
        let mut side = Side::default();
        // The email proof of this attempt (R7): the side requests and each database request of the attempt share it, and
        // no other attempt, call or `after()` run sees it.
        let proof = Arc::new(crate::package_sessions::ProofSlot::default());
        let cancels = crate::user_reads::ReadCancels::default();
        // The wall end of this attempt for the side requests (ruling 27 of lane mail-gaps): `start_by` until the rearm
        // below sets the end that runs from the start.
        let call_end = crate::side::CallEnd::new(shared.timer.clone(), start_by);
        let context = self.side_context(services, call, &call_package, (&proof, cancels.clone()), call_end.clone());
        // The reads as a user of this call (`ctx.db.read`, ruling 3 of plan user-sql-read), beside its writer scope. Their
        // drop at the end of the attempt ends each read: it rolls back and gives its reader back to the pool.
        let mut reads = crate::user_reads::UserReads::new(cancels);
        // The events that came while a request of the database primitive waited, and that the call serves after it:
        // the database requests of one call keep their order (fact F2).
        let mut later: VecDeque<CallEvent> = VecDeque::new();
        // A serial pool tells that its one call waits for time only (`Pool::stalled`, ruling 33).
        let mut stall = Stall { signal: &shared.stalled, held: None };
        let mut parked = match self.thread.runtime().as_ref() {
            Some(runtime) if shared.threads.is_serial() => Some(runtime.parked()),
            _ => None,
        };
        loop {
            let next = match later.pop_front() {
                Some(event) => {
                    stall.release();
                    Some(event)
                }
                None => tokio::select! {
                    event = events.recv() => {
                        stall.release();
                        event
                    }
                    Some(answer) = side.next() => {
                        stall.release();
                        self.answer_side(id, answer);
                        continue;
                    }
                    // The thread is parked, no event waits in the channel, and the call has only timers open: it waits
                    // for time. The wait is registered with the clock before the pool says so, so the clock knows the
                    // time that the run has to move it to. The select is not biased, so this branch checks that no event
                    // waits in the channel before it engages; a turn sends its requests before its message ends, so an
                    // event that the turn made is in the channel before the count is 0.
                    Some(()) = async {
                        match parked.as_mut() {
                            Some(parked) => parked.wait_for(|pending| *pending == 0).await.ok().map(|_| ()),
                            None => None,
                        }
                    }, if stall.held.is_none() && side.only_timers_open() => {
                        if events.is_empty()
                            && let Some(wait) = side.wait_for_time()
                        {
                            stall.engage(wait);
                        }
                        continue;
                    }
                    // The bound of the hold passed: the thread may start calls again. The transaction goes on.
                    () = hold.bound() => {
                        if let Some(runtime) = self.thread.runtime().as_ref() {
                            runtime.release_writer(id, true);
                        }
                        hold = Hold::Spent;
                        continue;
                    }
                    () = limit.ended() => {
                        // The select takes a random first branch, so the end of the start bound of an `after` run or a
                        // job can win over a `Started` that is in the channel too (review Minor 1 of g105). A call that
                        // started is not cut by its start bound: the events go to `later` in their order, and the
                        // `Started` among them rearms the limit from the start.
                        if run_limit.is_some() && !started && started_in_channel(&mut events, &mut later) {
                            continue;
                        }
                        side.clear();
                        guard.armed = false;
                        if let Some(runtime) = self.thread.runtime().as_ref() {
                            let _ = runtime.cut(id);
                        }
                        return Attempt::Ended(Err(CallError::Timeout(TimeoutOf::Call)));
                    }
                },
            };
            match next {
                Some(CallEvent::Started) => {
                    started = true;
                    // The engine set the run deadline of the call at its start; the pool side follows it. The engine
                    // took its start time a little before this, so the engine's end comes first.
                    if let Some(run_limit) = run_limit {
                        deadline = end_after(shared.timer.now(), run_limit);
                        limit.rearm(deadline);
                        call_end.set(deadline);
                    }
                    self.started();
                    if let Some(route) = &call.route {
                        route.start(&context.streams, &context.head);
                    }
                }
                Some(CallEvent::Request { text, .. })
                    if is_database(&text) && self.thread.runtime().as_ref().is_some_and(|runtime| runtime.call_over(id)) =>
                {
                    // The answers of the call went over its memory limit (the M5 ruling): it ends `OutOfMemory`, and
                    // no more of its requests is served.
                }
                Some(CallEvent::Request { request, text, bytes, package }) if is_database(&text) => {
                    let package = package.unwrap_or_else(|| call_package.clone());
                    // The limit of the call also ends a request that waits (for a write runtime, the writer or a
                    // read). A record write that the writer has begun is the exception: no write commits after the
                    // end of its call (spec 8.9), so the end waits for its answer; the hook limits bound the wait.
                    let claim = WriteClaim::new();
                    // The scope for the side requests that come during the wait: the scope that the call had when it
                    // sent this request.
                    let in_transaction = matches!(scope, CallScope::InTransaction { .. });
                    // The block ends the borrow of the scope by the primitive: the scope after it is read below.
                    let answer = {
                        let primitive = self.primitive(
                            (&mut scope, &mut reads),
                            call,
                            deadline,
                            (&text, bytes),
                            (claim.clone(), job.clone(), proof.clone()),
                            package,
                        );
                        let mut primitive = std::pin::pin!(primitive);
                        let mut closed = false;
                        loop {
                            tokio::select! {
                                answer = primitive.as_mut() => break answer,
                                // A side request (and a note of a test, which is no request) is served now: a database
                                // request that waits holds none of them. The other events wait their turn, in order.
                                event = events.recv(), if !closed => match event {
                                    Some(CallEvent::Request { request, text, bytes, package: asker }) if is_at_once(&text) => {
                                        let asker = asker.unwrap_or_else(|| call_package.clone());
                                        self.serve_at_once(id, &mut side, &context, in_transaction, (request, text, bytes, &asker));
                                    }
                                    Some(event) => later.push_back(event),
                                    None => closed = true,
                                },
                                Some(answer) = side.next() => self.answer_side(id, answer),
                                () = hold.bound() => {
                                    if let Some(runtime) = self.thread.runtime().as_ref() {
                                        runtime.release_writer(id, true);
                                    }
                                    hold = Hold::Spent;
                                }
                                () = limit.ended() => {
                                    if !claim.give_up() {
                                        #[cfg(feature = "test-support")]
                                        shared.threads.note_for_tests("call_end:waits_for_write", &shared.changes);
                                        tracing::debug!(
                                            call = id,
                                            "the end of a call waits for the answer of a write that the writer began"
                                        );
                                        let _ = primitive.as_mut().await;
                                    }
                                    side.clear();
                                    guard.armed = false;
                                    if let Some(runtime) = self.thread.runtime().as_ref() {
                                        let _ = runtime.cut(id);
                                    }
                                    return Attempt::Ended(Err(CallError::Timeout(TimeoutOf::Call)));
                                }
                            }
                        }
                    };
                    if let Some(runtime) = self.thread.runtime().as_ref() {
                        // The hold changes before the answer goes: the thread sees a new hold when it takes the answer
                        // "begun" (ruling R15).
                        match (&hold, &scope) {
                            (Hold::Free, CallScope::InTransaction { tx, .. }) => {
                                runtime.hold_writer(id, tx.cpu_meter());
                                let end = end_after(shared.timer.now(), shared.writer_hold);
                                hold = Hold::Held(Box::pin(hold_end(shared.clone(), end)));
                            }
                            // The commit or the rollback: its answer follows and makes the thread try a start.
                            (Hold::Held(_) | Hold::Spent, scope) if !matches!(scope, CallScope::InTransaction { .. }) => {
                                runtime.release_writer(id, false);
                                hold = Hold::Free;
                            }
                            _ => {}
                        }
                        let (answer, bytes) = answer;
                        let _ = runtime.answer_bytes(id, request, answer, bytes);
                    }
                    #[cfg(feature = "test-support")]
                    if !in_transaction && matches!(scope, CallScope::InTransaction { .. }) {
                        shared.threads.count_begun_transaction(&shared.changes);
                    }
                }
                Some(CallEvent::Request { request, text, bytes, package }) => {
                    let in_transaction = matches!(scope, CallScope::InTransaction { .. });
                    let package = package.unwrap_or_else(|| call_package.clone());
                    self.serve_at_once(id, &mut side, &context, in_transaction, (request, text, bytes, &package));
                }
                // Only a call with a CPU budget sends it, and this call has none.
                Some(CallEvent::Used { .. }) => {}
                Some(CallEvent::Ended(end)) => {
                    guard.armed = false;
                    if let CallEnd::Recreated(reason) = end {
                        thread_ended(shared, self.slot, &self.thread, reason);
                    }
                    // A listener call that left work in flight (a `ctx.write` that it did not await) fails: the bytes of
                    // the connection would come in an order that no call controls (spec 8.7).
                    if call.listener.is_some() && matches!(end, CallEnd::Floating(_)) {
                        return Attempt::Ended(Err(CallError::Floating));
                    }
                    return Attempt::Ended(result_of(end, &self.generation));
                }
                None => {
                    guard.armed = false;
                    #[cfg(feature = "test-support")]
                    shared.threads.hold_end(&shared.changes).await;
                    thread_ended(shared, self.slot, &self.thread, "thread_ended");
                    if !started {
                        return Attempt::NotStarted;
                    }
                    return Attempt::Ended(Err(match self.thread.end() {
                        Some(ThreadEnd::Abandoned { running }) if running == id => CallError::Abandoned,
                        Some(ThreadEnd::Abandoned { .. }) => CallError::Recreated("thread_abandoned"),
                        None => CallError::Recreated("thread_ended"),
                    }));
                }
            }
        }
    }

    /// An answer of a side request goes to its call. No answer comes after the end of the attempt: `Side::clear` drops
    /// each side request in flight first, and an answer to an ended call is dropped by the thread.
    fn answer_side(&self, call: u64, (request, text, bytes): (u64, String, Option<bytes::Bytes>)) {
        #[cfg(feature = "test-support")]
        self.shared.threads.note_write_answer(call, request, &self.shared.changes);
        if let Some(runtime) = self.thread.runtime().as_ref() {
            let _ = runtime.answer_bytes(call, request, text, bytes);
        }
    }

    /// Serves a request that is not a request of the database primitive, at once: a side request starts (or is refused
    /// in the writer scope: ruling 34); any other request is a request of `__test`.
    fn serve_at_once(
        &self,
        call: u64,
        side: &mut Side,
        context: &SideContext,
        in_transaction: bool,
        (request, text, bytes, package): (u64, String, Option<bytes::Bytes>, &PackageName),
    ) {
        // The test server records each side request (a `test.echo` is recorded by `serve`), but for the op of an
        // `authenticate`: its text holds a token, which no list of the server keeps.
        #[cfg(feature = "test-support")]
        if side_kind(&text) == Some(SideKind::ListenerAuthenticate) {
            self.shared.threads.note_for_tests(r#"{"op":"listener.authenticate"}"#, &self.shared.changes);
        } else if matches!(side_kind(&text), Some(kind) if kind != SideKind::TestEcho) {
            self.shared.threads.note_for_tests(&text, &self.shared.changes);
        }
        #[cfg(feature = "test-support")]
        if side_kind(&text) == Some(SideKind::BodyWrite) {
            self.shared.threads.track_write(call, request);
        }
        // Taken here for each path below, so that a request that is refused or dropped gives its permit back. A request
        // that took none belongs to a call that ended (its permits went with it): it is not served.
        let mut taken: Taken = None;
        if side_kind(&text).is_some_and(SideKind::takes_permit) {
            match self.thread.runtime().as_ref().and_then(|runtime| runtime.take_permit(call, request)) {
                Some(permit) => taken = permit,
                None => return,
            }
        }
        match side_kind(&text) {
            #[cfg(feature = "test-support")]
            Some(SideKind::TestEcho) => self.serve(call, request, &text, bytes),
            #[cfg(feature = "test-support")]
            Some(kind @ (SideKind::TestIncoming | SideKind::TestOutgoing)) => {
                let answer = self.shared.threads.test_stream(kind, &text, &context.streams);
                side.answer_now(request, answer);
            }
            // The call is over its memory limit and ends `OutOfMemory`: no side request of it starts.
            Some(_) if self.thread.runtime().as_ref().is_some_and(|runtime| runtime.call_over(call)) => {}
            // A seed gives the same rows at each run: no network, no timer, no mail and no push (ruling 10).
            Some(kind) if context.seed.is_some() && crate::seed::is_refused_in_a_seed(kind) => {
                side.answer_now(request, crate::seed::refused_in_a_seed(kind));
            }
            Some(kind) if in_transaction && kind.waits_on_a_peer() => side.answer_now(request, refused_in_transaction(kind)),
            // The package of the request, which the loop knows and the text does not say, must be the package of the read.
            Some(SideKind::ReadCancel) => side.answer_now(request, crate::side::serve_read_cancel(&text, package, context)),
            // The origin of a mail is the package of the natives that sent it (ruling C14), not a value of the text.
            Some(SideKind::MailSend) => side.start_mail(request, (&text, bytes), package, context, taken),
            Some(_) => side.start_taken(request, &text, bytes, context, taken),
            None => self.serve(call, request, &text, bytes),
        }
    }

    /// What the side requests of an attempt of this place use. The seed requests have the package and the run of the
    /// call, only when the call is a seed (plan 4d, Task 4). The listener requests have the connection of the call, only
    /// when the call is a listener call (plan 3c-2, ruling 16): never a connection that a request names.
    fn side_context(
        &self,
        services: AttachedServices,
        call: &TopCall,
        package: &PackageName,
        (proof, reads): (&Arc<crate::package_sessions::ProofSlot>, crate::user_reads::ReadCancels),
        call_end: crate::side::CallEnd,
    ) -> SideContext {
        let seed = match &call.target {
            TopTarget::Seed { package, run } => {
                Some(crate::seed::SeedAttempt { package: package.clone(), run: run.clone(), services: services.seed.clone() })
            }
            _ => None,
        };
        SideContext {
            seed,
            listener: call.listener.clone(),
            // The caller of `ctx.auth.events` comes from the call, never from the text of a request.
            route: call.route.as_ref().map(|route| route.scope(proof.clone())),
            seq: call.seq.clone(),
            auth_events: services.auth_events,
            sessions: services.sessions,
            auth_delete: services.auth_delete,
            clock: services.clock,
            files: services.files,
            thumbs: services.thumbs,
            mail: services.mail,
            push: services.push,
            convert: services.convert,
            call_end,
            streams: StreamTable::default(),
            egress: self.shared.egress.clone(),
            head: crate::route_call::HeadSlot::default(),
            // A call whose package has no entry has no grant (spec 16.3).
            fetch: Arc::new(crate::fetch::FetchGrant {
                package: Some(package.clone()),
                grants: self.generation.grants.of(package).cloned().unwrap_or_default(),
            }),
            reads,
        }
    }

    /// The clock of the database, the files service and the mail service that are attached to the pool; `None` before an
    /// attach. It is the clock and the services themselves, not the database or the pool, that an attempt keeps: the pool
    /// `Arc` taken here is dropped at once, on a helper thread when it is the last one (its drop joins the threads; see
    /// `primitive`).
    fn attached_services(&self) -> AttachedServices {
        let Some(pool) = self.shared.pool.get().and_then(Weak::upgrade) else { return AttachedServices::default() };
        let services = AttachedServices {
            clock: pool.call_clock(),
            files: pool.files(),
            thumbs: pool.thumbs(),
            mail: pool.mail(),
            push: pool.push(),
            convert: pool.convert(),
            auth_events: pool.auth_events(),
            sessions: pool.sessions(),
            auth_delete: pool.auth_delete(),
            seed: pool.seed_services(),
        };
        if Arc::strong_count(&pool) == 1 {
            drop_later(&self.shared, pool);
        }
        services
    }

    /// The call of the place has started: it is no longer a call that a thread end puts back at the head. A count at the
    /// head that the end of its thread made before this attempt saw `Started` is given back.
    fn started(&self) {
        let released = {
            let mut state = self.shared.threads.state();
            state.unstarted.remove(&self.id);
            let released = state.reserved.remove(&self.id);
            if released {
                let head = &mut state.head[self.class.index()];
                *head = head.saturating_sub(1);
            }
            released
        };
        if released {
            self.shared.threads.changed.notify_waiters();
            self.shared.changes.bump();
        }
    }

    /// Serves one request of the database primitive of `call`, which ends at `ends` on the clock of the pool's timer,
    /// with the claim of the request and the job run of the attempt.
    async fn primitive(
        &self,
        (scope, reads): (&mut CallScope, &mut crate::user_reads::UserReads),
        call: &TopCall,
        ends: Instant,
        request: (&str, Option<bytes::Bytes>),
        (claim, job, proof): (Arc<WriteClaim>, Option<JobRun>, Arc<crate::package_sessions::ProofSlot>),
        package: PackageName,
    ) -> (String, Option<bytes::Bytes>) {
        let Some(pool) = self.shared.pool.get().and_then(Weak::upgrade) else {
            let refusal = crate::primitives::error_text(&ferrobase_data::DbError {
                code: "unavailable_here",
                message: "db does not work here: the pool has ended".to_string(),
                field: None,
                reason: None,
            });
            return (refusal, None);
        };
        let database = match crate::primitives::attached(&pool) {
            Ok(database) => database,
            Err(answer) => return (answer, None),
        };
        let route = call.route.as_ref().map(|route| route.scope(proof));
        let access = self.generation.access.clone();
        let grants = self.generation.grants.clone();
        let registrations = self.generation.registrations.clone();
        let seed = match &call.target {
            TopTarget::Seed { run, .. } => Some(run.clone()),
            _ => None,
        };
        let build = match &call.target {
            TopTarget::Build { package, build_id } => Some((package.clone(), build_id.clone())),
            _ => None,
        };
        let seq = call.seq.clone();
        // The memory for which the place was given: the one of the runtime of the call.
        let memory_bytes = self.memory.unwrap_or_else(|| pool.call_memory_bytes());
        let outside = Outside {
            database,
            pool,
            origin: call.origin.clone(),
            ends,
            claim,
            job,
            route,
            package,
            access,
            grants,
            registrations,
            seed,
            build,
            seq,
            memory_bytes,
        };
        let answer = serve_outside((scope, reads), &outside, request).await;
        // This `Arc` of the pool can be the last one, and this future can run on the runtime of the watchdog's thread
        // (an `after` run): the drop of the pool joins the threads of the pool, so it goes to a helper thread.
        let Outside { pool, .. } = outside;
        if Arc::strong_count(&pool) == 1 {
            drop_later(&self.shared, pool);
        }
        answer
    }

    /// Serves one request of `__test` of the call `call`: in a build with the feature `test-support` the test server of
    /// the pool records it and answers `wait:<name>` when the test opened `name`; else the request gets a server error
    /// (only the database primitive makes requests there).
    ///
    /// A `test.echo` request (`__test.echoBytes`) is answered with the bytes that it carried, or with `answer_bytes`
    /// zero bytes when its text has that number; when its text has `hold`, the answer waits for the gate of that name.
    fn serve(&self, call: u64, request: u64, text: &str, bytes: Option<::bytes::Bytes>) {
        #[cfg(feature = "test-support")]
        {
            // The gate that the answer waits for, the answer text and the answer bytes; `None` for a request that the
            // test server only records.
            let answer = match text.strip_prefix("wait:") {
                Some(name) => Some((Some(name.to_string()), "null".to_string(), None)),
                None if side_kind(text) == Some(SideKind::TestEcho) => {
                    let options: serde_json::Value = ferrobase_json::from_str(text).unwrap_or_default();
                    let echoed = match options["answer_bytes"].as_u64().and_then(|size| usize::try_from(size).ok()) {
                        Some(size) => Some(::bytes::Bytes::from(vec![0_u8; size])),
                        None => bytes,
                    };
                    Some((options["hold"].as_str().map(str::to_string), r#"{"echo":true}"#.to_string(), echoed))
                }
                None => None,
            };
            let answered = {
                let mut state = self.shared.threads.state();
                state.tests.seen.push(text.to_string());
                match answer {
                    Some((Some(gate), text, bytes)) if !state.tests.opened.contains(&gate) => {
                        state.tests.pending.push(HeldRequest { gate, thread: self.thread.clone(), call, request, text, bytes });
                        None
                    }
                    Some((_, text, bytes)) => Some((text, bytes)),
                    None => None,
                }
            };
            self.shared.changes.bump();
            if let Some((text, bytes)) = answered
                && let Some(runtime) = self.thread.runtime().as_ref()
            {
                let _ = runtime.answer_bytes(call, request, text, bytes);
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = (text, bytes);
            let reply = r#"{"error":{"code":"server_error","message":"a request of a call is not a request of the database primitive","field":null,"reason":null}}"#;
            if let Some(runtime) = self.thread.runtime().as_ref() {
                let _ = runtime.answer(call, request, reply.to_string());
            }
        }
    }
}

/// The test functions of the shared threads (feature `test-support`).
#[cfg(feature = "test-support")]
impl Threads {
    /// Opens the gate `name`: each request `wait:<name>` and each `test.echo` held at `name` gets its answer, now and
    /// later.
    pub(crate) fn open(&self, name: &str) {
        let pending: Vec<HeldRequest> = {
            let mut state = self.state();
            state.tests.opened.insert(name.to_string());
            let (open, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut state.tests.pending).into_iter().partition(|held| held.gate == name);
            state.tests.pending = rest;
            open
        };
        for HeldRequest { thread, call, request, text, bytes, .. } in pending {
            if let Some(runtime) = thread.runtime().as_ref() {
                let _ = runtime.answer_bytes(call, request, text, bytes);
            }
        }
    }

    /// Makes the request `wait:<name>` of a hook on a write runtime wait in its lease loop until `open(name)`.
    pub(crate) fn gate_hooks(&self, name: &str) {
        self.state().tests.hook_gates.insert(name.to_string());
    }

    /// A test request of a hook, in its lease loop: it is recorded in the requests. A `wait:<name>` of a gate of
    /// `gate_hooks` waits (it holds the lease loop, and the writer when the hook runs in a write) until the gate is
    /// open, and gives true: its answer is `null`. Each other text gives false.
    pub(crate) fn hook_test_request(&self, text: &str, changes: &crate::queue::Changes) -> bool {
        let gate = {
            let mut state = self.state();
            state.tests.seen.push(text.to_string());
            text.strip_prefix("wait:").filter(|name| state.tests.hook_gates.contains(*name)).map(str::to_string)
        };
        changes.bump();
        let Some(name) = gate else {
            return false;
        };
        let opened = changes.wait_until(|| self.state().tests.opened.contains(&name), crate::pool::WAIT_GUARD);
        if !opened {
            tracing::error!(gate = %name, "the gate of a hook of a test was not opened in the guard time");
        }
        true
    }

    /// Makes each restart helper wait for a step of the test (`step_restarts`) in place of the load limit.
    pub(crate) fn pace_restarts(&self) {
        self.state().tests.paced = true;
    }

    /// Gives one step to the restart helpers: one waiting helper loads again.
    pub(crate) fn step_restarts(&self) {
        self.state().tests.steps += 1;
        self.retry.notify_all();
    }

    /// The slots that the shared threads keep.
    pub(crate) fn slots_for_tests(&self) -> usize {
        self.state().slots.len()
    }

    /// The slots that have a thread now.
    #[cfg(feature = "test-support")]
    pub(crate) fn threads_for_tests(&self) -> usize {
        self.state().slots.values().filter(|slot| slot.thread.is_some()).count()
    }

    /// The test counts now.
    pub(crate) fn test_counts(&self) -> SharedTestCounts {
        let state = self.state();
        SharedTestCounts {
            restart_attempts: state.tests.attempts,
            restart_helpers: state.slots.values().filter(|slot| slot.restarting).count(),
            paced_restarts: state.tests.parked,
            held_requeues: state.tests.held,
            held_ends: state.tests.held_ends,
            started_limits: state.tests.started_limits,
            woken_limits: state.tests.woken_limits,
            begun_calls: state.tests.begun,
            begun_transactions: state.tests.begun_transactions,
        }
    }

    /// Counts an attempt whose begin went to its thread.
    fn count_begun(&self, changes: &crate::queue::Changes) {
        self.state().tests.begun += 1;
        changes.bump();
    }

    /// Counts an answer "begun" of a transaction that went to its thread.
    fn count_begun_transaction(&self, changes: &crate::queue::Changes) {
        self.state().tests.begun_transactions += 1;
        changes.bump();
    }

    /// Sets or clears the hold of the attempts before they handle the end of their thread.
    pub(crate) fn set_hold_ends(&self, on: bool) {
        self.state().tests.hold_ends = on;
        self.changed.notify_waiters();
    }

    /// Waits while the test holds the attempts before they handle the end of their thread.
    async fn hold_end(&self, changes: &crate::queue::Changes) {
        /// Counts a held attempt until its drop (also the drop of its future).
        struct Held<'a>(&'a Threads, &'a crate::queue::Changes);
        impl Drop for Held<'_> {
            fn drop(&mut self) {
                self.0.state().tests.held_ends -= 1;
                self.1.bump();
            }
        }
        {
            let mut state = self.state();
            if !state.tests.hold_ends {
                return;
            }
            state.tests.held_ends += 1;
        }
        let _held = Held(self, changes);
        changes.bump();
        loop {
            let notified = self.changed.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            if !self.state().tests.hold_ends {
                return;
            }
            notified.await;
        }
    }

    /// Sets or clears the hold of the calls put back at the head after the drop of their place.
    pub(crate) fn set_hold_requeue(&self, on: bool) {
        self.state().tests.hold_requeue = on;
        self.changed.notify_waiters();
    }

    /// Waits while the test holds the calls put back at the head.
    async fn hold_requeue(&self, changes: &crate::queue::Changes) {
        /// Counts a held call until its drop (also the drop of its future).
        struct Held<'a>(&'a Threads, &'a crate::queue::Changes);
        impl Drop for Held<'_> {
            fn drop(&mut self) {
                self.0.state().tests.held -= 1;
                self.1.bump();
            }
        }
        {
            let mut state = self.state();
            if !state.tests.hold_requeue {
                return;
            }
            state.tests.held += 1;
        }
        let _held = Held(self, changes);
        changes.bump();
        loop {
            let notified = self.changed.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            if !self.state().tests.hold_requeue {
                return;
            }
            notified.await;
        }
    }

    /// Makes the limits of the calls end only at `end_limits`.
    pub(crate) fn hold_limits(&self) {
        self.state().tests.hold_limits = true;
    }

    /// Wakes each held limit: a limit whose end on the pool's timer is past ends.
    pub(crate) fn wake_limits(&self) {
        self.limits.notify_waiters();
    }

    /// Ends the limit of each call whose limit started before now.
    pub(crate) fn end_limits(&self) {
        self.state().tests.limits_ended += 1;
        self.limits.notify_waiters();
    }

    /// Records `text` with the requests of the calls: a step of the pool that a test waits for.
    pub(crate) fn note_for_tests(&self, text: &str, changes: &crate::queue::Changes) {
        self.state().tests.seen.push(text.to_string());
        changes.bump();
    }

    /// The text of each request of the calls so far.
    pub(crate) fn seen(&self) -> Vec<String> {
        self.state().tests.seen.clone()
    }

    /// Takes the receiver of the last test `Outgoing` (the test reads it, then puts it back).
    pub(crate) fn take_outgoing(&self) -> Option<crate::side::OutgoingBody> {
        self.state().tests.outgoing.take()
    }

    /// Keeps `body` as the consumer of the last test `Outgoing`.
    pub(crate) fn keep_outgoing(&self, body: crate::side::OutgoingBody) {
        self.state().tests.outgoing = Some(body);
    }

    /// Remembers the `body.write` request `request` of `call`: its answer is recorded as `answer:body.write`, so a test
    /// sees the order of the answer and of its own steps (the back-pressure of an `Outgoing`).
    pub(crate) fn track_write(&self, call: u64, request: u64) {
        self.state().tests.writes.insert((call, request));
    }

    /// Records `answer:body.write` when `request` of `call` is a tracked `body.write`.
    pub(crate) fn note_write_answer(&self, call: u64, request: u64, changes: &crate::queue::Changes) {
        let tracked = self.state().tests.writes.remove(&(call, request));
        if tracked {
            self.note_for_tests("answer:body.write", changes);
        }
    }

    /// The sender of the last test `Incoming` that stays open.
    pub(crate) fn last_incoming_open(&self) -> Option<tokio::sync::mpsc::Sender<Result<bytes::Bytes, crate::side::StreamError>>> {
        self.state().tests.incoming_open.last().cloned()
    }

    /// Keeps the sender of a test `Incoming` that stays open.
    pub(crate) fn keep_incoming_open(&self, sender: tokio::sync::mpsc::Sender<Result<bytes::Bytes, crate::side::StreamError>>) {
        self.state().tests.incoming_open.push(sender);
    }

    /// The answer of `test.incoming` and `test.outgoing`: `{ "stream": id }` of a new stream of `streams`.
    ///
    /// `test.incoming` has `chunks`: each one a number (that many bytes, `i % 251` at index `i`), a string (its UTF-8
    /// bytes) or `{ "error": "cut" | "aborted" }` (the error that ends the stream); and `limit` (bytes) and `open` (the
    /// stream does not end after its chunks). `test.outgoing` makes a channel of `OUTGOING_CHUNKS` chunks, whose receiver
    /// the test reads with `Pool::outgoing_chunk_for_tests`.
    pub(crate) fn test_stream(&self, kind: SideKind, text: &str, streams: &StreamTable) -> String {
        use crate::side::{Incoming, StreamError, outgoing_channel};
        let id = if kind == SideKind::TestOutgoing {
            let (outgoing, body) = outgoing_channel();
            self.keep_outgoing(body);
            streams.add_outgoing(outgoing)
        } else {
            let spec: serde_json::Value = ferrobase_json::from_str(text).unwrap_or_default();
            let chunks = spec["chunks"].as_array().cloned().unwrap_or_default();
            let (sender, receiver) = tokio::sync::mpsc::channel(chunks.len() + 1);
            for chunk in &chunks {
                let item = match (chunk.as_u64(), chunk.as_str(), chunk["error"].as_str()) {
                    (Some(size), _, _) => {
                        Ok(::bytes::Bytes::from((0..size).map(|i| u8::try_from(i % 251).unwrap_or(0)).collect::<Vec<u8>>()))
                    }
                    (_, Some(text), _) => Ok(::bytes::Bytes::from(text.to_string())),
                    (_, _, Some("aborted")) => Err(StreamError::Aborted),
                    _ => Err(StreamError::Cut),
                };
                let _ = sender.try_send(item);
            }
            if spec["open"].as_bool() == Some(true) {
                self.keep_incoming_open(sender);
            }
            let limit = spec["limit"].as_u64().unwrap_or(u64::MAX);
            streams.add_incoming(Incoming::new(receiver, limit))
        };
        format!(r#"{{"stream":{id}}}"#)
    }

    /// The calls that hold a place on each thread.
    pub(crate) fn calls(&self) -> Vec<usize> {
        self.state().slots.values().map(|slot| slot.calls).collect()
    }

    /// The memory peak of the runtimes of each thread that runs (`RuntimeThread::memory_peak`).
    pub(crate) fn memory_peaks(&self) -> Vec<usize> {
        let threads: Vec<Arc<SharedThread>> = self.state().slots.values().filter_map(|slot| slot.thread.clone()).collect();
        threads.iter().filter_map(|thread| thread.runtime().as_ref().map(RuntimeThread::memory_peak)).collect()
    }

    /// The gate `name` of `__test.block(name)` on the thread of the slot `slot`.
    pub(crate) fn gate(&self, slot: usize, name: &str) -> Option<Sender<()>> {
        let thread = self.state().slots.get(slot).and_then(|entry| entry.thread.clone())?;
        let runtime = thread.runtime();
        runtime.as_ref().map(|runtime| runtime.gate_for_tests(name))
    }
}
