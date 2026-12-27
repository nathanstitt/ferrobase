//! A runtime thread of server code: its mailbox, the state that its owner shares with it, the module
//! `ferrobase:server`, the globals of part 3a and the limits (docs/specs/2026-12-06-js-runtime-3-design.md, sections
//! 6.1, 6.7 and 7.1 to 7.4). The calls of the thread and their runtimes are in `engine.rs`.
//!
//! The thread owns its QuickJS runtimes and a current-thread tokio runtime that drives their job queues. Other threads
//! reach it only through its mailbox, and never wait for it without a bound. Also here: the runtime of `evaluate_pure`
//! (`limited_runtime`).
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ferrobase_data::seed::SeedSource;
use ferrobase_data::{HookTimer, PackageName, SystemTimer};
use rquickjs::object::Property;
use rquickjs::{ArrayBuffer, Ctx, Function, Object, Persistent, Promise, Runtime, Value};

use crate::call::{Begun, CallEnd, CallEvent, CallStart, EventSink, RuntimeKind, ThreadGone};
use crate::engine::{Engine, Fired, Next};
use crate::error::{Text, Thrown, cut, escape_control, with_cause};
use crate::heap::Heap;
use crate::package_config::PackageConfig;
use crate::routes::MAX_ROUTE_PATH_BYTES;
use crate::side::Taken;
use crate::table::{
    MAX_ADDRESS_BYTES, MAX_CRON_SPEC_BYTES, MAX_JOB_NAME_BYTES, MAX_OPERATION_BYTES, MAX_POSITION_BYTES, MAX_REGISTRATIONS,
};
use crate::user_reads::SchemaNames;
use crate::{Bundle, LoadError, RawRegistration, RegistrationKind, StackMap};

/// The memory limit of the runtime of `evaluate_pure`.
pub(crate) const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// The longest text of one field of a log event of server code (`context`, `message`, `extra`): 8 KiB, after the
/// escape of its control characters. Longer text is cut.
pub const MAX_LOG_TEXT_BYTES: usize = 8 * 1024;

/// The log text that one top-level call (and its nested calls), or one load, can write: 1 MiB. Later log calls of the
/// call are dropped, and one `warn` event `log_budget_spent` says so.
pub const LOG_BUDGET_BYTES: usize = 1024 * 1024;

/// The time that the host waits for a runtime thread past its own limit: for the reply of a load after the wall
/// backstop of the load limit (two times the limit), and for the end of the thread after a stop. A thread that does
/// not answer in this time is abandoned.
pub const THREAD_GRACE: Duration = Duration::from_secs(2);

/// The end of the wait of the host for the first load of a thread spawned at `spawned` under `limit`: the wall
/// backstop of the load plus [`THREAD_GRACE`]. The backstop counts from the start of the limits of the load (`armed`,
/// see `Control::arm_first_load`) once they started, and from the spawn before that, so that a load whose glue never
/// ends is still abandoned. `None`: the wait has no end.
fn first_load_wait_end(spawned: Instant, limit: Duration, armed: Option<Option<Instant>>) -> Option<Instant> {
    let backstop = match armed {
        Some(backstop) => backstop,
        None => crate::engine::load_backstop(limit).and_then(|backstop| spawned.checked_add(backstop)),
    };
    backstop.and_then(|end| end.checked_add(THREAD_GRACE))
}

/// The most runtimes that one start of the server keeps aside at their drop (spec 7.4): the bound of one
/// [`EngineCounts`].
pub const MAX_KEPT_RUNTIMES: usize = 8;

/// The stack that QuickJS lets JS use: 1 MiB. A deeper recursion throws `RangeError`.
pub(crate) const JS_STACK_BYTES: usize = 1024 * 1024;

/// The stack of a runtime thread. It is larger than `JS_STACK_BYTES`, so that the frames of QuickJS and of the
/// native functions above the limit of JS fit.
const THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// The counts of the runtime threads of one start of the server: the threads that the host abandoned and the runtimes
/// that it kept aside. Each pool of the start shares one value (ruling 6 of plan 9-0), so a defect of the engine in one
/// start does not stop another start in the same process.
#[derive(Debug)]
pub struct EngineCounts {
    /// The runtime threads that the host abandoned (see [`EngineCounts::abandoned`]).
    abandoned: AtomicUsize,
    /// The runtimes kept aside (see [`EngineCounts::kept`]).
    kept: AtomicUsize,
    /// True when the event `kept_runtimes_full` was logged.
    full_logged: AtomicBool,
    /// Wakes the futures of [`EngineCounts::full`].
    full: tokio::sync::Notify,
    /// The compressors of `CompressionStream` in the runtimes of this start, for the tests.
    pub(crate) compressors: Arc<crate::compress::CompressorCounts>,
    /// The calls of the interrupt handlers of the runtimes (see [`EngineCounts::interrupt_polls`]).
    #[cfg(feature = "test-support")]
    interrupt_polls: AtomicU64,
    /// The reads of the thread CPU clock in the interrupt handlers (see [`EngineCounts::interrupt_cpu_reads`]).
    #[cfg(feature = "test-support")]
    interrupt_cpu_reads: AtomicU64,
    /// The budget checks of the natives (see [`EngineCounts::native_budget_checks`]).
    #[cfg(feature = "test-support")]
    native_budget_checks: AtomicU64,
    /// The largest loaded size of the runtimes of this start (see [`EngineCounts::loaded_bytes`]).
    loaded_bytes: AtomicUsize,
}

impl EngineCounts {
    /// A new value with all counts at zero.
    #[must_use]
    pub fn new() -> Arc<EngineCounts> {
        Arc::new(EngineCounts {
            abandoned: AtomicUsize::new(0),
            kept: AtomicUsize::new(0),
            full_logged: AtomicBool::new(false),
            full: tokio::sync::Notify::new(),
            compressors: Arc::default(),
            #[cfg(feature = "test-support")]
            interrupt_polls: AtomicU64::new(0),
            #[cfg(feature = "test-support")]
            interrupt_cpu_reads: AtomicU64::new(0),
            #[cfg(feature = "test-support")]
            native_budget_checks: AtomicU64::new(0),
            loaded_bytes: AtomicUsize::new(0),
        })
    }

    /// The largest size of a runtime after the load of the server code, of the threads that this start loaded; 0 before
    /// the first load. The memory need of a pool counts it for each runtime (G125).
    #[must_use]
    pub fn loaded_bytes(&self) -> usize {
        self.loaded_bytes.load(Ordering::SeqCst)
    }

    /// The reads of the thread CPU clock that the interrupt handlers of the runtimes of this start made, so far (feature
    /// `test-support`). The handler reads the clock only when the wall time since its last read reaches the rest of the
    /// CPU budget (ruling 8 of the plan of hook limits that count CPU time), so a short hook makes no read.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn interrupt_cpu_reads(&self) -> u64 {
        self.interrupt_cpu_reads.load(Ordering::SeqCst)
    }

    /// The calls of the interrupt handlers of the runtimes of this start, so far (feature `test-support`). The engine
    /// polls the handler once for each 10,000 steps of its counter of JS bytecode, so the count measures the JS that ran
    /// without a clock: a test can assert that some work runs no JS loop.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn interrupt_polls(&self) -> u64 {
        self.interrupt_polls.load(Ordering::SeqCst)
    }

    /// The budget checks that the natives of the runtimes of this start made, so far (feature `test-support`):
    /// `native.budget` of the `JSON` wrappers and the checks inside the natives that grow with their input.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn native_budget_checks(&self) -> u64 {
        self.native_budget_checks.load(Ordering::SeqCst)
    }

    /// The runtime threads that the host abandoned: a load or a stop that did not answer in its limit plus
    /// [`THREAD_GRACE`]. It never goes down: a thread in a bounded native call that ends later by itself (and frees its
    /// runtimes) stays counted, and a thread in an endless native loop keeps one core busy until the process ends (see
    /// [`RuntimeThread`]). It does not say how many abandoned threads still run.
    #[must_use]
    pub fn abandoned(&self) -> usize {
        self.abandoned.load(Ordering::SeqCst)
    }

    /// The runtimes kept aside at their drop: a runtime with a JS value left is never dropped.
    #[must_use]
    pub fn kept(&self) -> usize {
        self.kept.load(Ordering::SeqCst)
    }

    /// Resolves when more than `MAX_KEPT_RUNTIMES` runtimes were kept; at once when that is so already. `serve` then
    /// makes an orderly stop with a failure status.
    pub async fn full(self: Arc<Self>) {
        self.kept_above(MAX_KEPT_RUNTIMES).await;
    }

    /// Resolves when more than `count` runtimes were kept; at once when that is so already. A shard waits with the count
    /// that it saw last, so that it adds the kept runtimes of all its orgs (plan 9-1, ruling 12).
    pub async fn kept_above(self: Arc<Self>, count: usize) {
        loop {
            let notified = self.full.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            if self.kept() > count {
                return;
            }
            notified.await;
        }
    }

    /// Counts one runtime kept aside, as the engine counts one (feature `test-support`): a test of `serve` takes the
    /// counts past the bound with no defect of the engine.
    #[cfg(feature = "test-support")]
    pub fn note_kept_for_tests(&self) {
        self.note_kept("test", 0, 0);
    }

    /// Counts a runtime kept aside, logs it, and wakes the waits of [`EngineCounts::kept_above`] (and so of
    /// [`EngineCounts::full`]). `of_thread` is the count of the thread that kept it.
    fn note_kept(&self, kind: &'static str, obj_count: i64, of_thread: usize) {
        let kept = self.kept.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::error!(
            kind,
            obj_count,
            kept,
            of_thread,
            "runtime_kept: a runtime had a JS value left at its drop; it is kept aside and never dropped (a defect of the engine)"
        );
        if kept > MAX_KEPT_RUNTIMES && !self.full_logged.swap(true, Ordering::SeqCst) {
            tracing::error!(
                kept,
                bound = MAX_KEPT_RUNTIMES,
                "kept_runtimes_full: the server kept more runtimes aside than its bound; the server must stop"
            );
        }
        // Each count wakes the waits: a wait below the bound of `serve` (the sum of a shard) sees it too.
        self.full.notify_waiters();
    }

    /// Counts a thread that the host abandoned, and gives the new count.
    fn note_abandoned(&self) -> usize {
        self.abandoned.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// Counts a runtime that `control`'s thread kept aside in the counts of its start, logs it, and wakes
/// [`EngineCounts::full`] past the bound.
/// `places` is the count of the places of a shared thread that the runtime holds (1 for a write runtime).
pub(crate) fn note_kept(control: &Control, kind: &'static str, obj_count: i64, places: usize) {
    control.kept_places.fetch_add(places, Ordering::SeqCst);
    let of_thread = control.kept.fetch_add(1, Ordering::SeqCst) + 1;
    control.counts.note_kept(kind, obj_count, of_thread);
}

/// The limits of one runtime (spec section 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeSettings {
    /// The memory of one call of a write runtime, in bytes: 128 MiB by default. After the load the limit is this much
    /// above the size of the runtime (G125).
    pub memory_bytes: usize,
    /// The most loaded size of one runtime, in bytes: the memory limit of the load of the server code of all packages,
    /// 64 MiB by default (G148). It does not depend on the memory of a call.
    pub loaded_memory_max_bytes: usize,
    /// The CPU time of the runtime thread that the load of the bundle can take, from the start of the entry module of
    /// the first package: 5 s by default. A wall backstop of two times this limit counts from the same point.
    pub load_limit: Duration,
}

impl Default for RuntimeSettings {
    fn default() -> RuntimeSettings {
        RuntimeSettings { memory_bytes: 128 * 1024 * 1024, loaded_memory_max_bytes: 64 * 1024 * 1024, load_limit: Duration::from_secs(5) }
    }
}

/// What the owner of a runtime thread sends to it.
pub(crate) enum Message {
    /// Ends the thread.
    Stop,
    /// Starts a call.
    Begin(Begun),
    /// The answer to a request of a call, and the CPU time that its serve charges to the chain of the call (ruling 2 of
    /// the plan of hook limits that count CPU time).
    Answer { call: u64, request: u64, text: String, bytes: Option<::bytes::Bytes>, charge: Duration },
    /// Ends a call.
    Cut { call: u64 },
    /// Asks the thread to try the start of a waiting call again: a hold of the writer by one of its calls ended while the
    /// thread can be parked (G107).
    Wake,
    /// Evaluates a script and replies with its value as text, or the text of its error.
    #[cfg(feature = "test-support")]
    Eval { script: String, limit: Duration, reply: std::sync::mpsc::Sender<Result<String, String>> },
    /// Calls a host function that panics, from JS.
    #[cfg(feature = "test-support")]
    PanicInHost { reply: std::sync::mpsc::Sender<Result<String, String>> },
    /// Replies with the `malloc_size` of the runtime of the call `call`; `None` when the call has no runtime.
    #[cfg(feature = "test-support")]
    CallMemory { call: u64, reply: std::sync::mpsc::Sender<Option<i64>> },
    /// Loads the write runtime again when its last load failed, and replies true when the runtime is ready: the take of
    /// a slot of `Settle::LoadFailed` sends it before it gives the lease.
    Prepare { reply: PrepareReply },
}

/// The answer of a `Message::Prepare`: true when the runtime is ready. The take that waits for it is woken by the call,
/// or by its drop when the thread ends with no answer.
pub(crate) type PrepareReply = Box<dyn FnOnce(bool) + Send>;

/// The state of a write thread between its calls (spec 7.5): the queue gives its slot to a new session only when the
/// runtime is settled. Only the engine thread changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settle {
    /// A call runs, or the runtime loads again after the end of a call.
    Busy,
    /// No call runs, and the runtime is loaded.
    Ready,
    /// No call runs, and the last load of the runtime failed: the take of the slot loads it again first.
    LoadFailed,
}

impl Settle {
    fn code(self) -> u8 {
        match self {
            Settle::Busy => 0,
            Settle::Ready => 1,
            Settle::LoadFailed => 2,
        }
    }

    /// The state of `code`; `None` for a code that is not known (the queue gives no such slot: fail closed).
    fn of(code: u8) -> Option<Settle> {
        match code {
            0 => Some(Settle::Busy),
            1 => Some(Settle::Ready),
            2 => Some(Settle::LoadFailed),
            _ => None,
        }
    }
}

/// What the queue of the pool does when a write thread settles: it takes the lock of the queue and wakes the sessions
/// that wait.
pub(crate) type SettleWake = Box<dyn Fn() + Send + Sync>;

/// What each runtime thread of one pool gets from the pool at its start.
#[derive(Clone)]
pub(crate) struct PoolShares {
    /// The server bundle of one generation: the threads of the generation hold one copy of it.
    pub(crate) bundle: Arc<Bundle>,
    /// The import table of `bundle`.
    pub(crate) imports: Arc<crate::resolver::ImportTable>,
    /// The settings of the packages, for `config.get`.
    pub(crate) package_config: Arc<PackageConfig>,
    /// The seed source of the pool, for the natives of `Date`, `newId`, `Math.random` and `crypto`.
    pub(crate) seed: Option<Arc<SeedSource>>,
    /// The engine counts of the start of the server that the pool belongs to.
    pub(crate) counts: Arc<EngineCounts>,
    /// The schema names of the pool, for the early checks of `ctx.db.read` (ruling 1 of plan user-sql-read).
    pub(crate) schema_names: Arc<SchemaNames>,
    /// The public URL of the server (`PoolSettings::public_url`), for `publicUrl()` and the frame rule.
    pub(crate) public_url: Option<Arc<url::Url>>,
}

/// What a runtime thread does at its start.
#[derive(Clone)]
pub(crate) struct Start {
    /// The server bundle of the thread: each load of the thread loads it.
    pub(crate) bundle: Arc<Bundle>,
    /// The import table of `bundle`.
    pub(crate) imports: Arc<crate::resolver::ImportTable>,
    pub(crate) settings: RuntimeSettings,
    pub(crate) kind: RuntimeKind,
    pub(crate) timer: Arc<dyn HookTimer>,
    /// The source map of the bundle, for the stack of a load that fails on the thread; `None` with no map.
    pub(crate) stacks: Option<Arc<StackMap>>,
    /// The settings of the packages, for `config.get`.
    pub(crate) package_config: Arc<PackageConfig>,
    /// The seed source of the pool, for the natives of `Date`, `newId`, `Math.random` and `crypto`.
    pub(crate) seed: Option<Arc<SeedSource>>,
    /// The counts of the start of the server that the thread belongs to.
    pub(crate) counts: Arc<EngineCounts>,
    /// The schema names of the pool: the natives `schemaHas` and `isTableName` read them.
    pub(crate) schema_names: Arc<SchemaNames>,
    /// The public URL of the server: the natives `publicUrl`, `isSameSite` and `isAllowedFrameOrigin` read it.
    pub(crate) public_url: Option<Arc<url::Url>>,
}

/// What the owner of a runtime thread and the thread share.
pub(crate) struct Control {
    /// Set by the drop of the owner: each interrupt handler of the thread stops its JS.
    pub(crate) stop: AtomicBool,
    /// The recreations of the write runtime.
    pub(crate) recreations: AtomicU64,
    /// The runtimes that the thread kept aside.
    pub(crate) kept: AtomicUsize,
    /// The places of a shared thread that its kept runtimes hold: each one holds the places of its memory
    /// (`call::places_of`), as a call of that memory does.
    pub(crate) kept_places: AtomicUsize,
    /// The size of a runtime of the thread after its first load; 0 before it.
    loaded_bytes: AtomicUsize,
    /// The most memory that the runtimes of a shared thread held at one time, by their memory limits (feature
    /// `test-support`).
    #[cfg(feature = "test-support")]
    pub(crate) memory_peak: AtomicUsize,
    /// The counts of the start of the server: a kept runtime and an abandoned thread count there too.
    counts: Arc<EngineCounts>,
    /// The loads of the bundle on the thread.
    pub(crate) loads: AtomicU64,
    /// The memory limit of one call: the bytes that Rust may hold for a call, the answers that wait in the mailbox (the
    /// M5 ruling) and the texts of its requests that are not answered yet (the part-1 ruling; final review of 3a, item
    /// 3): the limit of a call runtime on a shared thread, of the runtime on a write thread.
    answer_limit: usize,
    /// The messages that the owner sent and the thread did not finish: 0 when the thread is parked, with no JS running
    /// and no message waiting. A turn sends the requests of its call before its message ends, so a caller that reads 0
    /// and then finds no event in its channel knows that nothing of the call is in flight (plan 4d, ruling 33).
    pending: tokio::sync::watch::Sender<usize>,
    state: Mutex<ControlState>,
    /// The code of the `Settle` state of a write thread. A thread starts with its runtime loaded and no call.
    settle: AtomicU8,
    /// The wake of the queue for a settle, which the queue sets when the thread goes into a slot.
    settle_wake: OnceLock<SettleWake>,
    /// The reloads of the write runtime whose limits started (feature `test-support`): a test waits for one before it
    /// moves the clock past the wall backstop of the load, as the end of the load is read at the start of its limits.
    #[cfg(feature = "test-support")]
    pub(crate) reload_starts: ReloadStarts,
    /// Wakes the waits of `wait_for_gate_taken` when the JS takes a gate of `__test.block` (feature `test-support`).
    #[cfg(feature = "test-support")]
    gate_taken: std::sync::Condvar,
    /// Gets the name of the thread on which the owner of the thread drops it (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub(crate) drop_witness: Mutex<Option<std::sync::mpsc::Sender<String>>>,
}

/// The count of the started reloads of a write runtime, and its condition (feature `test-support`).
#[cfg(feature = "test-support")]
#[derive(Default)]
pub(crate) struct ReloadStarts {
    count: Mutex<u64>,
    changed: std::sync::Condvar,
}

#[cfg(feature = "test-support")]
impl ReloadStarts {
    /// Counts the start of a reload, after its end is set.
    pub(crate) fn note(&self) {
        *self.count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.changed.notify_all();
    }

    /// Blocks until `count` reloads started; false when they did not start in `guard`.
    pub(crate) fn wait_for(&self, count: u64, guard: Duration) -> bool {
        let started = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        self.changed.wait_timeout_while(started, guard, |started| *started < count).is_ok_and(|(_, timeout)| !timeout.timed_out())
    }
}

/// A request of the turn that runs: the call, the request, its text, its buffer and its package (`None` for a request that
/// came through the shared natives of a global).
pub(crate) type Sent = (u64, u64, String, Option<::bytes::Bytes>, Option<PackageName>);

/// What `Control::queue_request` did with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Queued {
    /// The request waits for the end of the turn.
    Yes,
    /// The call is over its memory limit: it ends `OutOfMemory`.
    Over,
    /// The request does not fit the free bytes of the call (whose limit it holds), which goes on.
    NoRoom(usize),
}

/// The part of [`Control`] behind its lock.
#[derive(Default)]
struct ControlState {
    /// The call whose JS runs now, and the end of its turn.
    running: Option<(u64, Instant)>,
    /// The wall backstop of the first load of the thread on the real clock, from the start of its limits (the entry
    /// module): `None` before that start, `Some(None)` for a backstop that never comes. The host waits for the load
    /// until this end plus `THREAD_GRACE`.
    first_load: Option<Option<Instant>>,
    /// The calls that the owner cut and whose cut the thread did not serve yet.
    cut: HashSet<u64>,
    /// The events channel of each call that the thread took and did not end.
    senders: HashMap<u64, EventSink>,
    /// The wakers of `on_turn`.
    wakers: Vec<Arc<tokio::sync::Notify>>,
    /// The primitive requests that the JS of the turn that runs made: the call, the request and its text. They go to
    /// their callers at the end of the turn, when the engine knows that their call still lives (spec 7.3).
    outbox: Vec<Sent>,
    /// The bytes that Rust holds for each call: the answers that wait in the mailbox, and the texts and the buffers of
    /// its requests that are not answered yet.
    queued: HashMap<u64, usize>,
    /// The bytes of the text of each request (call, request) that is not answered yet: they leave `queued` with its
    /// answer.
    requests: HashMap<(u64, u64), usize>,
    /// The calls whose bytes in Rust went over `answer_limit`: each ends `OutOfMemory`, and gets no more answers and
    /// sends no more requests.
    over: HashSet<u64>,
    /// The in-flight permits of each call that has them (`CallStart::permits`).
    call_permits: HashMap<u64, Arc<tokio::sync::Semaphore>>,
    /// The limit of the bytes in Rust of each call with a memory limit of its own (`CallStart::memory_bytes`), in place
    /// of `answer_limit`.
    answer_limits: HashMap<u64, usize>,
    /// The permit that each request of a kind that takes one (`SideKind::takes_permit`) took when the JS made it; `None`
    /// when the call had none left. The caller takes it when it serves the request (`take_permit`); each end of the call
    /// drops what is left (`drop_permits`).
    taken: HashMap<(u64, u64), Taken>,
    /// The calls of this shared thread that hold an open transaction (the writer), as the pool task set them, each with
    /// the serial of its hold: while one of them is a started call of the thread, the thread starts no new call (G107).
    /// More than one, because a writer scope can outlive its transaction for a short time (fact 10g). The serial tells
    /// two holds of one call apart (transactions back to back), so that one start comes between them (ruling R16).
    writer_holds: BTreeMap<u64, WriterHold>,
    /// The serial of the last hold of the writer.
    hold_serial: u64,
    /// The gates of `__test.block`.
    #[cfg(feature = "test-support")]
    gates: HashMap<String, Receiver<()>>,
    /// The flags of `__test.flag`.
    #[cfg(feature = "test-support")]
    flags: HashSet<String>,
}

/// The hold of the writer of one call.
struct WriterHold {
    serial: u64,
    /// The CPU meter of the transaction of the call (`TxHandle::cpu_meter`): the engine adds each turn of the call.
    js_cpu: Arc<AtomicU64>,
}

impl ControlState {
    /// Drops the permits of the call `call`: its semaphore and the permits of the requests that the caller did not take.
    fn drop_permits(&mut self, call: u64) {
        self.call_permits.remove(&call);
        // Each end of a call comes here: its own limit of bytes goes with it, and so does its hold of the writer.
        self.answer_limits.remove(&call);
        self.writer_holds.remove(&call);
        self.taken.retain(|(of, _), _| *of != call);
    }
}

impl Control {
    pub(crate) fn new(answer_limit: usize, counts: Arc<EngineCounts>) -> Control {
        Control {
            stop: AtomicBool::new(false),
            recreations: AtomicU64::new(0),
            kept: AtomicUsize::new(0),
            kept_places: AtomicUsize::new(0),
            loaded_bytes: AtomicUsize::new(0),
            #[cfg(feature = "test-support")]
            memory_peak: AtomicUsize::new(0),
            counts,
            loads: AtomicU64::new(0),
            answer_limit,
            pending: tokio::sync::watch::Sender::new(0),
            state: Mutex::new(ControlState::default()),
            settle: AtomicU8::new(Settle::Ready.code()),
            settle_wake: OnceLock::new(),
            #[cfg(feature = "test-support")]
            reload_starts: ReloadStarts::default(),
            #[cfg(feature = "test-support")]
            gate_taken: std::sync::Condvar::new(),
            #[cfg(feature = "test-support")]
            drop_witness: Mutex::new(None),
        }
    }

    /// Counts an answer of `bytes` for the call `call` that goes to the mailbox. False when the call is over the limit
    /// (now or before): the answer is not queued, and the call ends `OutOfMemory`.
    fn queue_answer(&self, call: u64, bytes: usize) -> bool {
        self.count_bytes(&mut self.state(), call, bytes)
    }

    /// Adds `bytes` to the bytes that Rust holds for the call `call`. False when the call is over the limit (now or
    /// before): the caller drops what it would have held.
    fn count_bytes(&self, state: &mut ControlState, call: u64, bytes: usize) -> bool {
        if state.over.contains(&call) {
            return false;
        }
        let limit = state.answer_limits.get(&call).copied().unwrap_or(self.answer_limit);
        let queued = state.queued.entry(call).or_default();
        *queued = queued.saturating_add(bytes);
        if *queued > limit {
            state.queued.remove(&call);
            state.requests.retain(|(of, _), _| *of != call);
            state.over.insert(call);
            return false;
        }
        true
    }

    /// The request `request` of the call `call` got its answer: the bytes of its text leave the count of the call.
    fn answered(&self, call: u64, request: u64) {
        let mut state = self.state();
        if let Some(bytes) = state.requests.remove(&(call, request))
            && let Some(queued) = state.queued.get_mut(&call)
        {
            *queued = queued.saturating_sub(bytes);
            if *queued == 0 {
                state.queued.remove(&call);
            }
        }
    }

    /// The thread took an answer of `bytes` of the call `call` from the mailbox.
    pub(crate) fn took_answer(&self, call: u64, bytes: usize) {
        let mut state = self.state();
        if let Some(queued) = state.queued.get_mut(&call) {
            *queued = queued.saturating_sub(bytes);
            if *queued == 0 {
                state.queued.remove(&call);
            }
        }
    }

    /// True when the answers of the call `call` went over the limit.
    pub(crate) fn is_over(&self, call: u64) -> bool {
        self.state().over.contains(&call)
    }

    /// Forgets the answer counts of a call that ended.
    pub(crate) fn forget_answers(&self, call: u64) {
        let mut state = self.state();
        state.queued.remove(&call);
        state.requests.retain(|(of, _), _| *of != call);
        state.over.remove(&call);
        state.drop_permits(call);
    }

    /// Takes the in-flight permit of the request `request` of the call `call` now, in the order of the JS. A call with no
    /// permits (`CallStart::permits`) takes none.
    fn hold_permit(&self, call: u64, request: u64) {
        let mut state = self.state();
        if let Some(permits) = state.call_permits.get(&call).cloned() {
            state.taken.insert((call, request), permits.try_acquire_owned().ok());
        }
    }

    /// What the request `request` of the call `call` took when the JS made it (`Some(None)`: the call had no permit
    /// left). `None` when it took nothing: the call has no permits, or it ended and its permits went with it, so the
    /// caller does not serve the request.
    pub(crate) fn take_permit(&self, call: u64, request: u64) -> Option<Taken> {
        self.state().taken.remove(&(call, request))
    }

    /// The permits that the calls hold: (calls with permits, requests that took one and are not served yet).
    #[cfg(feature = "test-support")]
    pub(crate) fn permit_entries(&self) -> (usize, usize) {
        let state = self.state();
        (state.call_permits.len(), state.taken.len())
    }

    /// The state. A panic of a thread that held the lock leaves it whole: each change is one statement.
    fn state(&self) -> MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `event` to the call `call`; false when the call has no channel or its receiver is gone.
    pub(crate) fn send(&self, call: u64, event: CallEvent) -> bool {
        self.state().senders.get(&call).is_some_and(|sender| sender.send(event))
    }

    /// The bytes that Rust may still hold for the call `call` (0 for a call over its limit), and its limit.
    fn free_bytes(&self, call: u64) -> (usize, usize) {
        let state = self.state();
        let limit = state.answer_limits.get(&call).copied().unwrap_or(self.answer_limit);
        if state.over.contains(&call) {
            return (0, limit);
        }
        (limit.saturating_sub(state.queued.get(&call).copied().unwrap_or(0)), limit)
    }

    /// Keeps a request of the turn that runs, for `take_outbox`. Its text and its buffer count against the memory limit
    /// of its call until its answer (`answered`). `Over` when the call is over the limit (now or before): they are
    /// dropped, and the call ends `OutOfMemory` (the interrupt handler fires while its JS runs; else at the end of the
    /// turn). With `fit`, a request that does not fit the free bytes of the call is `NoRoom`: it is dropped, and the
    /// call is not marked over (the native refuses it with an error that the JS can catch, ruling C16).
    fn queue_request(&self, call: u64, request: u64, sent: (String, Option<::bytes::Bytes>, Option<PackageName>), fit: bool) -> Queued {
        let (text, bytes, package) = sent;
        let held = text.len().saturating_add(bytes.as_ref().map_or(0, ::bytes::Bytes::len));
        let mut state = self.state();
        if fit && !state.over.contains(&call) {
            let limit = state.answer_limits.get(&call).copied().unwrap_or(self.answer_limit);
            let queued = state.queued.get(&call).copied().unwrap_or(0);
            if queued.saturating_add(held) > limit {
                return Queued::NoRoom(limit);
            }
        }
        if !self.count_bytes(&mut state, call, held) {
            return Queued::Over;
        }
        state.requests.insert((call, request), held);
        state.outbox.push((call, request, text, bytes, package));
        Queued::Yes
    }

    /// The requests that the turn made, in order.
    pub(crate) fn take_outbox(&self) -> Vec<Sent> {
        std::mem::take(&mut self.state().outbox)
    }

    /// Sends the end of the call `call`, and drops its channel. A caller that is gone gets nothing.
    /// The permits of the call go with its end: a request of the call that the caller did not read yet is not served.
    pub(crate) fn end(&self, call: u64, end: CallEnd) {
        let mut state = self.state();
        state.drop_permits(call);
        if let Some(sender) = state.senders.remove(&call) {
            sender.send(CallEvent::Ended(end));
        }
    }

    /// Drops the channel, the permits and the hold of the writer of the call `call` with no end.
    pub(crate) fn forget(&self, call: u64) {
        let mut state = self.state();
        state.senders.remove(&call);
        state.drop_permits(call);
    }

    /// Notes that the call `call` holds the writer (G107), with a new serial and the CPU meter of its transaction.
    fn hold_writer(&self, call: u64, js_cpu: Arc<AtomicU64>) {
        let mut state = self.state();
        state.hold_serial = state.hold_serial.wrapping_add(1);
        let serial = state.hold_serial;
        state.writer_holds.insert(call, WriterHold { serial, js_cpu });
    }

    /// The CPU meter of the transaction that the call `call` holds the writer for (G112).
    pub(crate) fn writer_meter(&self, call: u64) -> Option<Arc<AtomicU64>> {
        self.state().writer_holds.get(&call).map(|hold| hold.js_cpu.clone())
    }

    /// Ends the hold of the writer of the call `call`; true when the call held it.
    fn release_writer(&self, call: u64) -> bool {
        self.state().writer_holds.remove(&call).is_some()
    }

    /// The serial of the hold of the smallest call that holds the writer and for which `started` is true (a started call
    /// of the thread). The hold of any other call is ignored.
    pub(crate) fn writer_hold(&self, started: impl Fn(u64) -> bool) -> Option<u64> {
        self.state().writer_holds.iter().find(|(call, _)| started(**call)).map(|(_, hold)| hold.serial)
    }

    /// Drops the channel of each call.
    pub(crate) fn disconnect_all(&self) {
        let mut state = self.state();
        let senders = std::mem::take(&mut state.senders);
        state.call_permits.clear();
        state.answer_limits.clear();
        state.writer_holds.clear();
        let taken = std::mem::take(&mut state.taken);
        drop(state);
        drop(senders);
        drop(taken);
    }

    /// Drops the permits of each call (after a panic, when the channels stay).
    pub(crate) fn drop_all_permits(&self) {
        let mut state = self.state();
        state.call_permits.clear();
        let taken = std::mem::take(&mut state.taken);
        drop(state);
        drop(taken);
    }

    /// Sets the wall backstop of the first load of the thread, on the real clock, at the start of its limits.
    pub(crate) fn arm_first_load(&self, backstop: Option<Instant>) {
        self.state().first_load = Some(backstop);
    }

    fn first_load(&self) -> Option<Option<Instant>> {
        self.state().first_load
    }

    /// Sets the call whose JS runs now, and wakes each waker of `on_turn` when a turn starts.
    pub(crate) fn set_running(&self, running: Option<(u64, Instant)>) {
        let mut state = self.state();
        state.running = running;
        if running.is_some() {
            for waker in &state.wakers {
                waker.notify_one();
            }
        }
    }

    /// Counts one call of the interrupt handler of a runtime of this thread (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub(crate) fn note_interrupt_poll(&self) {
        self.counts.interrupt_polls.fetch_add(1, Ordering::SeqCst);
    }

    /// Counts one budget check of a native of a runtime of this thread (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub(crate) fn note_native_budget_check(&self) {
        self.counts.native_budget_checks.fetch_add(1, Ordering::SeqCst);
    }

    /// Counts one read of the thread CPU clock in the interrupt handler of a runtime of this thread (feature
    /// `test-support`).
    #[cfg(feature = "test-support")]
    pub(crate) fn note_interrupt_cpu_read(&self) {
        self.counts.interrupt_cpu_reads.fetch_add(1, Ordering::SeqCst);
    }

    /// Takes the loaded size of the first load of the thread, for the thread and for the counts of the start.
    pub(crate) fn note_loaded(&self, bytes: usize) {
        self.loaded_bytes.store(bytes, Ordering::SeqCst);
        self.counts.loaded_bytes.fetch_max(bytes, Ordering::SeqCst);
    }

    /// `Stop` when the stop flag is set, `Cut` when the owner cut the call whose JS runs now.
    pub(crate) fn halt(&self) -> Option<Fired> {
        if self.stop.load(Ordering::SeqCst) {
            return Some(Fired::Stop);
        }
        let state = self.state();
        let running = state.running.map(|(call, _)| call);
        if running.is_some_and(|call| state.over.contains(&call)) {
            return Some(Fired::Memory);
        }
        running.is_some_and(|call| state.cut.contains(&call)).then_some(Fired::Cut)
    }

    /// True when the stop flag is set.
    pub(crate) fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Sets the `Settle` state of the write thread; the engine thread calls it. A change to a state that settles the
    /// thread (`Ready`, `LoadFailed`) wakes the queue, which may give the slot now. The state is stored before the wake,
    /// so a session that the queue wakes later (a give back) reads it too.
    pub(crate) fn settle(&self, settle: Settle) {
        let before = self.settle.swap(settle.code(), Ordering::SeqCst);
        if settle != Settle::Busy
            && before != settle.code()
            && let Some(wake) = self.settle_wake.get()
        {
            wake();
        }
    }

    /// The `Settle` state of the write thread; `None` for a code that is not known.
    pub(crate) fn settled(&self) -> Option<Settle> {
        Settle::of(self.settle.load(Ordering::SeqCst))
    }

    /// Takes the cut of the call `call` (the thread serves it now).
    pub(crate) fn take_cut(&self, call: u64) {
        self.state().cut.remove(&call);
    }

    /// The receiver of the gate `name`.
    #[cfg(feature = "test-support")]
    fn take_gate(&self, name: &str) -> Option<Receiver<()>> {
        let gate = self.state().gates.remove(name);
        self.gate_taken.notify_all();
        gate
    }

    /// Blocks until the JS took the gate `name` of `__test.block` (it waits at the gate from then on, in native code, so
    /// no limit of its interrupt handler ends it); false when it did not in `guard`.
    #[cfg(feature = "test-support")]
    pub(crate) fn wait_for_gate_taken(&self, name: &str, guard: Duration) -> bool {
        let state = self.state();
        self.gate_taken
            .wait_timeout_while(state, guard, |state| state.gates.contains_key(name))
            .is_ok_and(|(_, timeout)| !timeout.timed_out())
    }

    /// True when the flag `name` is set on this thread or for the process (`set_process_flag_for_tests`).
    #[cfg(feature = "test-support")]
    fn flag(&self, name: &str) -> bool {
        self.state().flags.contains(name) || process_flags().lock().unwrap_or_else(PoisonError::into_inner).contains(name)
    }
}

/// The flags of `__test.flag(name)` for each thread of the process: a thread that starts later (a restart of a slot of
/// the pool) sees them at its load. A test uses a name of its own.
#[cfg(feature = "test-support")]
fn process_flags() -> &'static Mutex<HashSet<String>> {
    static FLAGS: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    FLAGS.get_or_init(Mutex::default)
}

/// Sets or clears the flag `name` of `__test.flag(name)` for each runtime thread of the process.
#[cfg(feature = "test-support")]
pub(crate) fn set_process_flag_for_tests(name: &str, on: bool) {
    let mut flags = process_flags().lock().unwrap_or_else(PoisonError::into_inner);
    if on {
        flags.insert(name.to_string());
    } else {
        flags.remove(name);
    }
}

/// The process flag of [`time_interrupts_off_for_tests`].
#[cfg(feature = "test-support")]
const TIME_INTERRUPTS_OFF: &str = "ferrobase:time-interrupts-off";

/// Turns off (`off`) or on again the time ends of the interrupt handler of each runtime of the process: the load limit,
/// the deadline of a call and the turn limit then never stop the JS, and only the host's wait of the limit plus
/// [`THREAD_GRACE`] ends it. The stop flag and a cut still stop the JS. A test of the host's abandon of a native loop
/// uses it, so that the JS before the loop never stops at the limit when the machine is busy: the result then does
/// not depend on the load of the machine.
#[cfg(feature = "test-support")]
pub fn time_interrupts_off_for_tests(off: bool) {
    set_process_flag_for_tests(TIME_INTERRUPTS_OFF, off);
}

/// True when [`time_interrupts_off_for_tests`] turned the time ends off. It reads only the process flags, not the state
/// of a `Control`, because the interrupt handler calls it.
#[cfg(feature = "test-support")]
pub(crate) fn time_interrupts_off() -> bool {
    process_flags().lock().unwrap_or_else(PoisonError::into_inner).contains(TIME_INTERRUPTS_OFF)
}

/// A thread whose runtimes and their `Persistent` values must never be dropped (a drop after a panic can abort). The
/// values of `__test.leak` are forgotten at the end of the thread too.
struct Forgotten;

impl Drop for Forgotten {
    fn drop(&mut self) {
        #[cfg(feature = "test-support")]
        LEAKED.with(|leaked| std::mem::forget(leaked.take()));
    }
}

#[cfg(feature = "test-support")]
thread_local! {
    /// The values of `__test.leak`: a cell of the thread that the rule of the drop does not clear.
    static LEAKED: RefCell<Vec<Persistent<Object<'static>>>> = const { RefCell::new(Vec::new()) };
}

/// One runtime thread. Dropping it ends the thread.
///
/// The runtimes and their contexts never leave the thread: each request is a message. A write thread has one runtime
/// that serves each call; a shared thread gives each call a runtime of its own (`RuntimeKind`). `start` gives the raw
/// registration table of the load for `Registrations::check`.
///
/// The host never waits for the thread without a bound. The engine does not poll the interrupt handler in some of its
/// native loops (`tests/native_loops.rs` lists the known ones: `join`, `sort`, a spread and others on a sparse array or
/// an array-like with a length of 2^32 or more). When a load does not answer in the wall backstop of its limit (two
/// times the limit) plus [`THREAD_GRACE`], or the thread does not end in [`THREAD_GRACE`] after a stop, the host
/// abandons the thread: it does not join it, it logs the `error` event `runtime_thread_abandoned`, and
/// [`EngineCounts::abandoned`] counts it. The load ends with `LoadError::Timeout`; the events channel of each call of
/// the thread disconnects.
///
/// - A bounded native call that runs longer than the backstop plus the grace is abandoned though it would end. Such a
///   thread ends later by itself and frees its runtimes.
/// - A call in an endless native loop holds one core and the memory of the runtimes of the thread until the process
///   ends.
///
/// Only a patch of the engine (an interrupt poll in its loops) or a runtime in a separate process closes this class.
/// The owner decides.
pub struct RuntimeThread {
    mailbox: Option<std::sync::mpsc::Sender<Message>>,
    thread: Option<JoinHandle<()>>,
    /// Disconnects when the thread returns.
    ended: Receiver<()>,
    control: Arc<Control>,
    #[cfg(feature = "test-support")]
    eval_limit: Duration,
    #[cfg(feature = "test-support")]
    ended_for_tests: Mutex<Option<Receiver<()>>>,
}

impl RuntimeThread {
    /// Starts a write thread (`RuntimeKind::Write`), loads `bundle` in a new runtime on it, and returns the thread with
    /// the raw registration table of the load. A load that fails ends the thread before this function returns, so its
    /// runtime is dropped (or, when the thread does not answer, abandons it).
    ///
    /// # Errors
    ///
    /// The bundle does not parse, throws or rejects, leaves a rejection that it does not handle, or awaits a promise
    /// that nothing resolves (`LoadError::Bundle`); it runs past `settings.load_limit` of CPU time or past its wall
    /// backstop (`LoadError::Timeout`), also in a native call that ends after the limit or that never ends (then the
    /// thread is abandoned); it runs past
    /// `settings.loaded_memory_max_bytes` (`LoadError::MemoryLimit`); it makes more than `MAX_REGISTRATIONS` registrations
    /// (`LoadError::Registration`); the module `ferrobase:server` fails (`LoadError::Glue`); QuickJS fails
    /// (`LoadError::Engine`); or the thread does not start or ends (`LoadError::Thread`).
    pub fn start(bundle: &Bundle, settings: &RuntimeSettings) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        RuntimeThread::start_with_timer(bundle, settings, Arc::new(SystemTimer))
    }

    /// As `start`, with the clock of the thread: after the evaluation of the entry module and after the job drain, a
    /// load that `timer` gives as past the wall backstop of the load limit fails with `LoadError::Timeout` (a long
    /// native call does not stop at the interrupt). The CPU limit of the load, and the interrupt handler of the load,
    /// use the real clocks; the interrupt handlers of the calls use `timer`.
    ///
    /// # Errors
    ///
    /// As for `start`.
    pub fn start_with_timer(
        bundle: &Bundle,
        settings: &RuntimeSettings,
        timer: Arc<dyn HookTimer>,
    ) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        RuntimeThread::start_kind(bundle, settings, RuntimeKind::Write, timer)
    }

    /// As `start_with_timer`, for a kind. `start` and `start_with_timer` stay and mean `RuntimeKind::Write`.
    /// A shared thread loads the bundle one time in a runtime that it then drops: the load gives the raw table.
    ///
    /// # Errors
    ///
    /// As for `start`. On a shared thread the load has the memory limit of a call. A source map of `bundle` that does
    /// not parse is `LoadError::SourceMap`: the thread maps the stack of its own load events through it (spec 12.3).
    pub fn start_kind(
        bundle: &Bundle,
        settings: &RuntimeSettings,
        kind: RuntimeKind,
        timer: Arc<dyn HookTimer>,
    ) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        RuntimeThread::start_counted(bundle, settings, kind, timer, EngineCounts::new())
    }

    /// As `start_kind`, with the counts of the start that the thread belongs to: a runtime that it keeps aside and an
    /// abandon of the thread count in `counts`. `start`, `start_with_timer` and `start_kind` give a new value each.
    ///
    /// # Errors
    ///
    /// As for `start_kind`.
    pub fn start_counted(
        bundle: &Bundle,
        settings: &RuntimeSettings,
        kind: RuntimeKind,
        timer: Arc<dyn HookTimer>,
        counts: Arc<EngineCounts>,
    ) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        let stacks = StackMap::of_bundle(bundle)?.map(Arc::new);
        let bundle = Arc::new(bundle.clone());
        let shares = PoolShares {
            imports: Arc::new(crate::resolver::ImportTable::of(&bundle)),
            bundle,
            package_config: Arc::default(),
            seed: None,
            counts,
            schema_names: Arc::default(),
            public_url: None,
        };
        RuntimeThread::start_mapped(settings, kind, timer, stacks, shares)
    }

    /// As `start_counted`, with the source map that the pool read one time for its generation, and what the threads of
    /// the pool share.
    pub(crate) fn start_mapped(
        settings: &RuntimeSettings,
        kind: RuntimeKind,
        timer: Arc<dyn HookTimer>,
        stacks: Option<Arc<StackMap>>,
        shares: PoolShares,
    ) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        let PoolShares { bundle, imports, package_config, seed, counts, schema_names, public_url } = shares;
        RuntimeThread::spawn(Start {
            imports,
            bundle,
            settings: *settings,
            kind,
            timer,
            stacks,
            package_config,
            seed,
            counts,
            schema_names,
            public_url,
        })
    }

    fn spawn(start: Start) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        let (mailbox, inbox) = std::sync::mpsc::channel();
        let (loaded, load_result) = std::sync::mpsc::sync_channel(1);
        let (ended_sender, ended) = std::sync::mpsc::channel::<()>();
        #[cfg(feature = "test-support")]
        let (test_sender, test_ended) = std::sync::mpsc::channel::<()>();
        let settings = start.settings;
        let spawned = Instant::now();
        let answer_limit = match start.kind {
            RuntimeKind::Shared { call_memory_bytes, .. } => call_memory_bytes,
            RuntimeKind::Write => settings.memory_bytes,
        };
        let control = Arc::new(Control::new(answer_limit, start.counts.clone()));
        let thread_control = control.clone();
        // The events of server code go to the subscriber of the thread that starts the runtime (the helper keeps it).
        let thread = ferrobase_log::thread("ferrobase-js")
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || {
                let _ended = ended_sender;
                #[cfg(feature = "test-support")]
                let _test_ended = test_sender;
                let _forgotten = Forgotten;
                serve(&start, inbox, &loaded, &thread_control);
            })
            .map_err(|error| LoadError::Thread(error.to_string()))?;
        let mut runtime = RuntimeThread {
            mailbox: Some(mailbox),
            thread: Some(thread),
            ended,
            control,
            #[cfg(feature = "test-support")]
            eval_limit: settings.load_limit,
            #[cfg(feature = "test-support")]
            ended_for_tests: Mutex::new(Some(test_ended)),
        };
        // The engine ends the load at its CPU limit or at its wall backstop, both from the start of the entry module; a
        // native loop that never polls is abandoned at the backstop plus the grace. The end of the wait moves when the
        // limits of the load start during it.
        let answer = loop {
            let end = first_load_wait_end(spawned, settings.load_limit, runtime.control.first_load());
            // A limit too large for an `Instant` is a limit that never comes.
            let Some(end) = end else { break load_result.recv().map_err(|_| RecvTimeoutError::Disconnected) };
            match load_result.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Err(RecvTimeoutError::Timeout)
                    if first_load_wait_end(spawned, settings.load_limit, runtime.control.first_load()) != Some(end) => {}
                answer => break answer,
            }
        };
        match answer {
            Ok(Ok(raw)) => Ok((runtime, raw)),
            Ok(Err(error)) => Err(error),
            Err(RecvTimeoutError::Timeout) => {
                runtime.abandon("load");
                Err(LoadError::Timeout(settings.load_limit))
            }
            Err(RecvTimeoutError::Disconnected) => Err(LoadError::Thread("the runtime thread ended before its load ended".to_string())),
        }
    }

    /// Starts a call. The events of the call come on `call.events`.
    ///
    /// # Errors
    ///
    /// The thread ended.
    pub fn begin(&self, call: CallStart) -> Result<(), ThreadGone> {
        let CallStart {
            id,
            parent,
            target,
            input,
            origin: _,
            deadline,
            run_limit,
            cpu,
            events,
            trace,
            clock,
            date_clock,
            permits,
            turn_limit,
            memory_bytes,
            ahead,
        } = call;
        // The owner holds the channel, so that it disconnects when the thread is abandoned.
        let mut state = self.control.state();
        state.senders.insert(id, events);
        if let Some(permits) = permits {
            state.call_permits.insert(id, permits);
        }
        // A call with a memory limit of its own: the bytes that Rust holds for it have that limit too.
        if let Some(memory) = memory_bytes {
            state.answer_limits.insert(id, memory);
        }
        drop(state);
        let begun =
            Begun { id, parent, target, input, deadline, run_limit, cpu, trace, clock, date_clock, turn_limit, memory_bytes, ahead };
        let sent = self.message(Message::Begin(begun));
        if sent.is_err() {
            self.control.forget(id);
        }
        sent
    }

    /// The answer to a `CallEvent::Request`. An answer for a call that ended or was cut is dropped.
    ///
    /// The answers that wait in the mailbox count against the memory limit of their call (the M5 ruling). An answer
    /// that takes the call over the limit, and each later one, is not queued: the thread ends the call `OutOfMemory`
    /// (at once when its JS runs, else at the next message of the call), and the caller stops serving it
    /// (`call_over`).
    ///
    /// # Errors
    ///
    /// The thread ended.
    pub fn answer(&self, call: u64, request: u64, text: String) -> Result<(), ThreadGone> {
        self.answer_bytes(call, request, text, None)
    }

    /// Answers `request` of `call` with `text` and one buffer, which the JS gets as a new `ArrayBuffer` (the promise of
    /// `native.requestBytes` resolves with `[text, buffer]`; the promise of `native.request` gets the text only). The
    /// bytes count against the memory limit of the call as the text does.
    ///
    /// # Errors
    ///
    /// The thread ended.
    pub fn answer_bytes(&self, call: u64, request: u64, text: String, bytes: Option<::bytes::Bytes>) -> Result<(), ThreadGone> {
        self.answer_charged(call, request, (text, bytes), Duration::ZERO)
    }

    /// Answers `request` of `call` with `text`, and charges `charge` to the CPU time of the chain of the call: the CPU
    /// time of the serving thread while it served the request, less what the nested serves in it charged (ruling 2 of
    /// the plan of hook limits that count CPU time). The thread takes the charge off the CPU budget of the outermost
    /// call of the chain before the turn of the answer.
    ///
    /// # Errors
    ///
    /// The thread ended.
    pub fn answer_with_charge(&self, call: u64, request: u64, text: String, charge: Duration) -> Result<(), ThreadGone> {
        self.answer_charged(call, request, (text, None), charge)
    }

    fn answer_charged(
        &self,
        call: u64,
        request: u64,
        (text, bytes): (String, Option<::bytes::Bytes>),
        charge: Duration,
    ) -> Result<(), ThreadGone> {
        // The text of the request leaves the count of the call, and its answer comes in.
        self.control.answered(call, request);
        let held = text.len().saturating_add(bytes.as_ref().map_or(0, ::bytes::Bytes::len));
        if self.control.queue_answer(call, held) {
            self.message(Message::Answer { call, request, text, bytes, charge })
        } else {
            self.message(Message::Answer { call, request, text: String::new(), bytes: None, charge })
        }
    }

    /// True when the answers of the call `call` went over its memory limit: the caller serves it no more.
    #[must_use]
    pub fn call_over(&self, call: u64) -> bool {
        self.control.is_over(call)
    }

    /// What the request `request` of the call `call` took when the JS made it (see `Control::take_permit`).
    pub(crate) fn take_permit(&self, call: u64, request: u64) -> Option<Taken> {
        self.control.take_permit(call, request)
    }

    /// What the request `request` of the call `call` took when the JS made it: `None` when it took nothing, `Some(None)`
    /// when the call had no permit left, else the permit. The test drops the permit to model a send that ended.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn take_permit_for_tests(&self, call: u64, request: u64) -> Option<Option<tokio::sync::OwnedSemaphorePermit>> {
        self.control.take_permit(call, request)
    }

    /// The permits that the calls of this thread hold: (calls with permits, requests that took one and are not served).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn permit_entries_for_tests(&self) -> (usize, usize) {
        self.control.permit_entries()
    }

    /// Ends a call. When it waits: no JS of it runs after this. When it runs: the interrupt handler stops its JS.
    /// The call sends `Ended(Timeout(TimeoutOf::Call))`. A cut of a call that ended does nothing.
    ///
    /// # Errors
    ///
    /// The thread ended.
    pub fn cut(&self, call: u64) -> Result<(), ThreadGone> {
        self.control.state().cut.insert(call);
        self.message(Message::Cut { call })
    }

    /// Notes that the call `call` of this shared thread holds the writer: the thread starts no new call until the hold
    /// ends (G107). The pool task sets it before it sends the answer "begun" of the transaction.
    pub(crate) fn hold_writer(&self, call: u64, js_cpu: Arc<AtomicU64>) {
        self.control.hold_writer(call, js_cpu);
    }

    /// Ends the hold of the writer of the call `call`. With `wake`, a thread that can be parked tries a start again
    /// (`Message::Wake`); without it, a message that follows (the answer of the commit or of the rollback) does that.
    pub(crate) fn release_writer(&self, call: u64, wake: bool) {
        // A thread that ended gets no wake, and needs none.
        if self.control.release_writer(call) && wake {
            let _ = self.message(Message::Wake);
        }
    }

    /// The call and the end of the turn that runs now; `None` when the thread runs no JS. For the watchdog.
    #[must_use]
    pub fn running(&self) -> Option<(u64, Instant)> {
        self.control.state().running
    }

    /// Wakes `waker` at each start of a turn of this thread. For the watchdog.
    pub fn on_turn(&self, waker: Arc<tokio::sync::Notify>) {
        self.control.state().wakers.push(waker);
    }

    /// The control of the thread, for a wait of a test that must not hold the lock of the thread's owner.
    #[cfg(feature = "test-support")]
    pub(crate) fn control(&self) -> Arc<Control> {
        self.control.clone()
    }

    /// The loads of the bundle on the thread so far.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn loads_for_tests(&self) -> u64 {
        self.control.loads.load(Ordering::SeqCst)
    }

    /// How many times the thread made its runtime again (a write thread only; a shared thread gives 0).
    #[must_use]
    pub fn recreations(&self) -> u64 {
        self.control.recreations.load(Ordering::SeqCst)
    }

    /// The runtimes of this thread that it kept aside. On a shared thread each one holds one of `calls`.
    #[must_use]
    pub fn kept(&self) -> usize {
        self.control.kept.load(Ordering::SeqCst)
    }

    /// The `Settle` state of the write thread, for the queue; `None` for a code that is not known.
    pub(crate) fn settled(&self) -> Option<Settle> {
        self.control.settled()
    }

    /// Sets the wake of the queue for a settle of this thread. A second wake is ignored: a thread goes into one slot.
    pub(crate) fn on_settle(&self, wake: SettleWake) {
        let _ = self.control.settle_wake.set(wake);
    }

    /// Asks the thread to load its write runtime again when its last load failed (`Message::Prepare`). The thread calls
    /// `reply` with true when the runtime is ready; it drops `reply` with no call when it ends first.
    ///
    /// # Errors
    ///
    /// The thread ended (`reply` is dropped).
    pub(crate) fn prepare(&self, reply: PrepareReply) -> Result<(), ThreadGone> {
        self.message(Message::Prepare { reply })
    }

    /// The size of a runtime of this thread after its first load.
    pub(crate) fn loaded_bytes(&self) -> usize {
        self.control.loaded_bytes.load(Ordering::SeqCst)
    }

    /// The places of this shared thread that its kept runtimes hold.
    pub(crate) fn kept_places(&self) -> usize {
        self.control.kept_places.load(Ordering::SeqCst)
    }

    /// The most memory that the runtimes of this shared thread held at one time (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub(crate) fn memory_peak(&self) -> usize {
        self.control.memory_peak.load(Ordering::SeqCst)
    }

    fn message(&self, message: Message) -> Result<(), ThreadGone> {
        self.control.pending.send_modify(|count| *count += 1);
        match &self.mailbox {
            Some(mailbox) if mailbox.send(message).is_ok() => Ok(()),
            _ => {
                self.control.pending.send_modify(|count| *count = count.saturating_sub(1));
                Err(ThreadGone)
            }
        }
    }

    /// The count of the messages that the thread did not finish; it is 0 while the thread is parked.
    pub(crate) fn parked(&self) -> tokio::sync::watch::Receiver<usize> {
        self.control.pending.subscribe()
    }

    /// Gives up the thread: it is not joined, nothing is sent to it again, and the events channel of each of its calls
    /// disconnects.
    fn abandon(&mut self, during: &'static str) {
        // The count and the event come before the disconnect: a caller that sees its call end by the disconnect then
        // also sees both. After the disconnect, this thread can be preempted before it logs, while the caller goes on.
        let abandoned = self.control.counts.note_abandoned();
        tracing::error!(
            during,
            abandoned,
            "runtime_thread_abandoned: the runtime thread did not answer in its limit; it keeps one core busy until the process ends"
        );
        self.mailbox = None;
        self.thread = None;
        self.control.disconnect_all();
    }

    /// Evaluates `script` as a global script on the write runtime, under the load limit of the runtime, runs the jobs
    /// that it leaves, and gives its value as text; a promise gives the value that it resolves to. The error is the
    /// text of the thrown value. The wait for the answer has the limit plus [`THREAD_GRACE`].
    ///
    /// # Errors
    ///
    /// The script throws or rejects, the thread does not answer in time, the thread has no write runtime, or the
    /// thread ended.
    #[cfg(feature = "test-support")]
    pub fn eval_for_tests(&self, script: &str) -> Result<String, String> {
        let (reply, answer) = std::sync::mpsc::channel();
        self.message(Message::Eval { script: script.to_string(), limit: self.eval_limit, reply }).map_err(|gone| gone.to_string())?;
        let wait = self.eval_limit.saturating_add(THREAD_GRACE);
        answer.recv_timeout(wait).map_err(|error| format!("the runtime thread did not answer: {error}"))?
    }

    /// Calls, from JS, a host function that panics. The panic does not unwind across the C frames of QuickJS: the
    /// binding catches it and resumes it on the runtime thread, which ends.
    ///
    /// # Errors
    ///
    /// The thread ended (the expected result), or the thread did not start.
    #[cfg(feature = "test-support")]
    pub fn panic_in_host_for_tests(&self) -> Result<String, String> {
        let (reply, answer) = std::sync::mpsc::channel();
        self.message(Message::PanicInHost { reply }).map_err(|gone| gone.to_string())?;
        answer.recv_timeout(THREAD_GRACE).map_err(|error| format!("the runtime thread did not answer: {error}"))?
    }

    /// The `malloc_size` of the runtime of the call `call` (on a write thread: of the write runtime), for the
    /// measurement of `examples/call_load.rs`. `None` when the call has no runtime, or the thread does not answer in
    /// [`THREAD_GRACE`].
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn call_memory_for_tests(&self, call: u64) -> Option<i64> {
        let (reply, answer) = std::sync::mpsc::channel();
        self.message(Message::CallMemory { call, reply }).ok()?;
        answer.recv_timeout(THREAD_GRACE).ok().flatten()
    }

    /// A channel that disconnects when the thread returns; `None` after the first call.
    #[cfg(feature = "test-support")]
    pub fn ended_for_tests(&self) -> Option<Receiver<()>> {
        self.ended_for_tests.lock().ok().and_then(|mut ended| ended.take())
    }

    /// The gate `name` of `__test.block(name)`: the JS that calls it waits until the test sends on the result.
    #[cfg(feature = "test-support")]
    pub fn gate_for_tests(&self, name: &str) -> std::sync::mpsc::Sender<()> {
        let (open, gate) = std::sync::mpsc::channel();
        self.control.state().gates.insert(name.to_string(), gate);
        open
    }

    /// Sets or clears the flag `name` of `__test.flag(name)`.
    #[cfg(feature = "test-support")]
    pub fn set_flag_for_tests(&self, name: &str, on: bool) {
        let mut state = self.control.state();
        if on {
            state.flags.insert(name.to_string());
        } else {
            state.flags.remove(name);
        }
    }
}

impl Drop for RuntimeThread {
    fn drop(&mut self) {
        #[cfg(feature = "test-support")]
        if let Some(witness) = self.control.drop_witness.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = witness.send(std::thread::current().name().unwrap_or("").to_string());
        }
        // The flag stops JS that runs now, before the join.
        self.control.stop.store(true, Ordering::SeqCst);
        if let Some(mailbox) = self.mailbox.take() {
            // A thread that ended already has no receiver; the wait below then ends at once.
            let _ = mailbox.send(Message::Stop);
        }
        let Some(thread) = self.thread.take() else {
            return;
        };
        match self.ended.recv_timeout(THREAD_GRACE) {
            // The thread returned (or panicked): the join does not wait. A panic was already printed.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                let _ = thread.join();
            }
            Err(RecvTimeoutError::Timeout) => {
                self.thread = Some(thread);
                self.abandon("stop");
            }
        }
    }
}

/// The body of a runtime thread: the load, then the mailbox until `Stop`, the drop of the owner, or a panic.
fn serve(
    start: &Start,
    inbox: Receiver<Message>,
    loaded: &std::sync::mpsc::SyncSender<Result<Vec<RawRegistration>, LoadError>>,
    control: &Arc<Control>,
) {
    let tokio = match tokio::runtime::Builder::new_current_thread().build() {
        Ok(tokio) => tokio,
        Err(error) => {
            let _ = loaded.send(Err(LoadError::Thread(error.to_string())));
            return;
        }
    };
    let mut engine = match tokio.block_on(Engine::start(start, control.clone())) {
        Ok((engine, raw)) => {
            if loaded.send(Ok(raw)).is_err() {
                tokio.block_on(engine.stop());
                return;
            }
            engine
        }
        Err(error) => {
            let _ = loaded.send(Err(error));
            return;
        }
    };
    // The thread serves the messages in its mailbox before each start of a waiting call (G105), so that the answers of
    // the started calls do not wait behind the loads of the calls that begin after them. Two rules:
    // 1. `pending` goes down only when the thread has nothing to do, just before the blocking `recv`: it reads 0 only
    //    while the thread is parked (a serial pool reads 0 as a stall, `RuntimeThread::parked`). `taken` counts the
    //    messages taken since then.
    // 2. A drain takes at most the messages that were in the mailbox when it began (`budget`), then one start runs:
    //    a steady stream of answers cannot keep each waiting call from its start.
    let mut taken = 0usize;
    let mut budget = 0usize;
    let panicked = loop {
        let (message, refill) = if budget > 0 {
            budget -= 1;
            match inbox.try_recv() {
                Ok(message) => (message, false),
                // A closed mailbox is a `Stop` that never came: `taken` does not count it.
                Err(TryRecvError::Disconnected) => break false,
                Err(TryRecvError::Empty) => {
                    budget = 0;
                    continue;
                }
            }
        } else {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tokio.block_on(engine.start_next()))) {
                Ok(Next::Started) => {
                    budget = control.pending.borrow().saturating_sub(taken);
                    continue;
                }
                Ok(Next::Stop) => break false,
                Ok(Next::Idle) => {
                    control.pending.send_modify(|count| *count = count.saturating_sub(taken));
                    taken = 0;
                    // The owner always sends `Stop` before it drops the mailbox; a closed mailbox ends the thread as
                    // that `Stop` would, and `taken` does not count it.
                    match inbox.recv() {
                        Ok(message) => (message, true),
                        Err(_) => break false,
                    }
                }
                Err(_) => break true,
            }
        };
        let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tokio.block_on(engine.take(message))));
        taken = taken.saturating_add(1);
        match served {
            Ok(true) => {}
            Ok(false) => break false,
            Err(_) => break true,
        }
        // After a wait for the mailbox: the messages that came with this one are the next drain.
        if refill {
            budget = control.pending.borrow().saturating_sub(taken);
        }
    };
    control.pending.send_modify(|count| *count = count.saturating_sub(taken));
    if panicked {
        // The Rust state of the thread is not trusted after a panic: each started call ends, and the thread ends with its
        // runtimes, which it forgets (a drop after a panic can abort).
        engine.after_panic();
        drop(inbox);
        control.disconnect_all();
        std::mem::forget(engine);
        // A lease that ended before the panic (at its wall end) left a free slot that waits for this thread to settle.
        // The take of the slot then finds the thread gone, and the slot becomes dead.
        control.settle(Settle::LoadFailed);
        return;
    }
    tokio.block_on(engine.stop());
    drop(inbox);
    control.disconnect_all();
}

/// The budget of log text of a top-level call or of a load.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Budget {
    /// The bytes of log text so far.
    pub(crate) logged: usize,
    /// True when the budget is spent.
    pub(crate) spent: bool,
}

/// An open request: the resolve and reject functions of its promise, and what the engine needs to know of it.
pub(crate) struct Open {
    pub(crate) resolve: Persistent<Function<'static>>,
    pub(crate) reject: Persistent<Function<'static>>,
    /// True for a request of `native.requestBytes`: its promise resolves with `[text, buffer]`.
    pub(crate) pair: bool,
    /// True for a timer, and for the `cancel` of a request: it is no work in flight when the promise of the call settles
    /// (ruling 17; a `cancel` is answered at once, so a call that clears a timer and returns ends clean).
    quiet: bool,
}

/// The open requests of a runtime, by call and request.
type Requests = BTreeMap<(u64, u64), Open>;

/// What the native functions of `ferrobase:server` of one runtime share with the engine.
///
/// The native closures of the runtime hold this state, and it holds JS values of the runtime: the resolve and reject
/// functions of open requests, the promise of each call, the entry function of the calls, the getters of `DataView`
/// and the original `Object.getOwnPropertyDescriptor` (`descriptor`). These are a cycle that the GC of QuickJS cannot
/// see. The engine removes each of them before the drop of the context (`clear_values`), so the drop of the runtime
/// finds none.
///
/// This is the one owner of the JS values that Rust holds of a runtime across an end of a call or a drop: no other
/// value of the engine (a call, an action of a turn, a local of a frame) holds one then. (A load keeps its module
/// promises in its own frame, which returns before any drop.) So an end of a call at
/// any point (a limit at the start of a turn, a cut, the memory limit) leaves no value outside this state, and the
/// drop that follows finds none (G132).
pub(crate) struct State {
    /// True while the entry module loads: only then does a registration count.
    pub(crate) open: Cell<bool>,
    /// The registrations of the load, in the order of the calls.
    pub(crate) raw: RefCell<Vec<RawRegistration>>,
    /// The position of the first registration past `MAX_REGISTRATIONS`.
    pub(crate) too_many: RefCell<Option<String>>,
    /// The log budget of the call or the load that runs now.
    pub(crate) budget: Cell<Budget>,
    /// Promise rejections that nothing handles now: +1 for each one that QuickJS reports, -1 when it is handled later.
    pub(crate) unhandled: Cell<i64>,
    /// The reason of the last rejection that was not handled.
    pub(crate) rejection: RefCell<Option<String>>,
    /// True when a rejection that nothing handled was the out-of-memory error.
    pub(crate) out_of_memory: Cell<bool>,
    /// The heap of the runtime.
    heap: Arc<Heap>,
    /// The limits of the runtime, which the natives check (`budget_check`).
    interrupt: Arc<crate::engine::Interrupt>,
    /// The call whose JS runs now.
    pub(crate) call: Cell<Option<u64>>,
    /// The package of each registration of the load, by its index.
    pub(crate) packages: RefCell<Vec<PackageName>>,
    /// The package of the call whose JS runs now (the package of its registration), or of the module that loads: the
    /// package of a line of `console`, which is a global and has no package of its own (ruling 5 of plan 4a-2).
    pub(crate) call_package: RefCell<Option<PackageName>>,
    /// The id of the next request of the runtime.
    next_request: Cell<u64>,
    /// The open requests.
    requests: RefCell<Requests>,
    /// The promise of the function of each call that started on this runtime, by call.
    promises: RefCell<BTreeMap<u64, Persistent<Promise<'static>>>>,
    /// The parsed context of each call that waits for its first turn, by call: the changes of a `beforeCommit` hook
    /// (`Engine::parse_changes`).
    parsed: RefCell<BTreeMap<u64, Persistent<Value<'static>>>>,
    /// The entry function of the calls, which `ferrobase:server` gives at its load.
    entry: RefCell<Option<Persistent<Function<'static>>>>,
    /// The original getters of `DataView.prototype`, taken before any script ran (`set_natives`).
    views: RefCell<Option<crate::bytes::SavedGetters>>,
    /// The original `Object.getOwnPropertyDescriptor`, taken before any script ran (`set_natives`): `bytes_of_parts`
    /// reads each part through it, so no getter of the app runs.
    descriptor: RefCell<Option<Persistent<Function<'static>>>>,
    /// The clock of the call whose JS runs now (`CallStart::clock`), for `native.nowMs()`.
    pub(crate) clock: RefCell<Option<Arc<dyn ferrobase_data::Clock>>>,
    /// The `CallStart::date_clock` of the same call, for `Date` when the call has no `clock`.
    pub(crate) date_clock: RefCell<Option<Arc<dyn ferrobase_data::Clock>>>,
    /// The maker of the ids of `newId()`: they go up within the runtime.
    ids: RefCell<ferrobase_data::UlidMaker>,
    /// The `CryptoKey`s of `crypto.subtle`. The key bytes stay here; it is dropped with the runtime.
    keys: RefCell<crate::web_crypto::KeyTable>,
    /// The compressors of `CompressionStream`, each of one call: freed at its end, and with the runtime.
    compressors: RefCell<crate::compress::Compressors>,
    control: Arc<Control>,
    /// The settings of the packages (`config.get`): the pool's, one value for the pool's life.
    package_config: Arc<PackageConfig>,
    /// The seed source of the pool: one `Arc` for each runtime and each call runtime of a shared thread.
    seed: Option<Arc<SeedSource>>,
    /// The schema names of the pool (`schemaHas`, `isTableName`, `readHoldMaxMs`).
    schema_names: Arc<SchemaNames>,
    /// The public URL of the server (`publicUrl`, `isSameSite`, `isAllowedFrameOrigin`): the pool's, set one time.
    public_url: Option<Arc<url::Url>>,
    /// The imports that the resolver of the load refused (the structured source of `ImportRefused`).
    pub(crate) refusals: Arc<crate::resolver::Refusals>,
}

/// The seed source of a call and the package of the call, whose name is the stream (the built-in name `ferrobase` with no
/// package). It borrows the package, so a draw makes no `String`.
struct SeedCall<'a> {
    source: &'a Arc<SeedSource>,
    package: std::cell::Ref<'a, Option<PackageName>>,
}

impl SeedCall<'_> {
    fn stream(&self) -> &str {
        self.package.as_ref().map_or(ferrobase_data::BUILTIN_PACKAGE, PackageName::as_str)
    }
}

/// A text field of a registration record, read with a limit on its length before any copy to Rust.
enum Bounded {
    /// Not a text.
    Absent,
    /// A text within the limit.
    Text(String),
    /// A text longer than the limit; it is not copied.
    TooLong,
}

/// The text `value` when it has at most `limit` bytes of UTF-8. The length is read from the engine's own conversion
/// (in the memory of the runtime, under its limit) before a Rust string is made.
fn bounded(value: &Value<'_>, limit: usize) -> rquickjs::Result<Bounded> {
    let Some(text) = value.as_string() else {
        return Ok(Bounded::Absent);
    };
    let converted = text.clone().to_cstring().map_err(|error| with_cause(value.ctx(), error))?;
    let bytes = converted.as_bytes();
    if bytes.len() > limit {
        return Ok(Bounded::TooLong);
    }
    Ok(Bounded::Text(crate::error::wtf8_lossy(bytes)))
}

/// The first `limit` bytes of the text `value` at most (a cut character becomes U+FFFD), with no copy of the rest.
fn cut_text(value: &Value<'_>, limit: usize) -> rquickjs::Result<Option<String>> {
    let Some(text) = value.as_string() else {
        return Ok(None);
    };
    let converted = text.clone().to_cstring().map_err(|error| with_cause(value.ctx(), error))?;
    let bytes = converted.as_bytes();
    Ok(Some(crate::error::wtf8_lossy(&bytes[..bytes.len().min(limit)])))
}

/// The text `value` cut to at most `limit` bytes at a character border, with no copy of the rest, and true when it was
/// cut. `None` when `value` is not a text.
fn log_text(value: &Value<'_>, limit: usize) -> rquickjs::Result<Option<(String, bool)>> {
    let Some(text) = value.as_string() else {
        return Ok(None);
    };
    let converted = text.clone().to_cstring().map_err(|error| with_cause(value.ctx(), error))?;
    let bytes = converted.as_bytes();
    let cut = bytes.len() > limit;
    let head = &bytes[..bytes.len().min(limit)];
    let text = match std::str::from_utf8(head) {
        Ok(text) => text.to_string(),
        // The limit fell inside a character: the text ends before it.
        Err(error) if error.error_len().is_none() => crate::error::wtf8_lossy(&head[..error.valid_up_to()]),
        // A lone surrogate is one U+FFFD (review 6 of 3a, item 6).
        Err(_) => crate::error::wtf8_lossy(head),
    };
    Ok(Some((text, cut)))
}

/// The text of a field that must be a short text, or a native error.
fn field_text(record: &Object<'_>, name: &'static str) -> rquickjs::Result<String> {
    match bounded(&record.get::<_, Value>(name)?, MAX_FIELD_NAME_BYTES)? {
        Bounded::Text(text) => Ok(text),
        Bounded::Absent | Bounded::TooLong => Err(native_error("register", "a field of the registration record is not valid")),
    }
}

/// The longest text of the `kind` and `tooLong` fields of a registration record of `server_module.js`.
const MAX_FIELD_NAME_BYTES: usize = 16;

impl State {
    pub(crate) fn new(
        control: Arc<Control>,
        package_config: Arc<PackageConfig>,
        seed: Option<Arc<SeedSource>>,
        schema_names: Arc<SchemaNames>,
        public_url: Option<Arc<url::Url>>,
        heap: Arc<Heap>,
        interrupt: Arc<crate::engine::Interrupt>,
    ) -> State {
        State {
            heap,
            interrupt,
            open: Cell::new(false),
            raw: RefCell::default(),
            too_many: RefCell::default(),
            budget: Cell::default(),
            unhandled: Cell::new(0),
            rejection: RefCell::default(),
            out_of_memory: Cell::new(false),
            call: Cell::new(None),
            packages: RefCell::default(),
            call_package: RefCell::default(),
            next_request: Cell::new(0),
            requests: RefCell::default(),
            promises: RefCell::default(),
            parsed: RefCell::default(),
            entry: RefCell::default(),
            views: RefCell::default(),
            descriptor: RefCell::default(),
            clock: RefCell::default(),
            date_clock: RefCell::default(),
            ids: RefCell::default(),
            keys: RefCell::default(),
            compressors: RefCell::default(),
            control,
            package_config,
            seed,
            schema_names,
            public_url,
            refusals: Arc::default(),
        }
    }

    /// The check of the limits of the call from a native (G137). QuickJS polls its interrupt handler only once for each
    /// 10,000 polls, and a native polls rarely or never, so a native that grows with its input, and the `JSON` wrappers
    /// (`native.budget`), check here. A limit that fired stays fired: each later check throws at once. The throw
    /// ends the call, because QuickJS-ng marks each `InternalError` as uncatchable.
    ///
    /// # Errors
    ///
    /// An `InternalError` `interrupted` when a limit of the runtime is past.
    pub(crate) fn budget_check(&self, ctx: &Ctx<'_>) -> rquickjs::Result<()> {
        if self.interrupt.poll(true) {
            return Err(rquickjs::Exception::throw_internal(ctx, "interrupted"));
        }
        // A native is a safe point of the GC (G149): QuickJS can run its own GC at each new object, also inside a native,
        // and each JS value that Rust holds keeps its count.
        if self.heap.gc_due() {
            ctx.run_gc();
            self.heap.collected();
        }
        Ok(())
    }

    /// The result of `work`, a native that grows with its input, with a [`State::budget_check`] before and after it: a
    /// native past a limit throws, and never gives a part of its result.
    pub(crate) fn budgeted<T>(&self, ctx: &Ctx<'_>, work: impl FnOnce() -> rquickjs::Result<T>) -> rquickjs::Result<T> {
        self.budget_check(ctx)?;
        let result = work()?;
        self.budget_check(ctx)?;
        Ok(result)
    }

    /// The seed source and the stream of the call, when a call (not a module load) of a seeded pool runs. The stream
    /// is the package of the call, and the built-in name `ferrobase` when the call has none (ruling 3 of plan 4d). A load
    /// reads the system: the number of loads of a run is not fixed.
    fn seed_of_call(&self) -> Option<SeedCall<'_>> {
        if self.open.get() {
            return None;
        }
        Some(SeedCall { source: self.seed.as_ref()?, package: self.call_package.borrow() })
    }

    /// The native `randomBytes(count)`: `count` bytes, at most 65,536, from the seed stream or from the system.
    fn random_bytes<'js>(&self, ctx: Ctx<'js>, count: usize) -> rquickjs::Result<ArrayBuffer<'js>> {
        if count > 65536 {
            return Err(native_error("randomBytes", "more than 65536 bytes"));
        }
        let mut bytes = vec![0_u8; count];
        match self.seed_of_call() {
            Some(seed) => seed.source.fill(seed.stream(), &mut bytes),
            None => getrandom::fill(&mut bytes).map_err(|error| native_error("randomBytes", &error.to_string()))?,
        }
        ArrayBuffer::new(ctx, bytes)
    }

    /// The native `newId()`: a ULID of the time now; two ids of one runtime go up (spec 6.7).
    fn new_id(&self) -> rquickjs::Result<String> {
        if let Some(seed) = self.seed_of_call() {
            return Ok(seed.source.new_id(seed.stream()));
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX));
        let mut failed = None;
        let id = self.ids.borrow_mut().next(now_ms, |bytes| {
            if let Err(error) = getrandom::fill(bytes) {
                failed = Some(error);
            }
        });
        match failed {
            Some(error) => Err(native_error("newId", &format!("no random bytes: {error}"))),
            None => Ok(id),
        }
    }

    /// The native `configGet` of the package `package`.
    ///
    /// A key that the package does not declare throws an `Error` whose message starts `config_unknown_key:` (the JS half
    /// gives it its `code`). A declared key with no value is `undefined`.
    fn config_get<'js>(&self, ctx: &Ctx<'js>, package: &PackageName, key: &str) -> rquickjs::Result<Value<'js>> {
        use rquickjs::IntoJs;
        let thrown = |message: String| rquickjs::Exception::throw_message(ctx, &message);
        match self.package_config.get(package, key) {
            None => Err(thrown(format!("config_unknown_key: the package {} declares no setting {key}", package.as_str()))),
            Some(None | Some(serde_json::Value::Null)) => Ok(Value::new_undefined(ctx.clone())),
            Some(Some(serde_json::Value::String(text))) => text.as_str().into_js(ctx),
            Some(Some(serde_json::Value::Bool(flag))) => flag.into_js(ctx),
            Some(Some(serde_json::Value::Number(number))) => match (number.as_i64(), number.as_f64()) {
                (Some(whole), _) => whole.into_js(ctx),
                (None, Some(real)) => real.into_js(ctx),
                (None, None) => Err(thrown(format!("config_invalid_value: the setting {key} is a number that JS cannot hold"))),
            },
            Some(Some(serde_json::Value::Array(_) | serde_json::Value::Object(_))) => {
                Err(thrown(format!("config_invalid_value: the setting {key} is not a text, a number or a boolean")))
            }
        }
    }

    /// The native `register` of the package `package`: the index of the registration, -1 when the table is closed, -2 past
    /// `MAX_REGISTRATIONS`. The record is an object with no prototype that `server_module.js` makes, so each read is
    /// of an own data property. The package is the value of the closure of the native, never a field of the record.
    fn register(&self, record: &Object<'_>, package: &PackageName) -> rquickjs::Result<i64> {
        if !self.open.get() {
            return Ok(-1);
        }
        let position = cut_text(&record.get::<_, Value>("position")?, MAX_POSITION_BYTES)?.unwrap_or_else(|| "unknown".to_string());
        let position = escape_control(&position, MAX_POSITION_BYTES);
        if self.raw.borrow().len() >= MAX_REGISTRATIONS {
            self.too_many.borrow_mut().get_or_insert(position);
            return Ok(-2);
        }
        let kind = RegistrationKind::of_name(&field_text(record, "kind")?)
            .ok_or_else(|| native_error("register", "an unknown registration kind"))?;
        // The name of a field that `server_module.js` found too long and did not send.
        let mut too_long = match bounded(&record.get::<_, Value>("tooLong")?, MAX_FIELD_NAME_BYTES)? {
            Bounded::Text(name) => too_long_name(&name),
            Bounded::Absent | Bounded::TooLong => None,
        };
        let mut text = |name: &'static str, limit: usize| -> rquickjs::Result<Option<String>> {
            Ok(match bounded(&record.get::<_, Value>(name)?, limit)? {
                Bounded::Text(text) => Some(text),
                Bounded::Absent => None,
                Bounded::TooLong => {
                    too_long.get_or_insert(name);
                    None
                }
            })
        };
        let collection = text("collection", MAX_ADDRESS_BYTES)?;
        let operation = text("operation", MAX_OPERATION_BYTES)?;
        // The key of a data step, `<package>/<file stem>`, is longer than a job name.
        let job = text("job", if kind == RegistrationKind::MigrationStep { MAX_ADDRESS_BYTES } else { MAX_JOB_NAME_BYTES })?;
        // The name of a listener, `<package>.<name>`, can be longer than a job name.
        let name = text("name", if kind == RegistrationKind::Listener { MAX_ADDRESS_BYTES } else { MAX_JOB_NAME_BYTES })?;
        let spec = text("spec", MAX_CRON_SPEC_BYTES)?;
        let payload = text("payload", ferrobase_data::MAX_JOB_PAYLOAD)?;
        let method = text("method", MAX_FIELD_NAME_BYTES)?;
        // The name of `rpc.define` is in `path`; it has the longest limit of the two.
        let path = text("path", MAX_ROUTE_PATH_BYTES)?;
        let scope = text("scope", MAX_FIELD_NAME_BYTES)?;
        let attempts: Option<f64> = record.get::<_, Value>("attempts")?.as_number();
        let concurrency: Option<f64> = record.get::<_, Value>("concurrency")?.as_number();
        let public: Option<f64> = record.get::<_, Value>("public")?.as_number();
        let stream: Option<f64> = record.get::<_, Value>("stream")?.as_number();
        let function = record.get::<_, Value>("function")?.as_bool().unwrap_or(false);
        let mut raw = self.raw.borrow_mut();
        let index = i64::try_from(raw.len()).map_err(|_| native_error("register", "too many registrations"))?;
        raw.push(RawRegistration {
            package: package.clone(),
            kind,
            collection,
            operation,
            job,
            name,
            spec,
            payload,
            attempts,
            concurrency,
            method,
            path,
            public,
            stream,
            scope,
            function,
            position,
            too_long,
        });
        Ok(index)
    }

    /// The native `log`: one event with the target `ferrobase::server_code`, inside the log budget of the call. Each
    /// text is cut at a character border and stays as server code gave it: the text format of the binary quotes and
    /// escapes each field one time, so one call gives one line, and the JSON format keeps the text (review 6 of 3a,
    /// item 5). `flags` comes from `server_module.js`: 1 when it cut `extra`, 2 when JSON could not write it. An `extra`
    /// that either side cut gets the field `extra_cut = true`; one that JSON could not write gets `extra_invalid = true`.
    fn log(
        &self,
        level: &str,
        (context, message, extra): (&Value<'_>, &Value<'_>, &Value<'_>),
        flags: i32,
        package: Option<&PackageName>,
    ) -> rquickjs::Result<()> {
        // A package logs through its own native; `console` logs through the shared one, in the package of the call.
        let in_call = self.call_package.borrow().clone();
        let package = package.or(in_call.as_ref()).map(PackageName::as_str);
        let field = |value: &Value<'_>| -> rquickjs::Result<Option<(String, bool)>> { log_text(value, MAX_LOG_TEXT_BYTES) };
        let context = field(context)?.map_or_default(|(text, _)| text);
        let message = field(message)?.map_or_default(|(text, _)| text);
        let extra = field(extra)?;
        let extra_cut = (extra.as_ref().is_some_and(|(_, cut)| *cut) || flags & 1 != 0).then_some(true);
        let extra_invalid = (flags & 2 != 0).then_some(true);
        let extra = extra.map(|(text, _)| text);
        let size = context.len() + message.len() + extra.as_ref().map_or(0, String::len);
        let mut budget = self.budget.get();
        // After the budget is spent, each later log call of the call is dropped, also a short one that would fit.
        if budget.spent {
            return Ok(());
        }
        let logged = budget.logged.saturating_add(size);
        if logged > LOG_BUDGET_BYTES {
            if !budget.spent {
                budget.spent = true;
                self.budget.set(budget);
                tracing::warn!(
                    budget = LOG_BUDGET_BYTES,
                    "log_budget_spent: the server code logged more text than the budget of one call; later log calls of the call are dropped"
                );
            }
            return Ok(());
        }
        budget.logged = logged;
        self.budget.set(budget);
        let (context, message, extra) = (context.as_str(), message.as_str(), extra.as_deref());
        // The target is a fixed text, not the module path: `RUST_LOG=ferrobase::server_code=debug` sets the level of
        // server code alone.
        match level {
            "debug" => tracing::debug!(target: "ferrobase::server_code", context, message, extra, extra_cut, extra_invalid, package),
            "info" => tracing::info!(target: "ferrobase::server_code", context, message, extra, extra_cut, extra_invalid, package),
            "warn" => tracing::warn!(target: "ferrobase::server_code", context, message, extra, extra_cut, extra_invalid, package),
            "error" => tracing::error!(target: "ferrobase::server_code", context, message, extra, extra_cut, extra_invalid, package),
            _ => return Err(native_error("log", "an unknown log level")),
        }
        Ok(())
    }

    /// The promise rejection tracker: counts the rejections that nothing handles.
    fn track_rejection(&self, reason: Value<'_>, handled: bool) {
        if handled {
            self.unhandled.set(self.unhandled.get() - 1);
            return;
        }
        self.unhandled.set(self.unhandled.get() + 1);
        match Thrown::read(reason, false) {
            Thrown::OutOfMemory => self.out_of_memory.set(true),
            Thrown::Message(message) => *self.rejection.borrow_mut() = Some(cut(message, crate::error::MAX_THROWN_BYTES)),
        }
    }

    /// Sets the counts of the rejection tracker back, for a new load or a new top-level call.
    pub(crate) fn reset_rejections(&self) {
        self.unhandled.set(0);
        *self.rejection.borrow_mut() = None;
        self.out_of_memory.set(false);
    }

    /// True when, since the last reset, the out-of-memory error rejected a promise that had no handler at that moment
    /// (a promise reaction at the limit). A later adoption of the promise does not clear it: the limit was reached in
    /// work of the call that did not catch it. A call that catches the `null` form itself (a `try`/`catch`, or a
    /// handler that it attached before the rejection) does not set it.
    pub(crate) fn out_of_memory_unhandled(&self) -> bool {
        self.out_of_memory.get()
    }

    /// The id of a new request of the call that runs now, and the call; an error when no call runs.
    fn new_request(&self, function: &'static str) -> rquickjs::Result<(u64, u64)> {
        let call = self.call.get().ok_or_else(|| native_error(function, "no call runs"))?;
        let request = self.next_request.get();
        self.next_request.set(request + 1);
        Ok((call, request))
    }

    /// The native `request(text)`: a promise that the answer of the caller resolves. The request goes to the caller at
    /// the end of the turn, and only while its call lives: a request of a call that ended in the same turn (a promise
    /// that the call did not await) is never served (spec 7.3).
    fn request<'js>(&self, ctx: &Ctx<'js>, text: String, asker: Asker) -> rquickjs::Result<Promise<'js>> {
        let kind = self.check_request("request", &text, &asker)?;
        self.send_request(ctx, "request", (text, None, kind), (false, asker, false))
    }

    /// The native `requestBytes(text, view)`: as `request`, with the bytes of `view` (an `ArrayBuffer`, a typed array or
    /// a `DataView`; `undefined` for none) attached, or of each view of an array of views, in order, as one buffer
    /// (`bytes_of_parts`, ruling C9). They are copied out of JS here, and count against the memory limit of the call.
    /// The promise resolves with `[text, buffer]`: the buffer is an `ArrayBuffer`, or `null` when the answer has no
    /// bytes.
    fn request_bytes<'js>(&self, ctx: &Ctx<'js>, text: String, view: Value<'js>, asker: Asker) -> rquickjs::Result<Promise<'js>> {
        let kind = self.check_request("requestBytes", &text, &asker)?;
        // The copy grows with the bytes.
        self.budget_check(ctx)?;
        let (bytes, fit) = match self.bytes_of_parts(ctx, text.len(), &view)? {
            Parts::Copied(bytes) => (Some(::bytes::Bytes::from(bytes)), true),
            Parts::TooLarge(limit) => return parts_too_large(ctx, kind, limit),
            Parts::NotAList => (self.bytes_of("requestBytes", ctx, &view)?.map(::bytes::Bytes::from), false),
        };
        self.budget_check(ctx)?;
        self.send_request(ctx, "requestBytes", (text, bytes, kind), (true, asker, fit))
    }

    /// The bytes of the views of `list`, in order, in one buffer, when `list` is a real `Array` (not a `Proxy`) of at
    /// most `MAX_PARTS` views; `NotAList` for any other value. Each element is read as an own data property through the
    /// original `Object.getOwnPropertyDescriptor` (`descriptor`), and each length from the engine (`js_bytes_len`), so
    /// no code of the app runs: a hole, a getter and an element that is not a view are refused. The sum of the lengths
    /// (with the text of `text_len` bytes) is checked against the free bytes of the call before any allocation
    /// (`TooLarge`): views can share one `ArrayBuffer`, so their sum can be far past the JS heap. Then each part is copied
    /// through `js_bytes_to_vec` and appended (Rust holds one part twice for a moment; no new `unsafe`).
    fn bytes_of_parts<'js>(&self, ctx: &Ctx<'js>, text_len: usize, list: &Value<'js>) -> rquickjs::Result<Parts> {
        if list.is_proxy() || !list.is_array() {
            return Ok(Parts::NotAList);
        }
        let Some(array) = list.as_object().and_then(|object| object.clone().into_array()) else { return Ok(Parts::NotAList) };
        let not_bytes = || native_error("requestBytes", "the buffer is not an ArrayBuffer, a typed array or a DataView, or it is detached");
        let count = array.len();
        if count > MAX_PARTS {
            return Err(native_error("requestBytes", "a list of buffers has at most 64 parts"));
        }
        let views = self.views.borrow().as_ref().and_then(|saved| saved.restore(ctx)).ok_or_else(not_bytes)?;
        let describe = self.descriptor.borrow().clone().and_then(|saved| saved.restore(ctx).ok()).ok_or_else(not_bytes)?;
        let mut parts = Vec::with_capacity(count);
        let mut sum = 0_usize;
        for index in 0..count {
            let part = own_data_element(&describe, &array, index)?;
            let length = crate::bytes::js_bytes_len(&part, &views).ok_or_else(not_bytes)?;
            sum = sum.checked_add(length).ok_or_else(not_bytes)?;
            parts.push(part);
        }
        let call = self.call.get().ok_or_else(|| native_error("requestBytes", "no call runs"))?;
        let (free, limit) = self.control.free_bytes(call);
        if sum.saturating_add(text_len) > free {
            return Ok(Parts::TooLarge(limit));
        }
        let mut bytes = Vec::with_capacity(sum);
        for part in &parts {
            bytes.extend_from_slice(&crate::js_bytes_to_vec(part, &views).ok_or_else(not_bytes)?);
        }
        if bytes.len() != sum {
            return Err(not_bytes());
        }
        Ok(Parts::Copied(bytes))
    }

    /// A copy of the bytes of `view` (an `ArrayBuffer`, a typed array or a `DataView`); `None` for `undefined` or `null`.
    fn bytes_of<'js>(&self, function: &'static str, ctx: &Ctx<'js>, view: &Value<'js>) -> rquickjs::Result<Option<Vec<u8>>> {
        if view.is_undefined() || view.is_null() {
            return Ok(None);
        }
        let not_bytes = || native_error(function, "the buffer is not an ArrayBuffer, a typed array or a DataView, or it is detached");
        let views = self.views.borrow().as_ref().and_then(|saved| saved.restore(ctx)).ok_or_else(not_bytes)?;
        crate::js_bytes_to_vec(view, &views).map(Some).ok_or_else(not_bytes)
    }

    /// The native `subtle(op, json, view, slot, generation)`: one operation of `crypto.subtle` (`web_crypto.rs`). It gives
    /// `[text, buffer]`: the JSON text of the outcome (`"ok": false` with `error` and `message` for a failure) and an
    /// `ArrayBuffer` of the result bytes, or `null`. It is synchronous: each operation is bounded by its input. It checks
    /// the budget before and after, and a digest or an HMAC also at each MiB.
    fn subtle<'js>(
        &self,
        ctx: &Ctx<'js>,
        op: &str,
        json: String,
        view: &Value<'js>,
        id: (Option<u32>, Option<u32>),
    ) -> rquickjs::Result<rquickjs::Array<'js>> {
        self.budget_check(ctx)?;
        // The buffer and the request text can hold a key: they are overwritten when this call of the native ends.
        let data = zeroize::Zeroizing::new(self.bytes_of("subtle", ctx, view)?.unwrap_or_default());
        let json = zeroize::Zeroizing::new(json);
        let request = crate::web_crypto::Request::parse(&json)
            .map_err(|error| native_error("subtle", &format!("the request is not JSON: {error}")))?;
        // The id of the key is two numbers, outside the JSON that a `toJSON` of the app could rewrite.
        let id = id.0.zip(id.1).and_then(|(slot, generation)| Some((usize::try_from(slot).ok()?, generation)));
        let mut check = || self.interrupt.poll(true);
        let outcome = crate::web_crypto::run(&mut self.keys.borrow_mut(), op, &request, id, &data, &mut check);
        // A limit that fired in the operation, or past its end: no result.
        self.budget_check(ctx)?;
        let (text, bytes) = match outcome {
            Ok(reply) => (reply.json.to_string(), reply.bytes),
            Err(failure) => (crate::web_crypto::failure_json(&failure).to_string(), None),
        };
        let pair = rquickjs::Array::new(ctx.clone())?;
        pair.prop(0, rquickjs::object::Property::from(text))?;
        let buffer = match bytes {
            Some(bytes) => ArrayBuffer::new_copy(ctx.clone(), bytes)?.into_value(),
            None => Value::new_null(ctx.clone()),
        };
        pair.prop(1, rquickjs::object::Property::from(buffer))?;
        Ok(pair)
    }

    /// The native `compress(target, view, finish)` of `CompressionStream` (`compress.rs`). A format as `target` opens a
    /// compressor and gives its handle. A handle with a view gives the output of that piece as an `ArrayBuffer`; a
    /// handle with no view frees the compressor. A refusal is the word of `Refusal::code` (or `load`, `memory`) as a
    /// text. It is synchronous: a piece is at most `CHUNK_BYTES`.
    fn compress<'js>(&self, ctx: &Ctx<'js>, target: &Value<'js>, view: &Value<'js>, finish: &Value<'js>) -> rquickjs::Result<Value<'js>> {
        let refuse =
            |code: &'static str| -> rquickjs::Result<Value<'js>> { Ok(rquickjs::String::from_str(ctx.clone(), code)?.into_value()) };
        let Some(call) = self.call.get().filter(|_| !self.open.get()) else {
            return refuse("load");
        };
        let counts = &self.control.counts.compressors;
        if let Some(format) = target.as_string() {
            let format = format.to_string()?;
            let opened = self.compressors.borrow_mut().open(call, &format, counts);
            let handle = match opened {
                Ok(handle) => handle,
                Err(refusal) => return refuse(refusal.code()),
            };
            // The state of zlib is outside the memory of JS: it counts in the bytes that Rust holds for the call.
            if !self.control.queue_answer(call, crate::compress::COMPRESSOR_BYTES) {
                self.compressors.borrow_mut().release(call, handle);
                return refuse("memory");
            }
            // A runtime does not open 2^31 compressors in its life.
            return i32::try_from(handle).map_or_else(|_| refuse("limit"), |handle| Ok(Value::new_int(ctx.clone(), handle)));
        }
        let Some(handle) = target.as_int().and_then(|handle| u32::try_from(handle).ok()) else {
            return refuse("handle");
        };
        let input = self.bytes_of("compress", ctx, view)?;
        let (output, freed) = {
            let mut compressors = self.compressors.borrow_mut();
            let before = compressors.len();
            let output = match input {
                Some(input) => compressors.push(call, handle, &input, finish.as_bool() == Some(true)).map(Some),
                None => {
                    compressors.release(call, handle);
                    Ok(None)
                }
            };
            (output, before - compressors.len())
        };
        if freed > 0 {
            self.control.took_answer(call, crate::compress::COMPRESSOR_BYTES);
        }
        match output {
            // A copy, as in `answer_pair`: a buffer that Rust holds is not in the memory limit of the call, and it keeps
            // the room that the output had. The copy counts, and Rust frees its own here.
            Ok(Some(output)) => Ok(ArrayBuffer::new_copy(ctx.clone(), &output)?.into_value()),
            Ok(None) => Ok(Value::new_undefined(ctx.clone())),
            Err(refusal) => refuse(refusal.code()),
        }
    }

    /// The checks of a request before any work: no primitive while the entry module loads, and no request of a primitive
    /// of a package through the natives of a global. Gives the side kind of `text`.
    fn check_request(&self, function: &'static str, text: &str, asker: &Asker) -> rquickjs::Result<Option<crate::side::SideKind>> {
        if self.open.get() {
            return Err(native_error(function, "a primitive does not work while the entry module loads"));
        }
        let kind = crate::side::side_kind(text);
        // The shared natives serve the globals (`fetch`, the timers, the body streams, the answer of a route). A request of a
        // primitive of a package (the database, `kv`, the tokens and codes, `jobs.enqueue`, `files`, `mail`, `push`) that
        // comes through them has no package, so Rust refuses it (ruling 2 of plan 4a-2): a package asks through its own natives.
        if *asker == Asker::Global && !kind.is_some_and(crate::side::SideKind::is_global) {
            return Err(native_error(function, "glue: a request of a primitive of a package came through the natives of a global"));
        }
        Ok(kind)
    }

    /// The body of `request` and `request_bytes`, after `check_request` gave `kind`, the side kind of `text`. With `fit`
    /// (a buffer of parts), a request that does not fit the free bytes of the call is refused (`parts_too_large`) and the
    /// call goes on.
    fn send_request<'js>(
        &self,
        ctx: &Ctx<'js>,
        function: &'static str,
        (text, bytes, kind): (String, Option<::bytes::Bytes>, Option<crate::side::SideKind>),
        (pair, asker, fit): (bool, Asker, bool),
    ) -> rquickjs::Result<Promise<'js>> {
        let (call, request) = self.new_request(function)?;
        let package = asker.package();
        // A cancel of a read statement (`read.cancel`) is answered at once, as a `cancel` is: it is no work in flight.
        let quiet = matches!(kind, Some(crate::side::SideKind::Timer | crate::side::SideKind::Cancel | crate::side::SideKind::ReadCancel));
        let counted = kind.is_some_and(crate::side::SideKind::takes_permit);
        // The text counts against the memory limit of the call while Rust holds it (final review of 3a, item 3). Over
        // the limit it is dropped here, and the call ends `OutOfMemory`.
        match self.control.queue_request(call, request, (text, bytes, package), fit) {
            Queued::Yes => {}
            Queued::Over => return Err(native_error(function, "the call is over its memory limit")),
            Queued::NoRoom(limit) => return parts_too_large(ctx, kind, limit),
        }
        let (promise, resolve, reject) = ctx.promise()?;
        let open = Open { resolve: Persistent::save(ctx, resolve), reject: Persistent::save(ctx, reject), pair, quiet };
        self.requests.borrow_mut().insert((call, request), open);
        // The cap of in-flight requests is the order of the JS calls, not the order in which the caller serves them. The
        // request is open, so the turn sends it and its permit is used or dropped with it.
        if counted {
            self.control.hold_permit(call, request);
        }
        Ok(promise)
    }

    /// True when the request `request` of the call `call` is open.
    pub(crate) fn has_request(&self, call: u64, request: u64) -> bool {
        self.requests.borrow().contains_key(&(call, request))
    }

    /// True when the call `call` has an open request: a call that awaits one is not `NeverEnds`.
    pub(crate) fn has_requests(&self, call: u64) -> bool {
        self.requests.borrow().range((call, 0)..=(call, u64::MAX)).next().is_some()
    }

    /// True when the call `call` has an open request that is work in flight: each but a timer and a `cancel` (ruling
    /// 17). A call that settles with one open ends `Floating`.
    pub(crate) fn has_work_in_flight(&self, call: u64) -> bool {
        self.requests.borrow().range((call, 0)..=(call, u64::MAX)).any(|(_, open)| !open.quiet)
    }

    /// Takes an open request.
    pub(crate) fn take_request(&self, call: u64, request: u64) -> Option<Open> {
        self.requests.borrow_mut().remove(&(call, request))
    }

    /// Drops the open requests of the call `call`: no JS that awaits them runs again. Its compressors go with them.
    pub(crate) fn drop_requests(&self, call: u64) {
        self.compressors.borrow_mut().end_call(call);
        let dropped: Vec<_> = {
            let mut requests = self.requests.borrow_mut();
            let keys: Vec<(u64, u64)> = requests.range((call, 0)..=(call, u64::MAX)).map(|(key, _)| *key).collect();
            keys.into_iter().filter_map(|key| requests.remove(&key)).collect()
        };
        drop(dropped);
    }

    /// Keeps `promise`, the promise of the function of the call `call`.
    pub(crate) fn set_promise(&self, call: u64, promise: Persistent<Promise<'static>>) {
        let old = self.promises.borrow_mut().insert(call, promise);
        drop(old);
    }

    /// The promise of the function of the call `call`, when its first turn started the function.
    pub(crate) fn promise(&self, call: u64) -> Option<Persistent<Promise<'static>>> {
        self.promises.borrow().get(&call).cloned()
    }

    /// Keeps `value`, the parsed context of the call `call`, for its first turn.
    pub(crate) fn set_parsed(&self, call: u64, value: Persistent<Value<'static>>) {
        let old = self.parsed.borrow_mut().insert(call, value);
        drop(old);
    }

    /// Takes the parsed context of the call `call`, when it has one.
    pub(crate) fn take_parsed(&self, call: u64) -> Option<Persistent<Value<'static>>> {
        self.parsed.borrow_mut().remove(&call)
    }

    /// Drops each JS value of the call `call`: its promise, its parsed context and its open requests. No JS that awaits
    /// them runs again.
    pub(crate) fn drop_call(&self, call: u64) {
        drop(self.take_parsed(call));
        let promise = self.promises.borrow_mut().remove(&call);
        drop(promise);
        self.drop_requests(call);
    }

    /// The entry function of the calls.
    pub(crate) fn entry(&self) -> Option<Persistent<Function<'static>>> {
        self.entry.borrow().clone()
    }

    /// Drops each JS value that this state holds: the open requests, the promises of the calls, the entry function, the
    /// getters of `DataView` and the saved `Object.getOwnPropertyDescriptor` (the rule of the drop, step 1).
    pub(crate) fn clear_values(&self) {
        let requests = std::mem::take(&mut *self.requests.borrow_mut());
        drop(requests);
        let promises = std::mem::take(&mut *self.promises.borrow_mut());
        drop(promises);
        let parsed = std::mem::take(&mut *self.parsed.borrow_mut());
        drop(parsed);
        let entry = self.entry.borrow_mut().take();
        drop(entry);
        let views = self.views.borrow_mut().take();
        drop(views);
        let descriptor = self.descriptor.borrow_mut().take();
        drop(descriptor);
    }
}

/// The static name of a field that `server_module.js` reports as too long.
fn too_long_name(name: &str) -> Option<&'static str> {
    match name {
        "collection" => Some("collection"),
        "operation" => Some("operation"),
        "job" => Some("job"),
        "name" => Some("name"),
        "spec" => Some("spec"),
        "payload" => Some("payload"),
        "path" => Some("path"),
        "scope" => Some("scope"),
        _ => None,
    }
}

/// Who made a request: the natives of a global (the shared ones: no package), the natives of one package (bound to it by
/// Rust), or a test native (a request that no check of a package applies to).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asker {
    Global,
    Package(PackageName),
    #[cfg(feature = "test-support")]
    Test,
}

impl Asker {
    /// The package of the requests of this asker; `None` for a global and for a test.
    fn package(self) -> Option<PackageName> {
        match self {
            Asker::Package(package) => Some(package),
            Asker::Global => None,
            #[cfg(feature = "test-support")]
            Asker::Test => None,
        }
    }
}

/// The most parts of one buffer of `requestBytes` (an array of views).
const MAX_PARTS: usize = 64;

/// The bytes of an array of views (`State::bytes_of_parts`).
enum Parts {
    /// The parts, copied in order into one buffer.
    Copied(Vec<u8>),
    /// The parts do not fit the free bytes of the call, whose limit this is: nothing was copied.
    TooLarge(usize),
    /// The value is not a real `Array`: it is read as one view.
    NotAList,
}

/// The element `index` of the real `Array` `array`, read as an own data property through the original
/// `Object.getOwnPropertyDescriptor` (`describe`): no getter and no trap of the app runs. A hole or a getter is refused.
fn own_data_element<'js>(describe: &Function<'js>, array: &rquickjs::Array<'js>, index: usize) -> rquickjs::Result<Value<'js>> {
    let refused = || native_error("requestBytes", "a list of buffers has a hole or a getter");
    let key = u32::try_from(index).map_err(|_| refused())?;
    let descriptor: Value<'js> = describe.call((array.clone(), key))?;
    let Some(descriptor) = descriptor.into_object() else { return Err(refused()) };
    // A data property has an own `value`; an accessor has `get` and `set` in its place.
    let value: Value<'js> = describe.call((descriptor.clone(), "value"))?;
    if value.is_undefined() {
        return Err(refused());
    }
    descriptor.get("value")
}

/// The refusal of a request whose buffer of parts does not fit the free bytes of the call (its limit `limit`). For
/// `mail.send` it is the answer of the catchable error `attachment_too_large` (ruling C16), so the call goes on and never
/// ends `OutOfMemory`; for another request it is the error of the native.
fn parts_too_large<'js>(ctx: &Ctx<'js>, kind: Option<crate::side::SideKind>, limit: usize) -> rquickjs::Result<Promise<'js>> {
    if kind != Some(crate::side::SideKind::MailSend) {
        return Err(native_error("requestBytes", "the parts of the buffer do not fit the memory of this call"));
    }
    let (promise, resolve, _reject) = ctx.promise()?;
    let pair = rquickjs::Array::new(ctx.clone())?;
    pair.prop(0, Property::from(crate::side::error_message("attachment_too_large", &too_large_message(limit))))?;
    pair.prop(1, Property::from(Value::new_null(ctx.clone())))?;
    resolve.call::<_, ()>((pair,))?;
    Ok(promise)
}

/// The message of `attachment_too_large` for a call whose limit is `limit` bytes. The MiB are rounded up, so the text
/// never names less memory than the call has.
fn too_large_message(limit: usize) -> String {
    format!(
        "the attachments of mail.send do not fit the memory of this call ({} MiB); send less, or raise routeMemoryMb for a route or rpc function",
        limit.div_ceil(1024 * 1024)
    )
}

pub(crate) fn native_error(function: &'static str, message: &str) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("ferrobase:server", function, message)
}

/// Sets the global `__ferrobaseNative`, which the module `ferrobase:server` takes and removes. `build_json` is the JSON text
/// of the build identity of the bundle (`buildJson`).
pub(crate) fn set_natives<'js>(ctx: &Ctx<'js>, state: &Rc<State>, build_json: &str) -> rquickjs::Result<()> {
    let natives = Object::new(ctx.clone())?;
    natives.set("buildJson", build_json)?;
    natives.set("publicUrl", state.public_url.as_ref().map(|url| url.as_str().to_string()))?;
    // `isSameSite` and `isAllowedFrameOrigin` run in Rust, so that server code and the header have one rule. Both are
    // pure: they work at load too.
    let public = state.public_url.clone();
    natives.set(
        "isSameSite",
        Function::new(ctx.clone(), move |origin: String| {
            public.as_deref().is_some_and(|public| {
                crate::pages::web_origin(&origin, &["http", "https"]).is_some_and(|origin| crate::pages::same_site(&origin, public))
            })
        })?,
    )?;
    let public = state.public_url.clone();
    natives.set(
        "isAllowedFrameOrigin",
        Function::new(ctx.clone(), move |origin: String| crate::pages::frame_origin_check(&origin, public.as_deref()).is_ok())?,
    )?;
    // No script of the app ran in `ctx` yet: `Object.getOwnPropertyDescriptor` is the original one.
    let describe: Function<'js> = ctx.globals().get::<_, Object>("Object")?.get("getOwnPropertyDescriptor")?;
    state.descriptor.borrow_mut().get_or_insert_with(|| Persistent::save(ctx, describe));
    // The original getters of `DataView.prototype`, which `ferrobase:server` gives before any script of the app runs:
    // `js_bytes_to_vec` reads a `DataView` only through these. (No JS runs here: a cut in this load must not fail it.)
    let views = state.clone();
    natives.set(
        "setViewGetters",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, buffer: Function<'js>, offset: Function<'js>, length: Function<'js>| {
            let getters = crate::bytes::DataViewGetters::new(buffer, offset, length);
            views.views.borrow_mut().get_or_insert_with(|| getters.save(&ctx));
        })?,
    )?;
    // `utf8Decode(view, fatal, ignoreBOM)` of `TextDecoder.decode` (`web_natives::utf8_decode`): the bytes of the view
    // are copied out of JS through the saved getters, as each read of a view.
    let decode = state.clone();
    natives.set(
        "utf8Decode",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, view: Value<'js>, fatal: bool, ignore_bom: bool| -> rquickjs::Result<Value<'js>> {
                decode.budgeted(&ctx, || {
                    let bytes = decode.bytes_of("utf8Decode", &ctx, &view)?.unwrap_or_default();
                    crate::web_natives::utf8_decode(ctx.clone(), &bytes, fatal, ignore_bom)
                })
            },
        )?,
    )?;
    // The shared `log` is the one of `console`; a package logs through its own native. There is no shared `register`.
    let log = state.clone();
    natives.set(
        "log",
        Function::new(
            ctx.clone(),
            move |Text(level): Text, context: Value<'_>, message: Value<'_>, extra: Value<'_>, flags: Value<'_>| {
                log.log(&level, (&context, &message, &extra), flags.as_int().unwrap_or(0), None)
            },
        )?,
    )?;
    let bytes = state.clone();
    natives.set("randomBytes", Function::new(ctx.clone(), move |ctx: Ctx<'js>, count: usize| bytes.random_bytes(ctx, count))?)?;
    // `Math.random()`: a number in [0, 1) from the seed stream, or -1 when there is no seed source (or a module loads);
    // `server_module.js` then calls the original `Math.random`.
    let random = state.clone();
    natives.set(
        "mathRandom",
        Function::new(ctx.clone(), move || -> f64 { random.seed_of_call().map_or(-1.0, |seed| seed.source.next_f64(seed.stream())) })?,
    )?;
    // The parse of the reply of a committed write (G121-(2)). Its rows may not fit in the call.
    let parsed = state.clone();
    natives.set("parseWritten", parse_written_native(ctx, state.heap.clone(), move |ctx: &Ctx<'_>| parsed.budget_check(ctx))?)?;
    // The check of the `JSON` wrappers of `server_module.js`.
    let budget = state.clone();
    natives.set("budget", Function::new(ctx.clone(), move |ctx: Ctx<'js>| budget.budget_check(&ctx))?)?;
    let ids = state.clone();
    natives.set("newId", Function::new(ctx.clone(), move || ids.new_id())?)?;
    // The ids of a job run (spec 11.4): the same in each run of the job.
    natives.set(
        "jobId",
        Function::new(ctx.clone(), |Text(job): Text, Text(label): Text| {
            ferrobase_data::job_ulid(&job, &label).ok_or_else(|| native_error("newId", "the id of the job run is not a ULID"))
        })?,
    )?;
    // The time of the timers: the clock of the call's database, so that a `TestClock` moves them. With no clock (a write
    // runtime, or a pool with no database) it is the time of the system, as `Date.now()` gives it; a read here cannot be
    // changed by server code, which can replace `Date.now`.
    let times = state.clone();
    natives.set(
        "nowMs",
        Function::new(ctx.clone(), move || -> i64 {
            if let Some(seed) = times.seed_of_call() {
                return ferrobase_data::Clock::now_ms(seed.source.clock().as_ref());
            }
            match times.clock.borrow().as_ref() {
                Some(clock) => clock.now_ms(),
                None => ferrobase_data::Clock::now_ms(&ferrobase_data::SystemClock),
            }
        })?,
    )?;
    // The time of `Date.now()` and of `new Date()` with no argument: the clock of the call when it drives `Date` (the
    // shifted clock of `test-server`), else the time of the system, as `Date` gives it without this function. A call
    // with no clock (a hook of a write runtime) reads its `date_clock` the same way.
    let dates = state.clone();
    natives.set(
        "dateNow",
        Function::new(ctx.clone(), move || -> i64 {
            if let Some(seed) = dates.seed_of_call() {
                return seed.source.clock().tick();
            }
            let (clock, date_clock) = (dates.clock.borrow(), dates.date_clock.borrow());
            match clock.as_ref().or(date_clock.as_ref()) {
                Some(clock) if clock.drives_date() => clock.now_ms(),
                _ => ferrobase_data::Clock::now_ms(&ferrobase_data::SystemClock),
            }
        })?,
    )?;
    let calls = state.clone();
    // A load of a call runtime runs inside its call (spec 7.2), but a primitive does not work while the entry module
    // loads: each runtime must get the same table, and a load must make no request.
    natives.set("inCall", Function::new(ctx.clone(), move || calls.call.get().is_some() && !calls.open.get())?)?;
    let requests = state.clone();
    natives.set(
        "request",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, Text(text): Text| -> rquickjs::Result<Promise<'js>> {
            requests.request(&ctx, text, Asker::Global)
        })?,
    )?;
    let with_bytes = state.clone();
    natives.set(
        "requestBytes",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, Text(text): Text, view: Value<'js>| -> rquickjs::Result<Promise<'js>> {
            with_bytes.request_bytes(&ctx, text, view, Asker::Global)
        })?,
    )?;
    let subtle = state.clone();
    natives.set(
        "subtle",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, Text(op): Text, Text(json): Text, view: Value<'js>, slot: Option<u32>, generation: Option<u32>| {
                subtle.subtle(&ctx, &op, json, &view, (slot, generation))
            },
        )?,
    )?;
    let compress = state.clone();
    natives.set(
        "compress",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, target: Value<'js>, view: Value<'js>, finish: Value<'js>| {
            compress.budgeted(&ctx, || compress.compress(&ctx, &target, &view, &finish))
        })?,
    )?;
    let entry = state.clone();
    natives.set(
        "setEntry",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, function: Function<'js>| {
            *entry.entry.borrow_mut() = Some(Persistent::save(&ctx, function));
        })?,
    )?;
    #[cfg(feature = "test-support")]
    natives.set("test", test_natives(ctx, state)?)?;
    crate::web_natives::set_web_natives(ctx, &natives, state)?;
    ctx.globals().set("__ferrobaseNative", natives)
}

/// The fields of a write reply that `parse_written` reads when the parse fails. serde skips `written` with `IgnoredAny`,
/// so no row is built.
#[derive(serde::Deserialize)]
struct WrittenHead {
    seq: Option<u64>,
    #[serde(default)]
    diverged: bool,
}

/// The native `parseWritten(text)` (`parse_written`). Its argument is a [`Text`]: a copy of the text that does not fit
/// ends the call `out_of_memory`.
fn parse_written_native<'js>(
    ctx: &Ctx<'js>,
    heap: Arc<Heap>,
    check: impl Fn(&Ctx<'_>) -> rquickjs::Result<()> + 'js,
) -> rquickjs::Result<Function<'js>> {
    Function::new(ctx.clone(), move |ctx: Ctx<'js>, Text(text): Text| {
        check(&ctx)?;
        let parsed = parse_written(&ctx, &heap, &text)?;
        check(&ctx)?;
        Ok::<_, rquickjs::Error>(parsed)
    })
}

/// `JSON.parse` of the reply text of a committed write (`{"seq":N,"written":[…]}`). QuickJS marks its out-of-memory
/// error as uncatchable, so a parse that runs out of memory would end the call. Here Rust takes that error from the
/// context; the mark goes with the error object, and the partial tree is freed. The answer is then
/// `{ notSent: true, seq, diverged, message }`, with no prototype and read-only fields: the write is stored, its rows are not
/// sent. Each other exception is thrown again as it was (facts test
/// `a_native_parse_that_runs_out_of_memory_can_be_taken_in_rust`; ruling R22).
///
/// This is the one refusal of an allocation that does not end the call (G125): no JS saw it, so Rust takes it back
/// from `heap`. A refusal from before the parse stays.
///
/// The native checks the budget before and after the parse (`parse_written_native`, G137). The write is committed
/// already, so a throw there ends the call at its limit and the write stays, as a fire of the handler there does.
fn parse_written<'js>(ctx: &Ctx<'js>, heap: &Heap, text: &str) -> rquickjs::Result<Value<'js>> {
    let refused_before = heap.refused();
    match ctx.json_parse(text) {
        Err(rquickjs::Error::Exception) => {
            let thrown = ctx.catch();
            if !matches!(Thrown::read(thrown.clone(), false), Thrown::OutOfMemory) {
                return Err(ctx.throw(thrown));
            }
            // Only a reply with a seq is of a committed write.
            let Some((seq, head)) = serde_json::from_str::<WrittenHead>(text).ok().and_then(|head| Some((head.seq?, head))) else {
                return Err(ctx.throw(thrown));
            };
            drop(thrown);
            if !refused_before {
                heap.take_back_refusal();
            }
            let not_sent = Object::new(ctx.clone())?;
            not_sent.set_prototype(None)?;
            not_sent.prop("notSent", Property::from(true))?;
            not_sent.prop("seq", Property::from(seq))?;
            not_sent.prop("diverged", Property::from(head.diverged))?;
            not_sent.prop("message", Property::from(crate::primitives::WRITTEN_NOT_SENT_MESSAGE))?;
            Ok(not_sent.into_value())
        }
        parsed => parsed,
    }
}

/// The natives of the package `package` (`register`, `request`, `requestBytes` and `log`), which Rust gives to the
/// function `stage` of `ferrobase:runtime`. Each closure holds the package, so the package of a registration or of a
/// request is a value of Rust, and no text of JS can name another one. The object has no prototype and each property is
/// defined (not assigned, not writable, not configurable), so no getter or setter that an earlier module put on
/// `Object.prototype` can see or replace a native.
pub(crate) fn set_package_natives<'js>(ctx: &Ctx<'js>, state: &Rc<State>, package: &PackageName) -> rquickjs::Result<Object<'js>> {
    let natives = Object::new(ctx.clone())?;
    natives.set_prototype(None)?;
    let registrations = state.clone();
    let owner = package.clone();
    natives
        .prop("register", Property::from(Function::new(ctx.clone(), move |record: Object<'_>| registrations.register(&record, &owner))?))?;
    let log = state.clone();
    let owner = package.clone();
    natives.prop(
        "log",
        Property::from(Function::new(
            ctx.clone(),
            move |Text(level): Text, context: Value<'_>, message: Value<'_>, extra: Value<'_>, flags: Value<'_>| {
                log.log(&level, (&context, &message, &extra), flags.as_int().unwrap_or(0), Some(&owner))
            },
        )?),
    )?;
    let requests = state.clone();
    let owner = package.clone();
    natives.prop(
        "request",
        Property::from(Function::new(ctx.clone(), move |ctx: Ctx<'js>, Text(text): Text| -> rquickjs::Result<Promise<'js>> {
            requests.request(&ctx, text, Asker::Package(owner.clone()))
        })?),
    )?;
    // True in a pool that runs seeds: its load loads the seed module of each package (G125, `registerSeed`).
    natives.prop("seeded", Property::from(state.seed.is_some()))?;
    // `config.get` (ruling 15): the settings are the pool's and do not change in the life of the runtime, so the read is sync.
    let settings = state.clone();
    let owner = package.clone();
    natives.prop(
        "configGet",
        Property::from(Function::new(ctx.clone(), move |ctx: Ctx<'js>, Text(key): Text| -> rquickjs::Result<Value<'js>> {
            settings.config_get(&ctx, &owner, &key)
        })?),
    )?;
    // The early checks of `ctx.db.read` (ruling 1 of plan user-sql-read): the names of the pool's schema and the peers of
    // this package. Sync, and only an early error: Rust checks each name and each peer again.
    let names = state.clone();
    let owner = package.clone();
    natives.prop(
        "schemaHas",
        Property::from(Function::new(ctx.clone(), move |Text(collection): Text, field: Option<Text>| -> &'static str {
            names.schema_names.has(&owner, &collection, field.as_ref().map(|Text(field)| field.as_str())).text()
        })?),
    )?;
    let names = state.clone();
    natives.prop("isTableName", Property::from(Function::new(ctx.clone(), move |Text(name): Text| names.schema_names.is_table(&name))?))?;
    natives.prop("readHoldMaxMs", Property::from(state.schema_names.hold_max_ms()))?;
    // `ctx.id(key)` of a seed (ruling 31): the package is the one that bound, so a seed cannot name the id of another's row.
    let owner = package.clone();
    natives.prop(
        "seedRowId",
        Property::from(Function::new(ctx.clone(), move |Text(env): Text, Text(key): Text| -> Option<String> {
            ferrobase_data::seed::seed_row_id(owner.as_str(), &env, &key)
        })?),
    )?;
    let with_bytes = state.clone();
    let owner = package.clone();
    natives.prop(
        "requestBytes",
        Property::from(Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, Text(text): Text, view: Value<'js>| -> rquickjs::Result<Promise<'js>> {
                with_bytes.request_bytes(&ctx, text, view, Asker::Package(owner.clone()))
            },
        )?),
    )?;
    Ok(natives)
}

/// The natives of `__test` (feature `test-support`).
#[cfg(feature = "test-support")]
fn test_natives<'js>(ctx: &Ctx<'js>, state: &Rc<State>) -> rquickjs::Result<Object<'js>> {
    let test = Object::new(ctx.clone())?;
    let mark = state.clone();
    test.set(
        "mark",
        Function::new(ctx.clone(), move |Text(text): Text| -> rquickjs::Result<()> {
            let (call, request) = mark.new_request("mark")?;
            mark.control.send(call, CallEvent::Request { request, text, bytes: None, package: None });
            Ok(())
        })?,
    )?;
    let block = state.clone();
    test.set(
        "block",
        Function::new(ctx.clone(), move |Text(name): Text| -> rquickjs::Result<()> {
            // A load has no call: its block sends no request (a test waits for the start of the reload instead).
            let request = match block.call.get() {
                Some(_) => Some(block.new_request("block")?),
                None => None,
            };
            let gate = block.control.take_gate(&name).ok_or_else(|| native_error("block", "no gate of this name"))?;
            if let Some((call, request)) = request {
                block.control.send(call, CallEvent::Request { request, text: format!("block:{name}"), bytes: None, package: None });
            }
            gate.recv().map_err(|_| native_error("block", "the gate was dropped"))
        })?,
    )?;
    // A raw request (a database request as it is, or `wait:<name>`) that no check of a package applies to. `payload` is
    // the bytes beside the request, as an `enqueue` has them.
    let raw = state.clone();
    test.set(
        "request",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, Text(text): Text, payload: rquickjs::function::Opt<Text>| -> rquickjs::Result<Promise<'js>> {
                let kind = raw.check_request("request", &text, &Asker::Test)?;
                let payload = payload.0.map(|Text(payload)| ::bytes::Bytes::from(payload));
                raw.send_request(&ctx, "request", (text, payload, kind), (false, Asker::Test, false))
            },
        )?,
    )?;
    let loads = state.clone();
    test.set("loads", Function::new(ctx.clone(), move || loads.control.loads.load(Ordering::SeqCst))?)?;
    let flags = state.clone();
    test.set("flag", Function::new(ctx.clone(), move |Text(name): Text| flags.control.flag(&name))?)?;
    test.set("panic", Function::new(ctx.clone(), || -> rquickjs::Result<()> { panic!("__test.panic() in a native function") })?)?;
    test.set(
        "leak",
        Function::new(ctx.clone(), |ctx: Ctx<'_>| -> rquickjs::Result<()> {
            let object = Object::new(ctx.clone())?;
            let saved = Persistent::save(&ctx, object);
            LEAKED.with(|leaked| leaked.borrow_mut().push(saved));
            Ok(())
        })?,
    )?;
    Ok(test)
}

/// The rejection tracker of a runtime.
pub(crate) fn rejection_tracker(state: &Rc<State>) -> rquickjs::runtime::RejectionTracker {
    let tracker = state.clone();
    Box::new(move |_ctx, _promise, reason, handled| tracker.track_rejection(reason, handled))
}

/// The load error of a thrown value of the server bundle.
pub(crate) fn load_error(thrown: Thrown, memory: usize, refusals: &crate::resolver::Refusals) -> LoadError {
    match thrown {
        Thrown::OutOfMemory => LoadError::MemoryLimit { bytes: memory },
        Thrown::Message(message) if refusals.hold(&message) => LoadError::ImportRefused(message),
        Thrown::Message(message) => LoadError::Bundle(message),
    }
}

/// The text of a value of `eval_for_tests`.
#[cfg(feature = "test-support")]
pub(crate) fn text_of(value: Value<'_>) -> Result<String, String> {
    value.get::<rquickjs::Coerced<String>>().map(|text| text.0).map_err(|error| error.to_string())
}

#[cfg(feature = "test-support")]
pub(crate) fn thrown_text(thrown: Thrown) -> String {
    match thrown {
        Thrown::OutOfMemory => "out of memory".to_string(),
        Thrown::Message(message) => message,
    }
}

/// The deadline of the running script of `evaluate_pure`, `None` when no script runs.
pub(crate) type Deadline = Arc<Mutex<Option<Instant>>>;

/// A runtime with the memory limit of `evaluate_pure`, and an interrupt handler that stops a script
/// at the deadline and sets the flag, so that a timeout is told apart from a thrown error.
///
/// Its limit is the one of QuickJS, not of a `heap::Heap`, so a script of it can catch an out of memory (G125 does not
/// cover it). Such a script writes nothing: it only gives a value.
pub(crate) fn limited_runtime() -> Result<(Runtime, Deadline, Arc<AtomicBool>), LoadError> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    let deadline: Deadline = Arc::new(Mutex::new(None));
    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let deadline = deadline.clone();
        let interrupted = interrupted.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let past = deadline.lock().map_or(true, |d| d.is_some_and(|d| Instant::now() >= d));
            if past {
                interrupted.store(true, Ordering::SeqCst);
            }
            past
        })));
    }
    Ok((runtime, deadline, interrupted))
}

#[cfg(test)]
mod writer_hold_tests {
    use super::{Control, EngineCounts};

    /// G107, ruling R16: two holds of one call back to back (two transactions) are two holds, so that the thread lets one
    /// call start between them; the hold of a call that is not started is ignored.
    #[test]
    fn two_holds_of_one_call_have_two_serials() {
        let control = Control::new(0, EngineCounts::new());
        control.hold_writer(7, Default::default());
        let first = control.writer_hold(|call| call == 7);
        assert!(control.release_writer(7));
        control.hold_writer(7, Default::default());
        let second = control.writer_hold(|call| call == 7);
        assert!(first.is_some() && second.is_some() && first != second, "{first:?} {second:?}");
        assert_eq!(control.writer_hold(|call| call != 7), None, "the hold of a call that is not started is ignored");
    }
}

#[cfg(test)]
mod first_load_wait_tests {
    use std::time::{Duration, Instant};

    use super::{THREAD_GRACE, first_load_wait_end};

    /// Review item I2 of Task 6: a load whose limits start late (a slow thread start or glue) is waited for until its
    /// own backstop plus the grace, not the backstop counted from the spawn. Before the start of the limits the wait
    /// counts from the spawn.
    #[test]
    fn the_wait_for_a_first_load_ends_at_its_backstop_plus_the_grace() {
        let spawned = Instant::now();
        let limit = Duration::from_millis(500);
        let late = spawned + Duration::from_secs(3) + 2 * limit;
        assert_eq!(first_load_wait_end(spawned, limit, None), Some(spawned + 2 * limit + THREAD_GRACE));
        assert_eq!(first_load_wait_end(spawned, limit, Some(Some(late))), Some(late + THREAD_GRACE));
        assert_eq!(first_load_wait_end(spawned, limit, Some(None)), None);
        assert_eq!(first_load_wait_end(spawned, Duration::MAX, None), None);
    }
}

/// The conversion of a native's argument (G121 fix round 2): a failure has a name, never rquickjs's "unknown error".
#[cfg(test)]
mod native_argument_tests {
    use rquickjs::{Context, Runtime};

    use super::parse_written_native;
    use crate::call::CallEnd;
    use crate::error::call_end_of_error;
    use crate::heap::Heap;

    /// A runtime of 8 MiB whose global `parseWritten` is the native of the module.
    fn context() -> (Runtime, Context) {
        let runtime = Runtime::new().unwrap();
        runtime.set_memory_limit(8 * 1024 * 1024);
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            let native = parse_written_native(&ctx, Heap::new(), |_: &rquickjs::Ctx<'_>| Ok(())).unwrap();
            ctx.globals().set("parseWritten", native).unwrap();
        });
        (runtime, context)
    }

    /// A text of 2 Mi characters `€` is a wide JS string of 4 MiB, and its UTF-8 copy for the native is 6 MiB: the copy
    /// does not fit. The call ends `out_of_memory`, as each other memory end does.
    #[test]
    fn a_native_string_argument_that_does_not_fit_ends_the_call_out_of_memory() {
        let (_runtime, context) = context();
        let end = context.with(|ctx| {
            let source = "const text = '€'.repeat(2 * 1024 * 1024); try { parseWritten(text) } catch (e) { 'caught ' + e }";
            match ctx.eval::<rquickjs::Value, _>(source) {
                Ok(value) => panic!("the call went on: {value:?}"),
                Err(error) => call_end_of_error(&ctx, error),
            }
        });
        assert_eq!(end, CallEnd::OutOfMemory);
    }

    /// An argument of the wrong type is a `TypeError` that JS catches and that names the types.
    #[test]
    fn a_native_argument_of_the_wrong_type_is_a_type_error() {
        let (_runtime, context) = context();
        let caught: String = context.with(|ctx| ctx.eval("try { parseWritten(42) } catch (e) { e.name + ': ' + e.message }").unwrap());
        assert!(caught.starts_with("TypeError: "), "{caught}");
        assert!(caught.contains("string"), "{caught}");
    }
}

#[cfg(test)]
mod too_large_message_tests {
    use super::too_large_message;

    /// The MiB of the `attachment_too_large` message are rounded up: a limit one byte over 16 MiB is never "16 MiB".
    #[test]
    fn the_memory_of_the_message_is_rounded_up() {
        let mib = 1024 * 1024;
        assert!(too_large_message(16 * mib).contains("(16 MiB)"));
        assert!(too_large_message(16 * mib + 1).contains("(17 MiB)"), "{}", too_large_message(16 * mib + 1));
        assert!(too_large_message(1).contains("(1 MiB)"));
    }
}
