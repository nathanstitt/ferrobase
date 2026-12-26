//! The types of a call of a runtime thread (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1 to 7.4).
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrobase_data::{Clock, HookKind, Origin};

use crate::TraceContext;

/// How a runtime thread gives runtimes to its calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    /// One runtime for the life of the thread (until a recreation). One top-level call at a time, with its nested
    /// calls. Its memory limit is `RuntimeSettings::memory_bytes`.
    Write,
    /// A runtime for each call. At most `calls` runtimes of the thread exist at one time (calls that started, idle
    /// runtimes and runtimes that the thread kept aside); a call beyond that number waits in the thread. Each call
    /// runtime has the memory limit `call_memory_bytes`. JS of one call runs at most `turn_limit` with no wait. Up to
    /// `idle_runtimes` runtimes of calls that ended clean are kept for the next call.
    Shared {
        /// The most runtimes of the thread at one time.
        calls: usize,
        /// The memory of one call, in bytes: the memory limit of its runtime above the loaded size.
        call_memory_bytes: usize,
        /// The longest time that JS of one call runs with no wait.
        turn_limit: Duration,
        /// The most runtimes of calls that ended clean that the thread keeps for the next calls.
        idle_runtimes: usize,
    },
}

/// The function of a call, by its index in the registrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallTarget {
    /// A guard, a `before` hook or a `beforeCommit` hook.
    Hook {
        /// The kind of the hook.
        kind: HookKind,
        /// The index of the registration.
        index: usize,
    },
    /// An `after` hook.
    After {
        /// The index of the registration.
        index: usize,
    },
    /// A job function.
    Job {
        /// The index of the registration.
        index: usize,
    },
    /// The function of a route.
    Route {
        /// The index of the registration.
        index: usize,
    },
    /// A function of `rpc.define`.
    Rpc {
        /// The index of the registration.
        index: usize,
    },
    /// The function of a rule of `channels.define`.
    ChannelRule {
        /// The index of the registration.
        index: usize,
    },
    /// The function of `pages.frameAncestors`.
    FrameAncestors {
        /// The index of the registration.
        index: usize,
    },
    /// A function entry of a registry.
    Registry {
        /// The index of the registration.
        index: usize,
    },
    /// The `up` or the `down` of a data step of a migration.
    MigrationStep {
        /// The index of the registration.
        index: usize,
    },
    /// The seed of a package.
    Seed {
        /// The index of the registration.
        index: usize,
    },
    /// The build hook of a package.
    Build {
        /// The index of the registration.
        index: usize,
    },
    /// The handlers of a JS listener (`onConnect` and `onFrame`; the input says which).
    Listener {
        /// The index of the registration.
        index: usize,
    },
}

impl CallTarget {
    /// The registration kind as `ferrobase:server` names it, and the index of the registration.
    pub(crate) fn parts(self) -> (&'static str, usize) {
        match self {
            CallTarget::Hook { kind: HookKind::Guard, index } => ("guard", index),
            CallTarget::Hook { kind: HookKind::Before, index } => ("before", index),
            CallTarget::Hook { kind: HookKind::BeforeCommit, index } => ("beforeCommit", index),
            CallTarget::Hook { kind: HookKind::Offboard, index } => ("offboard", index),
            CallTarget::Hook { kind: HookKind::Seat, index } => ("seat", index),
            CallTarget::After { index } => ("after", index),
            CallTarget::Job { index } => ("job", index),
            CallTarget::Route { index } => ("route", index),
            CallTarget::Rpc { index } => ("rpc", index),
            CallTarget::ChannelRule { index } => ("channelRule", index),
            CallTarget::FrameAncestors { index } => ("frameAncestors", index),
            CallTarget::Registry { index } => ("registry", index),
            CallTarget::MigrationStep { index } => ("migrationStep", index),
            CallTarget::Seed { index } => ("seed", index),
            CallTarget::Build { index } => ("build", index),
            CallTarget::Listener { index } => ("listener", index),
        }
    }
}

/// One call for a runtime thread.
pub struct CallStart {
    /// The id of the call: the caller makes it; it is not used again on this thread.
    pub id: u64,
    /// On a write runtime: the call that waits on the write whose hook this is. `None` for a top-level call.
    pub parent: Option<u64>,
    /// The function of the call.
    pub target: CallTarget,
    /// The context object of the function, as JSON text.
    pub input: String,
    /// Where the call comes from.
    pub origin: Origin,
    /// The end of the call, on the clock of the thread's `HookTimer`. With `run_limit`, it is only the bound of the wait
    /// for the start: a call that did not start by it ends `Timeout(Call)` with no start.
    pub deadline: Instant,
    /// The limit of the run of the call from its start on a shared thread (G105): at the start the engine sets the
    /// deadline of the call to the start plus this limit. The pool gives it (the wall backstop of the call) to an `after`
    /// run and to a job, whose limit does not include a wait in the mailbox of the thread. `None`: `deadline` is the end
    /// of the run (each other call, and each call of a write runtime).
    pub run_limit: Option<Duration>,
    /// The CPU budget of the call, on the thread CPU clock of the thread's `HookTimer`. For a hook call of a lease: the
    /// CPU time of the turns of the call and of its nested calls, and the charges that come with its answers; a nested
    /// call shares the budget of the outermost call of its chain, and its own is not read. For a call of a shared thread:
    /// the CPU time of its own turns (ruling 14 of g88). `None`: no CPU budget (a `stream` route, a seed, a data step).
    /// A call with a budget sends `CallEvent::Used` just before its end.
    pub cpu: Option<Duration>,
    /// The channel of the events of the call.
    pub events: EventSink,
    /// The `tracing` context of the caller, in the span of the call: the thread enters it at each turn of the call
    /// (spec 12.2, item 4).
    pub trace: TraceContext,
    /// The clock of the database that the call runs on: the time of `native.nowMs()` and of the timers. `None` on a write
    /// runtime and before the pool has a database; `native.nowMs()` then gives the time of the system.
    pub clock: Option<Arc<dyn Clock>>,
    /// The clock that `Date` reads when `clock` is `None` and this one drives `Date`: the shifted clock of `test-server`
    /// in a hook of a write runtime, which has no timers.
    pub date_clock: Option<Arc<dyn Clock>>,
    /// The in-flight permits of the call, which each counted kind shares: `fetch`,
    /// `mail.send`, `files.put`, `files.get`, `push.send` and the four of `convert`. The thread takes one when the JS makes
    /// the request, so that the cap does not depend on when the caller serves the request. `None` for a call whose
    /// caller takes the permit when it serves the request.
    pub permits: Option<Arc<tokio::sync::Semaphore>>,
    /// The turn limit of this call, when it is not the one of the thread (`RuntimeKind::Shared::turn_limit`): the seed
    /// call of a pool with `PoolSettings::seed_turn_limit` (plan 4d, ruling 46). `None` keeps the one of the thread.
    pub turn_limit: Option<std::time::Duration>,
    /// The memory limit of the runtime of this call on a shared thread, when it is not the one of the thread
    /// (`RuntimeKind::Shared::call_memory_bytes`): a route call or an `rpc.define` call of a package with
    /// `routeMemoryMb` (ruling 16 of user-sql-read). It is also the limit of the bytes that Rust holds for the call. The
    /// pool gave the call its places for it. `None` keeps the one of the thread; a write runtime does not read it.
    pub memory_bytes: Option<usize>,
    /// True for a call that a shared thread starts before the `after` runs and jobs that wait on it (G105): the pool
    /// sets it from the class of the place (a route, a stream route, a registry entry or a listener call), never from
    /// JS. A write runtime does not read it.
    pub ahead: bool,
}

impl std::fmt::Debug for CallStart {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallStart")
            .field("id", &self.id)
            .field("parent", &self.parent)
            .field("target", &self.target)
            .field("origin", &self.origin)
            .field("deadline", &self.deadline)
            .field("run_limit", &self.run_limit)
            .field("cpu", &self.cpu)
            .field("clock", &self.clock.is_some())
            .field("date_clock", &self.date_clock.is_some())
            .field("memory_bytes", &self.memory_bytes)
            .field("ahead", &self.ahead)
            .finish_non_exhaustive()
    }
}

/// The longest span of a deadline that never comes: about a hundred years.
const NEVER: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

/// A deadline that never comes: the latest instant after `from` that the platform holds, up to `NEVER` after it.
pub(crate) fn never_after(from: Instant) -> Instant {
    let mut span = NEVER;
    while !span.is_zero() {
        if let Some(end) = from.checked_add(span) {
            return end;
        }
        span /= 2;
    }
    from
}

/// The end of a run of `limit` from `from`: a limit too long for an `Instant` is a limit that never comes.
pub(crate) fn end_after(from: Instant, limit: Duration) -> Instant {
    from.checked_add(limit).unwrap_or_else(|| never_after(from))
}

/// The places of a shared thread that a call runtime of `memory` bytes takes, where one place holds `call_memory`
/// bytes: `ceil(memory / call_memory)`, at least 1 (ruling 16 of user-sql-read). A thread of `places` places never runs
/// calls whose places add up to more, so the memory of its calls stays within the memory of the thread.
pub(crate) fn places_of(memory: usize, call_memory: usize) -> usize {
    memory.div_ceil(call_memory.max(1)).max(1)
}

/// The sending end of the events of one call. A send never blocks: both channels are unbounded. A send to a caller
/// that is gone (its receiver was dropped) is dropped, and the call goes on to its end or its cut.
#[derive(Debug, Clone)]
pub enum EventSink {
    /// A std channel, for a caller that blocks on its receiver (the lease of a write runtime).
    Std(std::sync::mpsc::Sender<CallEvent>),
    /// A tokio channel, for a caller that awaits its receiver (`Place::run`): no thread of the server blocks.
    Tokio(tokio::sync::mpsc::UnboundedSender<CallEvent>),
}

impl EventSink {
    /// Sends `event`; false when the receiver is gone.
    pub(crate) fn send(&self, event: CallEvent) -> bool {
        match self {
            EventSink::Std(sender) => sender.send(event).is_ok(),
            EventSink::Tokio(sender) => sender.send(event).is_ok(),
        }
    }
}

impl From<std::sync::mpsc::Sender<CallEvent>> for EventSink {
    fn from(sender: std::sync::mpsc::Sender<CallEvent>) -> EventSink {
        EventSink::Std(sender)
    }
}

impl From<tokio::sync::mpsc::UnboundedSender<CallEvent>> for EventSink {
    fn from(sender: tokio::sync::mpsc::UnboundedSender<CallEvent>) -> EventSink {
        EventSink::Tokio(sender)
    }
}

/// What a call sends to its caller.
#[derive(Debug, Clone, PartialEq)]
pub enum CallEvent {
    /// The thread is about to run the first JS of the call (on a shared thread: the load of its runtime).
    Started,
    /// A request of the JS: the caller answers with `RuntimeThread::answer` or `RuntimeThread::answer_bytes`.
    Request {
        /// The id of the request in its call.
        request: u64,
        /// The text of the request.
        text: String,
        /// The one buffer that `native.requestBytes` attached; `None` for `native.request`.
        bytes: Option<::bytes::Bytes>,
        /// The package whose natives made the request: Rust sets it (the closure of the native holds it), the JS never says
        /// it. `None` for a request of a global (the shared natives), which Rust serves for the package of the call (the
        /// package of the registration of its target).
        package: Option<ferrobase_data::PackageName>,
    },
    /// The CPU time of the runtime thread that the call used: in the turns of the call and of its nested calls. The
    /// charges that came with the answers are not in it: the caller that sent them adds them, also those of answers
    /// that the engine dropped. Sent just before `Ended`, only for a call with a CPU budget (`CallStart::cpu`).
    Used {
        /// The CPU time.
        cpu: Duration,
    },
    /// The last event of the call.
    Ended(CallEnd),
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq)]
pub enum CallEnd {
    /// The JSON text of the result (`undefined` is the text `null`), and for a create or update `before` hook the
    /// record after the call.
    Done {
        /// The JSON text of the result.
        result: String,
        /// After a create or update `before` hook, the JSON text of what it changed in the record: `{ set, removed }`.
        record: Option<String>,
    },
    /// A thrown value. `code`, `reason` and `field` are those of a `FerrobaseError`.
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
    /// The call reached the memory limit of its runtime.
    OutOfMemory,
    /// A limit of time ended the call.
    Timeout(TimeoutOf),
    /// The promise of the call is pending, and no job and no request of the call is left.
    NeverEnds,
    /// The call ended and left work behind. The result of the call is inside.
    Floating(Box<CallEnd>),
    /// The load of the runtime of the call failed; the text is the reason (`registration_differs` for a table that differs).
    LoadFailed(String),
    /// The thread of the call ended for another cause, and the runtime of the call with it; the text is the reason.
    /// The engine gives `panic`. The pool gives `thread_ended` and `thread_abandoned` (Task 12C).
    Recreated(&'static str),
}

/// Which limit ended a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutOf {
    /// The deadline of the call, or a cut.
    Call,
    /// The CPU budget of the call (`CallStart::cpu`): the one of the outermost call of its chain.
    Cpu,
    /// The turn limit of a shared thread.
    Turn,
    /// The load limit of the runtime of the call.
    Load,
}

/// The runtime thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadGone;

impl std::fmt::Display for ThreadGone {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the runtime thread ended")
    }
}

impl std::error::Error for ThreadGone {}

/// A call that the thread took: the `CallStart` with no events channel (the owner of the thread holds it).
pub(crate) struct Begun {
    pub(crate) id: u64,
    pub(crate) parent: Option<u64>,
    pub(crate) target: CallTarget,
    pub(crate) input: String,
    pub(crate) deadline: Instant,
    pub(crate) run_limit: Option<Duration>,
    pub(crate) cpu: Option<Duration>,
    pub(crate) trace: TraceContext,
    pub(crate) clock: Option<Arc<dyn Clock>>,
    pub(crate) date_clock: Option<Arc<dyn Clock>>,
    pub(crate) turn_limit: Option<std::time::Duration>,
    pub(crate) memory_bytes: Option<usize>,
    pub(crate) ahead: bool,
}

impl std::fmt::Debug for Begun {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Begun")
            .field("id", &self.id)
            .field("parent", &self.parent)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}
