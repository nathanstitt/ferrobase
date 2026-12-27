//! The calls of a runtime thread, their runtimes, the resume rule and the drop of a runtime
//! (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1 to 7.4; facts file, sections 12 and 13).
//!
//! One call runs at a time on a thread. A write thread has one runtime that serves each call; a shared thread gives
//! each call a runtime of its own, with its own heap, memory limit, job queue and interrupt handler. A primitive of a
//! call is a promise whose resolve and reject functions the engine holds; the thread runs the JS of a call only in a
//! turn: the start of the call, or the answer to one of its requests. A turn runs the job queue of the runtime to its
//! end.
//!
//! The drop of a runtime that still has a JS value held by Rust aborts the process (`quickjs.c`, `JS_FreeRuntime`).
//! So each runtime of the engine is dropped through [`release`], which reads the object count of the runtime first and
//! keeps the runtime aside, never dropped, when a value is left. A runtime is never dropped in another way: its fields
//! are `ManuallyDrop`, so a `Unit` that is dropped by an unwind or forgotten leaks its runtime.
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ferrobase_data::{HookKind, HookTimer, PackageName, SystemTimer};
use rquickjs::object::Property;
use rquickjs::{
    Array, ArrayBuffer, AsyncContext, AsyncRuntime, Ctx, Function, Module, Object, Persistent, Promise, Value, promise::PromiseState,
};

use crate::bundle::{RUNTIME_MODULE, instance_of};
use crate::call::{Begun, CallEnd, CallEvent, CallTarget, RuntimeKind, TimeoutOf, end_after};
use crate::error::{Thrown, call_end_of, call_end_of_error, describe};
use crate::heap::{CountingAllocator, Heap};
use crate::resolver::ImportTable;
use crate::runtime::{
    Budget, Control, JS_STACK_BYTES, Message, Open, Settle, Start, State, load_error, note_kept, rejection_tracker, set_natives,
    set_package_natives,
};
use crate::seed_clock::{SEED_CLOCK_MODULE, SEED_CLOCK_TEXT};
use crate::table::MAX_REGISTRATIONS;
use crate::web::INSTANCE_MODULE;
use crate::{Bundle, BundlePackage, LoadError, RawRegistration, RegistrationKind, TraceContext};

/// The call id that `RuntimeThread::running` gives while a write runtime that is made again loads the bundle. The pool
/// gives its calls ids from 1.
pub(crate) const LOAD_CALL: u64 = 0;

/// The wall backstop of a load, in load limits (ruling 14 of the plan of hook limits that count CPU time): the load
/// limit counts the CPU time of the runtime thread, and a load that waits off the CPU ends at this many limits of wall
/// time. It counts from the same point as the CPU limit, the start of the entry module of the first package.
const LOAD_BACKSTOP_LIMITS: u32 = 2;

/// The wall backstop of a turn on a shared thread, in turn limits (ruling 17 of g88): the turn limit counts the CPU time
/// of the turn, and a turn that waits off the CPU ends at this many limits of wall time from its start.
const TURN_BACKSTOP_LIMITS: u32 = 3;

/// The wall backstop of a load under `limit`: `None` when it is too large for a `Duration` (a backstop that never
/// comes; the CPU limit stays). Public for the tests whose watchdog must outlast the wait of the host for a load.
#[must_use]
pub fn load_backstop(limit: Duration) -> Option<Duration> {
    limit.checked_mul(LOAD_BACKSTOP_LIMITS)
}

/// The CPU time of the calling thread: on the real thread CPU clock for ends on the real clock (`real_clock`: the load
/// at the start of a thread and of a recreation), else on the clock of `timer`.
fn thread_cpu(real_clock: bool, timer: &dyn HookTimer) -> Option<Duration> {
    if real_clock { SystemTimer.thread_cpu() } else { timer.thread_cpu() }
}

/// The message of a load whose entry module waits for a promise that nothing can resolve (spec 7.2).
const NEVER_RESOLVES: &str = "the entry module awaits a promise that nothing resolves";

/// What stopped the JS of a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fired {
    /// The deadline of the call (on a write runtime: of the call or of a parent).
    Call,
    /// The CPU budget of the outermost call of the chain of the call.
    Cpu,
    /// The turn limit of a shared thread.
    Turn,
    /// The load limit.
    Load,
    /// The owner cut the call.
    Cut,
    /// The answers of the call that wait in the mailbox went over its memory limit (the M5 ruling), or the heap of the
    /// runtime refused an allocation (G125).
    Memory,
    /// The owner is dropped.
    Stop,
}

/// The ends that the interrupt handler of one runtime reads.
#[derive(Default)]
struct Ends {
    call: Option<Instant>,
    turn: Option<Instant>,
    load: Option<Instant>,
    /// True when the ends are on the real clock (the load at the start of a thread and of a recreation, and
    /// `eval_for_tests`), and the CPU end is on the real thread CPU clock; else they are on the clock of the thread's
    /// `HookTimer`.
    real_clock: bool,
    /// What stopped the JS since the last `take_fired`. The handler stops each later poll too.
    fired: Option<Fired>,
    /// The end on the thread CPU clock, with the cheap check of the handler (ruling 8 of the plan of hook limits that
    /// count CPU time).
    cpu: Option<CpuEnd>,
}

/// An end on the thread CPU clock of the `HookTimer` of a runtime thread, read by the interrupt handler with a cheap
/// check: CPU time cannot pass wall time on one thread, so the end cannot be past while the wall time since the last
/// read of the CPU clock is less than the rest from that read to the end. The handler reads the CPU clock only when
/// that wall time reaches the rest; a short turn reads it only at its edges, which the engine does.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CpuEnd {
    /// The end, on the thread CPU clock of the timer (when `wall_counted`: the rest at `read_wall`).
    end: Duration,
    /// The thread CPU clock at the last read (when `wall_counted`: zero).
    read_cpu: Duration,
    /// The clock of the ends (the timer's, or the real clock with `Ends::real_clock`) at the last read.
    read_wall: Instant,
    /// True when the CPU clock could not be read at the arm: the end counts wall time from `read_wall` (fail closed).
    wall_counted: bool,
    /// What the end stops the JS with.
    fires: Fired,
}

impl CpuEnd {
    /// The end `rest` from now on the CPU clock: `read` is the thread CPU clock now (`None`: it could not be read, and
    /// the end counts wall time) and `now` the clock of the ends now.
    pub(crate) fn after(rest: Duration, read: Option<Duration>, now: Instant, fires: Fired) -> CpuEnd {
        match read {
            Some(read) => CpuEnd { end: read.saturating_add(rest), read_cpu: read, read_wall: now, wall_counted: false, fires },
            None => CpuEnd { end: rest, read_cpu: Duration::ZERO, read_wall: now, wall_counted: true, fires },
        }
    }

    /// True when the end is past at `now` on the clock of the ends. `read` reads the thread CPU clock; it is called only
    /// when the wall time since the last read reaches the rest. A read that is not past becomes the last read. A read
    /// that fails counts the wall time, which reached the rest (fail closed).
    fn past(&mut self, now: Instant, read: impl FnOnce() -> Option<Duration>) -> bool {
        let rest = self.end.saturating_sub(self.read_cpu);
        if now.saturating_duration_since(self.read_wall) < rest {
            return false;
        }
        if self.wall_counted {
            return true;
        }
        match read() {
            Some(cpu) if cpu < self.end => {
                self.read_cpu = cpu;
                self.read_wall = now;
                false
            }
            Some(_) | None => true,
        }
    }
}

/// The load limit of one load, from the start of the entry module of the first package (ruling 14 of the plan of hook
/// limits that count CPU time): `limit` of CPU time of the runtime thread, and the wall backstop of
/// [`load_backstop`] from the same point.
struct LoadMeter {
    limit: Duration,
    /// True for a load on the real clock: the CPU time is on the real thread CPU clock, not on the clock of the timer.
    real_clock: bool,
    /// The clock of the timer at the start: for the checks after an evaluation and a job drain, and for the end that
    /// `RuntimeThread::running` gives.
    wall: Instant,
    /// The clock of the ends of the interrupt handler at the start: the real clock with `real_clock`, else `wall`.
    ends_wall: Instant,
    /// The thread CPU clock at the start; `None` when it could not be read: the CPU limit then counts wall time (fail
    /// closed).
    cpu: Option<Duration>,
}

impl LoadMeter {
    fn start(limit: Duration, timer: &dyn HookTimer, real_clock: bool) -> LoadMeter {
        let wall = timer.now();
        let ends_wall = if real_clock { Instant::now() } else { wall };
        LoadMeter { limit, real_clock, wall, ends_wall, cpu: thread_cpu(real_clock, timer) }
    }

    /// The wall backstop on the clock of the timer; `None` when it does not fit an `Instant` (it never comes).
    fn backstop_end(&self) -> Option<Instant> {
        load_backstop(self.limit).and_then(|backstop| self.wall.checked_add(backstop))
    }

    /// The wall backstop on the clock of the ends.
    fn ends_backstop(&self) -> Option<Instant> {
        load_backstop(self.limit).and_then(|backstop| self.ends_wall.checked_add(backstop))
    }

    /// True when the load is past its CPU limit or its wall backstop now. A CPU clock that cannot be read counts wall
    /// time against the CPU limit (fail closed).
    fn past(&self, timer: &dyn HookTimer) -> bool {
        let wall = timer.now().saturating_duration_since(self.wall);
        if load_backstop(self.limit).is_some_and(|backstop| wall >= backstop) {
            return true;
        }
        match (self.cpu, thread_cpu(self.real_clock, timer)) {
            (Some(start), Some(now)) => now.saturating_sub(start) >= self.limit,
            _ => wall >= self.limit,
        }
    }
}

impl Ends {
    fn earliest(&self) -> Option<Instant> {
        [self.call, self.turn, self.load].into_iter().flatten().min()
    }

    /// The end that is past at `now`; the earliest when more than one is past, and the call's deadline on a tie.
    fn past(&self, now: Instant) -> Option<Fired> {
        let mut first: Option<(Instant, Fired)> = None;
        for (end, fired) in [(self.call, Fired::Call), (self.turn, Fired::Turn), (self.load, Fired::Load)] {
            if let Some(end) = end
                && end <= now
                && first.is_none_or(|(earliest, _)| end < earliest)
            {
                first = Some((end, fired));
            }
        }
        first.map(|(_, fired)| fired)
    }
}

/// What the checks of the limits of one runtime read. QuickJS polls it through its interrupt handler, and the natives
/// poll it themselves ([`State::budget_check`], G137). Both run on the runtime thread only.
pub(crate) struct Interrupt {
    ends: Arc<Mutex<Ends>>,
    heap: Arc<Heap>,
    control: Arc<Control>,
    timer: Arc<dyn HookTimer>,
}

impl Interrupt {
    /// True (stop) when [`interrupt`] says so. `from_native` says who asks, for the counts of the tests.
    pub(crate) fn poll(&self, from_native: bool) -> bool {
        #[cfg(feature = "test-support")]
        if from_native {
            self.control.note_native_budget_check();
        } else {
            self.control.note_interrupt_poll();
        }
        #[cfg(not(feature = "test-support"))]
        let _ = from_native;
        interrupt(&self.ends, &self.heap, &self.control, self.timer.as_ref())
    }
}

/// The limits of one runtime: true (stop) when its heap refused an allocation (G125), when the stop flag is set, when
/// the owner cut the call that runs, or when one end of the runtime is past. It reads only the heap and the ends of its
/// own runtime, and the CPU clock of its own thread, only through the cheap check of [`CpuEnd`].
fn interrupt(ends: &Mutex<Ends>, heap: &Heap, control: &Control, timer: &dyn HookTimer) -> bool {
    // Read before the lock of `ends`, so that the lock of the process flags is never taken inside it.
    #[cfg(feature = "test-support")]
    let time_off = crate::runtime::time_interrupts_off();
    let mut ends = ends.lock().unwrap_or_else(PoisonError::into_inner);
    if ends.fired.is_some() {
        return true;
    }
    // The halt comes first: a stop of the thread wins over a refusal of the same turn.
    if let Some(halt) = control.halt() {
        ends.fired = Some(halt);
        return true;
    }
    if heap.refused() {
        ends.fired = Some(Fired::Memory);
        return true;
    }
    if ends.earliest().is_none() && ends.cpu.is_none() {
        return false;
    }
    #[cfg(feature = "test-support")]
    if time_off {
        return false;
    }
    let real_clock = ends.real_clock;
    let now = if real_clock { Instant::now() } else { timer.now() };
    ends.fired = ends.past(now);
    if ends.fired.is_none()
        && let Some(cpu) = ends.cpu.as_mut()
    {
        let read = || {
            #[cfg(feature = "test-support")]
            control.note_interrupt_cpu_read();
            thread_cpu(real_clock, timer)
        };
        if cpu.past(now, read) {
            ends.fired = Some(cpu.fires);
        }
    }
    ends.fired.is_some()
}

/// The module promises of one step of a load: the runtime module, or the instance and the entry module of one package.
struct Loading {
    /// The name of the module that Rust declares (`ferrobase:runtime`, or the instance of a package).
    what: String,
    module: Persistent<Promise<'static>>,
    /// The entry module of the package; `None` for the runtime module.
    entry: Option<Persistent<Promise<'static>>>,
}

/// `error` of the load of `package`: it names the package, and keeps the code of `error`. A time limit and the memory
/// limit stay as they are (they are the limits of the whole runtime), and so does a fault of the glue (it is no fault of the
/// package).
fn in_package(package: &PackageName, error: LoadError) -> LoadError {
    match error {
        LoadError::Timeout(_) | LoadError::MemoryLimit { .. } | LoadError::Glue(_) => error,
        other => LoadError::Package { package: package.clone(), error: Box::new(other) },
    }
}

/// What a turn runs first. It holds no JS value: each JS value that Rust holds of a runtime is in the `State` of the
/// runtime (the rule of the drop, step 1), never in a frame of the engine. A turn can end its call before its JS runs
/// (a call past its end at the start of the turn); the end makes the write runtime again while the action is still in
/// that frame, and a JS value in it would keep the runtime aside (G132).
enum Action {
    /// Calls the function of the target with the input.
    Enter { target: CallTarget, input: String },
    /// Resolves the promise of the open request `request` of the call with its answer: the text, or for
    /// `native.requestBytes` (`pair` of the request) the array `[text, buffer]` with a new `ArrayBuffer` of `bytes`, or
    /// `null` for no bytes. The resolve function stays in the open requests of the `State` until the turn runs.
    Resolve { request: u64, text: String, bytes: Option<::bytes::Bytes> },
}

/// A `Persistent` is not `Send` (no `parallel` feature of `rquickjs`, workspace Cargo.toml), so this fails to compile
/// when an `Action` holds a JS value. With the `parallel` feature this guard checks nothing.
const _: () = holds_no_js_value::<Action>();

const fn holds_no_js_value<T: Send>() {}

/// The answer of `native.requestBytes`: the array `[text, buffer]`. The buffer is a copy that counts against the memory
/// limit of the runtime. `prop` defines the elements, so a setter that a script put on `Array.prototype` does not see
/// them.
fn answer_pair<'js>(ctx: &Ctx<'js>, text: String, bytes: Option<::bytes::Bytes>) -> rquickjs::Result<Array<'js>> {
    let pair = Array::new(ctx.clone())?;
    pair.prop(0, Property::from(text))?;
    let buffer = match bytes {
        Some(bytes) => ArrayBuffer::new_copy(ctx.clone(), bytes)?.into_value(),
        None => Value::new_null(ctx.clone()),
    };
    pair.prop(1, Property::from(buffer))?;
    Ok(pair)
}

/// What a turn did. It holds no JS value (as `Action`): the promise of a call that `Action::Enter` starts goes to the
/// `State` of the runtime.
struct Ran {
    /// The end of the call when the first step threw an error that JS cannot catch.
    failed: Option<CallEnd>,
    /// The first error of a job of the turn.
    job_error: Option<CallEnd>,
}

const _: () = holds_no_js_value::<Ran>();

/// The state of the promise of a call.
enum Judged {
    Pending,
    Settled(CallEnd),
}

/// One QuickJS runtime of the engine, with its one context.
pub(crate) struct Unit {
    runtime: ManuallyDrop<AsyncRuntime>,
    context: ManuallyDrop<AsyncContext>,
    state: Rc<State>,
    ends: Arc<Mutex<Ends>>,
    /// True when a job of this runtime failed: `rquickjs` then holds the exception, and the exception holds the
    /// context, so the object count of the runtime cannot tell a leftover (facts file, section 13.1, J10).
    job_failed: Cell<bool>,
    /// The call memory, in bytes: the memory limit is this much above the size of the runtime after its load, or after
    /// its last call.
    memory: usize,
    /// The memory limit of the load: the most loaded size of a runtime (G148).
    load_memory: usize,
    /// The count, the limit and the refusal of the heap of the runtime.
    heap: Arc<Heap>,
    /// The size that does not count against the growth cap: the size after the load, or after the last call that loaded
    /// a chunk.
    loaded: Cell<usize>,
    /// The size after the load. `loaded` never counts as more than one call memory above it.
    first_loaded: Cell<usize>,
    /// The chunks that the loader of this runtime declared, and that count at `loaded`.
    chunks: Arc<AtomicUsize>,
    chunks_at_loaded: Cell<usize>,
    /// True when the runtime can serve a second call. Only then the GC runs after its load.
    reusable: bool,
    /// The places of a shared thread that the runtime holds (`call::places_of` of `memory`); 1 for a write runtime.
    places: usize,
}

impl Unit {
    /// A new runtime of the call memory `memory`, with the memory limit of the load, the JS stack limit, its own interrupt handler and rejection
    /// tracker, and one `AsyncContext::full` (so it has `DOMException`: facts file, section 12, fact 1b). It holds
    /// `places` places of a shared thread.
    async fn create(memory: usize, places: usize, control: &Arc<Control>, start: &Start) -> Result<Unit, LoadError> {
        let timer = &start.timer;
        // The limit is in the allocator, not in QuickJS (`heap.rs`). It comes after the runtime itself: QuickJS does not
        // take a refusal while it makes one.
        let heap = Heap::new();
        let runtime = AsyncRuntime::new_with_alloc(CountingAllocator(heap.clone()))?;
        let load_memory = start.settings.loaded_memory_max_bytes;
        heap.set_limit(load_memory);
        runtime.set_max_stack_size(JS_STACK_BYTES).await;
        let ends = Arc::new(Mutex::new(Ends::default()));
        let interrupt = Arc::new(Interrupt { ends: ends.clone(), heap: heap.clone(), control: control.clone(), timer: timer.clone() });
        let handler = interrupt.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || handler.poll(false)))).await;
        let state = Rc::new(State::new(
            control.clone(),
            start.package_config.clone(),
            start.seed.clone(),
            start.schema_names.clone(),
            start.public_url.clone(),
            heap.clone(),
            interrupt,
        ));
        runtime.set_host_promise_rejection_tracker(Some(rejection_tracker(&state))).await;
        let context = AsyncContext::full(&runtime)
            .await
            .map_err(|error| if heap.refused() { LoadError::MemoryLimit { bytes: load_memory } } else { LoadError::from(error) })?;
        Ok(Unit {
            runtime: ManuallyDrop::new(runtime),
            context: ManuallyDrop::new(context),
            state,
            ends,
            job_failed: Cell::new(false),
            memory,
            load_memory,
            heap,
            loaded: Cell::new(0),
            first_loaded: Cell::new(0),
            chunks: Arc::new(AtomicUsize::new(0)),
            chunks_at_loaded: Cell::new(0),
            reusable: match start.kind {
                RuntimeKind::Write => true,
                RuntimeKind::Shared { idle_runtimes, .. } => idle_runtimes > 0,
            },
            places,
        })
    }

    /// Takes the size of the runtime now as its loaded size, and gives the next call its call memory above it (G125).
    /// With `collect`, the GC runs first.
    async fn measure_loaded(&self, collect: bool) {
        if collect {
            self.runtime.run_gc().await;
        }
        let used = self.heap.used();
        self.loaded.set(used);
        self.first_loaded.set(used);
        self.chunks_at_loaded.set(self.chunks.load(Ordering::SeqCst));
        self.heap.set_limit(used.saturating_add(self.memory));
    }

    /// At the end of a call, for a runtime that would serve another one (G125): true when the next call can have it. Its
    /// call memory is then above what the runtime holds now. False when the runtime keeps more than the growth cap (a
    /// quarter of the call memory) above its loaded size. The GC runs only above half of that cap, or after a call that
    /// loaded a chunk. A chunk is code, which the runtime keeps for good, so it moves the loaded size. The loaded size
    /// takes the data of that call with it, so it also retires the runtime when it is more than one call memory above the
    /// size after the load.
    async fn keep_after_call(&self) -> bool {
        if self.heap.refused() {
            return false;
        }
        let cap = self.memory / 4;
        let chunks = self.chunks.load(Ordering::SeqCst);
        let chunk_loaded = chunks != self.chunks_at_loaded.get();
        if chunk_loaded || self.heap.used() > self.loaded.get().saturating_add(cap / 2) {
            self.runtime.run_gc().await;
            // A refusal in the GC: the runtime is not used again.
            if self.heap.refused() {
                return false;
            }
        }
        let used = self.heap.used();
        if chunk_loaded {
            self.chunks_at_loaded.set(chunks);
            self.loaded.set(used);
        }
        let loaded = self.loaded.get();
        if used > loaded.saturating_add(cap) || loaded > self.first_loaded.get().saturating_add(self.memory) {
            tracing::warn!(
                used,
                loaded,
                cap,
                first_loaded = self.first_loaded.get(),
                "runtime_retired_memory: a runtime kept too much memory above its load and is not used again"
            );
            return false;
        }
        self.heap.set_limit(used.saturating_add(self.memory));
        true
    }

    fn ends(&self) -> MutexGuard<'_, Ends> {
        self.ends.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the ends of the next JS of this runtime.
    fn arm(&self, call: Option<Instant>, turn: Option<Instant>, load: Option<Instant>, real_clock: bool) {
        *self.ends() = Ends { call, turn, load, real_clock, fired: None, cpu: None };
    }

    /// Sets the end on the thread CPU clock of the next JS of this runtime, after `arm`.
    fn arm_cpu(&self, cpu: Option<CpuEnd>) {
        self.ends().cpu = cpu;
    }

    /// Sets the ends of the load limit of `meter`, after `arm`: the wall backstop and the CPU end. The other ends, and
    /// what stopped the JS in the glue, stay.
    fn arm_load(&self, meter: &LoadMeter) {
        let mut ends = self.ends();
        ends.load = meter.ends_backstop();
        ends.cpu = Some(CpuEnd::after(meter.limit, meter.cpu, meter.ends_wall, Fired::Load));
    }

    /// What stopped the JS since the last arm, and no end after it.
    fn take_fired(&self) -> Option<Fired> {
        std::mem::take(&mut *self.ends()).fired
    }

    fn fired(&self) -> bool {
        self.ends().fired.is_some()
    }

    /// Loads `code` in this runtime under `limit`: the module `ferrobase:server` and the entry module, then the jobs.
    /// With no `deadline` the ends are on the real clock (the start of a thread and a recreation); with one they are on
    /// the clock of `timer` (the load of a call runtime, inside the time of the call), and the deadline ends the load
    /// too. Gives the raw registration table.
    ///
    /// The limits start when the glue `ferrobase:runtime` settled, as the entry module of the first package starts
    /// (ruling 14 of the plan of hook limits that count CPU time): the CPU limit `limit` on the thread CPU clock, and
    /// the wall backstop ([`load_backstop`]). `armed` gets the meter of the limits then, for the ends that
    /// `RuntimeThread::running` and the host read. After the evaluation and after the job drain, a load past one of
    /// them fails (a long native call does not stop at the interrupt).
    async fn load(
        &self,
        bundle: &Bundle,
        imports: &Arc<ImportTable>,
        limit: Duration,
        timer: &dyn HookTimer,
        deadline: Option<Instant>,
        armed: impl FnOnce(&LoadMeter),
    ) -> Result<Vec<RawRegistration>, LoadError> {
        let real_clock = deadline.is_none();
        self.arm(deadline, None, None, real_clock);
        self.state.open.set(true);
        self.state.reset_rejections();
        let result = async {
            // The resolver and the loader come before the first module: QuickJS asks the resolver at each declare.
            self.state.refusals.clear();
            let (resolver, loader) = crate::resolver::for_table(imports, self.state.refusals.clone(), self.chunks.clone());
            self.runtime.set_loader(resolver, loader).await;
            let (loading, stage) = self.start_runtime(&bundle.build.to_json()).await?;
            let mut stage = Some(stage);
            self.settle(loading).await?;
            // A read of the test build only: a test clock that moves at each read moves in the glue here.
            #[cfg(feature = "test-support")]
            let _glue_settled = timer.now();
            let meter = LoadMeter::start(limit, timer, real_clock);
            self.arm_load(&meter);
            armed(&meter);
            // The packages load one after the other, in the order of the bundle (dependency order): the jobs of a package
            // run before the next package loads.
            for package in &bundle.packages {
                // A refusal of an earlier package must not make an error of this one a refusal.
                self.state.refusals.clear();
                let loading = self.start_package(bundle, package, &mut stage).await.map_err(|error| in_package(&package.package, error));
                // A native call does not stop at the interrupt; it can end after the deadline.
                if meter.past(timer) {
                    return Err(LoadError::Timeout(limit));
                }
                let settled = self.settle(loading?).await.map_err(|error| in_package(&package.package, error));
                if meter.past(timer) {
                    return Err(LoadError::Timeout(limit));
                }
                settled?;
            }
            Ok(())
        }
        .await;
        self.state.open.set(false);
        // Before each other end: a load that caught its refusal and went on is out of memory too (G125).
        if self.heap.refused() {
            return Err(LoadError::MemoryLimit { bytes: self.load_memory });
        }
        if self.fired() || matches!(result, Err(LoadError::Timeout(_))) {
            return Err(LoadError::Timeout(limit));
        }
        if let Some(position) = self.state.too_many.take() {
            return Err(LoadError::Registration {
                code: "registration",
                message: format!("the bundle makes more than {MAX_REGISTRATIONS} registrations"),
                position,
            });
        }
        result?;
        if self.state.entry().is_none() {
            return Err(LoadError::Glue("the module ferrobase:server gave no entry function".to_string()));
        }
        // The package of each registration, by its index: a call finds the package of its function here, for the lines of
        // `console`, which has no package of its own.
        *self.state.call_package.borrow_mut() = None;
        let raw = self.state.raw.take();
        *self.state.packages.borrow_mut() = raw.iter().map(|registration| registration.package.clone()).collect();
        self.measure_loaded(self.reusable).await;
        Ok(raw)
    }

    /// Sets the shared natives, declares `ferrobase:seed-clock`, and evaluates `ferrobase:runtime` (its synchronous part),
    /// which imports it. Gives the function `stage` of the module, read from its namespace: no code of a package can import
    /// the module, so only Rust holds it. `build_json` is the JSON text of the build identity of the bundle, which the module
    /// parses one time into the export `build` of each package.
    async fn start_runtime(&self, build_json: &str) -> Result<(Loading, Persistent<Function<'static>>), LoadError> {
        self.context
            .with(|ctx| -> Result<(Loading, Persistent<Function<'static>>), LoadError> {
                set_natives(&ctx, &self.state, build_json)?;
                // Declared, not evaluated: it is evaluated as the import of the runtime module, the one module that the
                // resolver lets import it. The loader never serves it.
                Module::declare(ctx.clone(), SEED_CLOCK_MODULE, SEED_CLOCK_TEXT).map_err(|error| LoadError::Glue(describe(&ctx, error)))?;
                let (declared, promise) = Module::declare(ctx.clone(), RUNTIME_MODULE, crate::web::runtime_module())
                    .and_then(Module::eval)
                    .map_err(|error| LoadError::Glue(describe(&ctx, error)))?;
                let stage = declared
                    .get::<_, Function>("stage")
                    .map_err(|error| LoadError::Glue(format!("ferrobase:runtime has no stage: {}", describe(&ctx, error))))?;
                let loading = Loading { what: RUNTIME_MODULE.to_string(), module: Persistent::save(&ctx, promise), entry: None };
                Ok((loading, Persistent::save(&ctx, stage)))
            })
            .await
    }

    /// Stages the natives of `package` in the private slot of `ferrobase:runtime` (its function `stage`, which only Rust
    /// holds), evaluates its instance of `ferrobase:server`, which takes them once, and evaluates its entry module (their
    /// synchronous parts). No other code of the package runs before the instance: the entry module is declared after it.
    /// A failure to stage is a fault of the glue, and its message names the cause.
    async fn start_package(
        &self,
        bundle: &Bundle,
        package: &BundlePackage,
        stage: &mut Option<Persistent<Function<'static>>>,
    ) -> Result<Loading, LoadError> {
        let memory = self.load_memory;
        let Some(entry) = bundle.modules.iter().find(|module| module.name == package.entry) else {
            return Err(LoadError::Glue(format!("the bundle has no module {}", package.entry)));
        };
        // A line of `console` while this package loads is of this package.
        *self.state.call_package.borrow_mut() = Some(package.package.clone());
        let instance = instance_of(&package.package);
        self.context
            .with(|ctx| -> Result<Loading, LoadError> {
                let Some(saved) = stage.take() else {
                    return Err(LoadError::Glue("the function stage of ferrobase:runtime is gone".to_string()));
                };
                let function = saved.restore(&ctx).map_err(|error| LoadError::Glue(describe(&ctx, error)))?;
                let staged = set_package_natives(&ctx, &self.state, &package.package)
                    .and_then(|natives| function.call::<_, ()>((natives,)))
                    .map_err(|error| {
                        LoadError::Glue(format!("the natives of {} were not staged: {}", package.package.as_str(), describe(&ctx, error)))
                    });
                *stage = Some(Persistent::save(&ctx, function));
                staged?;
                let (_, module) = Module::declare(ctx.clone(), instance.as_str(), INSTANCE_MODULE)
                    .and_then(Module::eval)
                    .map_err(|error| LoadError::Glue(describe(&ctx, error)))?;
                let module = Persistent::save(&ctx, module);
                let (_, entry) = Module::declare(ctx.clone(), entry.name.as_str(), entry.code.as_str())
                    .and_then(Module::eval)
                    .map_err(|error| load_error(Thrown::with_stack(&ctx, error), memory, &self.state.refusals))?;
                Ok(Loading { what: instance.clone(), module, entry: Some(Persistent::save(&ctx, entry)) })
            })
            .await
    }

    /// Runs the jobs until none is left, and reads the end of the modules of the step, then the rejections that nothing
    /// handled.
    async fn settle(&self, loading: Loading) -> Result<(), LoadError> {
        let idle = self.runtime.idle().await;
        if idle.is_err() {
            self.job_failed.set(true);
        }
        // A dropped job leaves a module pending with no job left, which reads as a module that never loads.
        self.take_dropped_job().await;
        let memory = self.load_memory;
        self.context
            .with(|ctx| -> Result<(), LoadError> {
                let module = loading.module.restore(&ctx)?;
                let entry = loading.entry.map(|entry| entry.restore(&ctx)).transpose()?;
                if let Err(job) = idle {
                    let thrown =
                        job.into_value(&ctx).map_or_else(|error| Thrown::Message(error.to_string()), |value| Thrown::read(value, true));
                    return Err(load_error(thrown, memory, &self.state.refusals));
                }
                // The memory limit was reached: the states of the modules below are its effects, not their own faults.
                if self.state.out_of_memory.get() {
                    return Err(LoadError::MemoryLimit { bytes: memory });
                }
                match module.state() {
                    PromiseState::Resolved => {}
                    PromiseState::Rejected | PromiseState::Pending => {
                        return Err(LoadError::Glue(format!("the module {} did not load", loading.what)));
                    }
                }
                if let Some(entry) = entry {
                    match entry.state() {
                        PromiseState::Resolved => {}
                        PromiseState::Pending => return Err(LoadError::Bundle(NEVER_RESOLVES.to_string())),
                        PromiseState::Rejected => {
                            return match entry.result::<Value>() {
                                Some(Err(error)) => Err(load_error(Thrown::with_stack(&ctx, error), memory, &self.state.refusals)),
                                _ => Err(LoadError::Bundle("the entry module was rejected with no reason".to_string())),
                            };
                        }
                    }
                }
                if self.state.unhandled.get() > 0 {
                    let reason = self.state.rejection.borrow().clone().unwrap_or_else(|| "no reason".to_string());
                    return Err(LoadError::Bundle(format!("a promise rejection was not handled during the load: {reason}")));
                }
                Ok(())
            })
            .await
    }

    /// Parses the context of a `beforeCommit` hook that `action` starts, and keeps the value for its first turn: its
    /// changes can be many, and their parse is no work of the hook (G115b). The wall end of the call and the memory
    /// limit of the runtime still hold it. Gives the end of the call when the parse fails.
    #[cfg_attr(not(feature = "test-support"), allow(unused_variables))]
    async fn parse_changes(
        &self,
        call: u64,
        action: &Action,
        (control, deadline): (&Control, Instant),
        timer: &dyn HookTimer,
    ) -> Option<CallEnd> {
        let Action::Enter { target: CallTarget::Hook { kind: HookKind::BeforeCommit, .. }, input } = action else {
            return None;
        };
        // A call past its wall end parses nothing: the check of its ends, which follows, ends it.
        if timer.now() >= deadline {
            return None;
        }
        // The watchdog sees the parse as work of the call.
        control.set_running(Some((call, deadline)));
        let failed = self
            .context
            .with(|ctx| match ctx.json_parse(input.as_str()) {
                Ok(value) => {
                    self.state.set_parsed(call, Persistent::save(&ctx, value));
                    None
                }
                Err(error) => Some(call_end_of_error(&ctx, error)),
            })
            .await;
        #[cfg(feature = "test-support")]
        timer.input_parsed();
        failed
    }

    /// Runs `action`, then the job queue until it is empty or the interrupt fired. `idle()` returns at the first job
    /// that throws and leaves the later jobs (facts file, section 13.1, J9), so it is called again; the first job
    /// error is kept. After an interrupt no more JS runs: a job of the queue could run thousands of steps before its
    /// first poll of the handler. The promise of a call that `Action::Enter` starts goes to the `State` (`set_promise`).
    async fn run(&self, call: u64, action: Action) -> Ran {
        let failed = self
            .context
            .with(|ctx| match action {
                Action::Enter { target, input } => {
                    let Some(entry) = self.state.entry() else {
                        return Some(CallEnd::LoadFailed("the runtime has no entry function".to_string()));
                    };
                    let (kind, index) = target.parts();
                    // A context that was parsed before the turn goes in place of its text.
                    let parsed = self.state.take_parsed(call);
                    let called = entry.restore(&ctx).and_then(|entry| match parsed {
                        Some(value) => entry.call::<_, Promise>((kind, index, value.restore(&ctx)?)),
                        None => entry.call::<_, Promise>((kind, index, input)),
                    });
                    match called {
                        Ok(promise) => {
                            self.state.set_promise(call, Persistent::save(&ctx, promise));
                            None
                        }
                        Err(error) => Some(call_end_of_error(&ctx, error)),
                    }
                }
                Action::Resolve { request, text, bytes } => {
                    // The engine takes the request out only here: until this turn runs, an end of the call drops it with the
                    // other open requests of the call. `answer` checked that it is open, with no await before this turn,
                    // so the `None` arm is never taken.
                    let Open { resolve, reject, pair, .. } = self.state.take_request(call, request)?;
                    drop(reject);
                    let called = resolve.restore(&ctx).and_then(|resolve| {
                        if pair { resolve.call::<_, ()>((answer_pair(&ctx, text, bytes)?,)) } else { resolve.call::<_, ()>((text,)) }
                    });
                    called.err().map(|error| call_end_of_error(&ctx, error))
                }
            })
            .await;
        let mut job_error = None;
        // `idle()` runs the jobs of the queue: none after a refusal, so no rejection handler takes it. A refusal inside
        // `idle()` ends its script with an error that no handler takes, or the interrupt handler stops the script.
        while !self.fired() && !self.heap.refused() {
            let Err(job) = self.runtime.idle().await else {
                break;
            };
            self.job_failed.set(true);
            if job_error.is_none() && !self.fired() && !self.heap.refused() {
                let end =
                    self.context.with(|ctx| job.into_value(&ctx).map_or_else(|error| call_end_of_error(&ctx, error), call_end_of)).await;
                job_error = Some(end);
            }
        }
        // A dropped job leaves the call waiting with no request open; it ran out of memory, so it ends `OutOfMemory`,
        // not `NeverEnds`.
        self.take_dropped_job().await;
        Ran { failed, job_error }
    }

    /// At the memory limit QuickJS can drop a promise job that it has no memory to queue (`JS_EnqueueJob` in a promise
    /// reaction): the job that queued it does not fail, the JS that awaits the promise never runs again, and the
    /// out-of-memory error stays in the context. This marks the memory limit as reached when that error is there. Any
    /// error that is there is taken, so that no later turn reads it.
    async fn take_dropped_job(&self) {
        let left = self.context.with(|ctx| ctx.has_exception().then(|| Thrown::read(ctx.catch(), false))).await;
        match left {
            Some(Thrown::OutOfMemory) => self.state.out_of_memory.set(true),
            // Only out of memory is known to stay in the context. The text of the value can hold data of the call, so
            // the log has its size, not its text.
            Some(Thrown::Message(text)) => {
                tracing::warn!(kind = "message", bytes = text.len(), "an exception other than out of memory stayed in the context");
            }
            None => {}
        }
    }

    /// The state of the promise of the call `call`, and its end when it settled. A call with no promise (its first
    /// turn did not start its function) is pending.
    async fn judge(&self, call: u64) -> Judged {
        self.context
            .with(|ctx| {
                let Some(promise) = self.state.promise(call) else {
                    return Judged::Pending;
                };
                let promise = match promise.restore(&ctx) {
                    Ok(promise) => promise,
                    Err(error) => return Judged::Settled(call_end_of_error(&ctx, error)),
                };
                match promise.state() {
                    PromiseState::Pending => Judged::Pending,
                    PromiseState::Resolved => Judged::Settled(match promise.result::<Object>() {
                        Some(Ok(done)) => match (done.get::<_, String>("result"), done.get::<_, Option<String>>("record")) {
                            (Ok(result), Ok(record)) => CallEnd::Done { result, record },
                            (Err(error), _) | (_, Err(error)) => call_end_of_error(&ctx, error),
                        },
                        Some(Err(error)) => call_end_of_error(&ctx, error),
                        None => return Judged::Pending,
                    }),
                    PromiseState::Rejected => Judged::Settled(match promise.result::<Value>() {
                        Some(Err(error)) => call_end_of_error(&ctx, error),
                        _ => call_end_of(Value::new_undefined(ctx.clone())),
                    }),
                }
            })
            .await
    }

    #[cfg(feature = "test-support")]
    async fn eval(&self, script: &str, limit: Duration) -> Result<String, String> {
        use crate::runtime::{text_of, thrown_text};
        self.arm(Instant::now().checked_add(limit), None, None, true);
        let saved = self
            .context
            .with(|ctx| -> Result<Persistent<Value<'static>>, String> {
                let value: Value = ctx.eval(script).map_err(|error| thrown_text(Thrown::with_stack(&ctx, error)))?;
                Ok(Persistent::save(&ctx, value))
            })
            .await;
        let idle = match saved {
            Ok(_) => self.runtime.idle().await,
            Err(_) => Ok(()),
        };
        if idle.is_err() {
            self.job_failed.set(true);
        }
        let result = self
            .context
            .with(|ctx| -> Result<String, String> {
                let value = saved?.restore(&ctx).map_err(|error| error.to_string())?;
                if let Err(job) = idle {
                    let thrown =
                        job.into_value(&ctx).map_or_else(|error| Thrown::Message(error.to_string()), |value| Thrown::read(value, true));
                    return Err(thrown_text(thrown));
                }
                let Some(promise) = value.as_promise() else {
                    return text_of(value);
                };
                match promise.result::<Value>() {
                    None => Err(NEVER_RESOLVES.to_string()),
                    Some(Ok(value)) => text_of(value),
                    Some(Err(error)) => Err(thrown_text(Thrown::with_stack(&ctx, error))),
                }
            })
            .await;
        if self.take_fired().is_some() {
            return Err("the script ran past its time limit".to_string());
        }
        result
    }

    #[cfg(feature = "test-support")]
    async fn panic_in_host(&self) -> Result<String, String> {
        self.context
            .with(|ctx| -> Result<String, String> {
                let host = Function::new(ctx.clone(), || -> rquickjs::Result<()> { panic!("a host function panicked in a test") })
                    .map_err(|error| error.to_string())?;
                let call: Function = ctx
                    .eval("(host) => { try { host(); return 'returned' } catch (error) { return 'caught: ' + error } }")
                    .map_err(|error| error.to_string())?;
                call.call::<_, String>((host,)).map_err(|error| error.to_string())
            })
            .await
    }
}

/// The drop of a runtime (spec 7.4; facts file, section 13.6), the one way that the engine drops a runtime: (1) drop
/// each JS value that the engine holds of the runtime; (2) drop the context; (3) when no job is pending, run the GC
/// and read the object count; (4) drop the runtime when the count is 0 or a job is pending; (5) else keep the runtime
/// aside and never drop it.
///
/// A runtime with a failed job is dropped with no read too: `rquickjs` keeps the exception of the job, and with it the
/// context, so the count is above 0 for that cause (facts file, section 13.1, J10); the drop frees those exceptions
/// before the runtime. In both cases the count cannot tell a leftover value, so the engine itself must leave none.
///
/// The invariant: the engine leaves no Rust-held JS value in a runtime at its drop. Each one is in the `State` of the
/// runtime (the open requests, the promise of each call, the entry function, the getters of `DataView`, the saved
/// `Object.getOwnPropertyDescriptor`), and step 1 removes each of them; no frame of the engine holds one across an end
/// of a call (`Action` and `Ran` hold none). A value that is left beside a pending or a failed job is not seen, and the
/// drop aborts the process (`tests/engine_kept.rs` pins it with `__test.leak()`).
pub(crate) async fn release(unit: Unit, kind: &'static str, control: &Control) {
    let Unit { runtime, context, state, job_failed, places, .. } = unit;
    state.clear_values();
    drop(state);
    drop(ManuallyDrop::into_inner(context));
    let runtime = ManuallyDrop::into_inner(runtime);
    if job_failed.get() || runtime.is_job_pending().await {
        drop(runtime);
        return;
    }
    runtime.run_gc().await;
    let objects = runtime.memory_usage().await.obj_count;
    if objects == 0 {
        drop(runtime);
    } else {
        std::mem::forget(runtime);
        note_kept(control, kind, objects, places);
    }
}

/// The count and a hash of a raw registration table: two loads of one bundle must give the same (spec 7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TableKey {
    count: usize,
    hash: u64,
}

impl TableKey {
    fn of(raw: &[RawRegistration]) -> TableKey {
        let mut hasher = DefaultHasher::new();
        for registration in raw {
            canonical(registration).hash(&mut hasher);
        }
        TableKey { count: raw.len(), hash: hasher.finish() }
    }
}

/// The hash of the raw table `raw`, as a call runtime compares it with the table of its thread.
#[cfg(feature = "test-support")]
pub(crate) fn table_hash(raw: &[RawRegistration]) -> u64 {
    TableKey::of(raw).hash
}

/// A canonical text of a registration. Its `Debug` text is not canonical for NaN, so `attempts` is its bit pattern;
/// each text has its length first.
fn canonical(registration: &RawRegistration) -> String {
    let kind = match registration.kind {
        RegistrationKind::Guard => "guard",
        RegistrationKind::Before => "before",
        RegistrationKind::BeforeCommit => "beforeCommit",
        RegistrationKind::Seat => "seat",
        RegistrationKind::Offboard => "offboard",
        RegistrationKind::After => "after",
        RegistrationKind::Job => "job",
        RegistrationKind::Cron => "cron",
        RegistrationKind::Route => "route",
        RegistrationKind::MigrationStep => "migrationStep",
        RegistrationKind::Seed => "seed",
        RegistrationKind::Build => "build",
        RegistrationKind::Registry => "registry",
        RegistrationKind::Rpc => "rpc",
        RegistrationKind::Channel => "channel",
        RegistrationKind::ChannelRule => "channelRule",
        RegistrationKind::Listener => "listener",
        RegistrationKind::YjsTrigger => "yjsTrigger",
        RegistrationKind::FrameAncestors => "frameAncestors",
    };
    let text = |text: Option<&str>| text.map_or_else(|| "-".to_string(), |text| format!("{}:{text}", text.len()));
    let bits = |number: Option<f64>| number.map_or_else(|| "-".to_string(), |number| format!("{:016x}", number.to_bits()));
    let attempts = bits(registration.attempts);
    format!(
        "{kind}|{}|{}|{}|{}|{}|{}|{}|{attempts}|{}|{}|{}|{}|{}|{}|{}|{}",
        text(Some(registration.package.as_str())),
        text(registration.collection.as_deref()),
        text(registration.operation.as_deref()),
        text(registration.job.as_deref()),
        text(registration.name.as_deref()),
        text(registration.spec.as_deref()),
        text(registration.payload.as_deref()),
        text(registration.method.as_deref()),
        text(registration.path.as_deref()),
        bits(registration.public),
        bits(registration.stream),
        u8::from(registration.function),
        text(Some(&registration.position)),
        text(registration.too_long),
        text(registration.scope.as_deref()),
    )
}

/// A call that sent `Started`.
struct Call {
    begun: Begun,
    /// On a shared thread: the runtime of the call. The promise of the function of the call and its open requests are
    /// in the `State` of its runtime.
    unit: Option<Unit>,
    /// The log budget of the call, when it is a top-level call.
    budget: Budget,
    /// The first error of a job of the call.
    job_error: Option<CallEnd>,
    /// Where the CPU time of the call counts from (ruling 12 of the plan of hook limits that count CPU time, ruling 14
    /// of g88). `None` before its first turn, and for a call with no CPU budget on a shared thread.
    meter: Option<Meter>,
    /// The charges of the answers to the requests of the call and of its nested calls (ruling 2).
    charged: Duration,
}

/// The clocks of the timer of a runtime thread at one point: its thread CPU clock (`None`: it could not be read, and
/// the time from this point counts wall time) and the clock of the ends.
#[derive(Debug, Clone, Copy)]
struct Clocks {
    cpu: Option<Duration>,
    wall: Instant,
}

/// The CPU time of a call. On a write runtime it counts from the clocks at the first turn of the call: the runtime runs
/// one top-level call at a time, so the CPU time of the thread since then is that of the call and of its nested calls.
/// On a shared thread the calls take turns, so it is the sum of the CPU time of the call's own turns (ruling 14 of
/// g88): `spent` holds the turns that ended, and `from` the clocks at the start of the turn that runs (`None` between
/// two turns of the call).
#[derive(Debug, Clone, Copy)]
struct Meter {
    spent: Duration,
    from: Option<Clocks>,
}

impl Meter {
    /// The meter at the start of a turn at `clocks`: on a write runtime (`summed` false) a meter that exists stays as
    /// it is, so it counts from the first turn; on a shared thread the turn adds to the turns that ended.
    fn at_turn(meter: Option<Meter>, clocks: Clocks, summed: bool) -> Meter {
        match meter {
            Some(meter) if !summed => meter,
            meter => Meter { spent: meter.map_or(Duration::ZERO, |meter| meter.spent), from: Some(clocks) },
        }
    }

    /// The CPU time at the thread CPU clock `read` and the clock of the ends `now`: the turns that ended, and the time
    /// since `from`. A failed read counts the wall time since `from` (fail closed).
    fn ran(self, read: Option<Duration>, now: Instant) -> Duration {
        let running = match (self.from, read) {
            (None, _) => Duration::ZERO,
            (Some(Clocks { cpu: Some(start), .. }), Some(read)) => read.saturating_sub(start),
            (Some(Clocks { wall, .. }), _) => now.saturating_duration_since(wall),
        };
        self.spent.saturating_add(running)
    }

    /// The meter at the end of a turn on a shared thread, at `read` and `now` (as for `ran`): the time between two
    /// turns of the call is the time of other calls, and does not count.
    fn after_turn(self, read: Option<Duration>, now: Instant) -> Meter {
        Meter { spent: self.ran(read, now), from: None }
    }
}

impl Call {
    fn new(begun: Begun) -> Call {
        Call { begun, unit: None, budget: Budget::default(), job_error: None, meter: None, charged: Duration::ZERO }
    }

    /// The CPU time of the runtime thread that the call used, with the thread CPU clock `read` and the clock of the ends
    /// `now` of now ([`Meter`]): on a write runtime its turns and the turns of its nested calls since its first turn; on
    /// a shared thread its own turns. A failed read counts wall time (fail closed). The value of `CallEvent::Used`.
    fn ran(&self, read: Option<Duration>, now: Instant) -> Duration {
        self.meter.map_or(Duration::ZERO, |meter| meter.ran(read, now))
    }

    /// The CPU time that the call used against its budget (`ran`), and the charges of the answers that reached it.
    fn used(&self, read: Option<Duration>, now: Instant) -> Duration {
        self.ran(read, now).saturating_add(self.charged)
    }

    /// The rest of the CPU budget of the call (`CallStart::cpu`) at `read` and `now` (as for `used`); `None` with no
    /// budget. Only the rest of the outermost call of a chain is read: a nested call shares it (ruling 8).
    fn rest(&self, read: Option<Duration>, now: Instant) -> Option<Duration> {
        self.begun.cpu.map(|budget| budget.saturating_sub(self.used(read, now)))
    }
}

/// Go on, or stop the thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Go,
    Stop,
}

/// What `Engine::start_next` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    /// One waiting call left the queue: it started, or it ended at its start (its deadline was past).
    Started,
    /// No waiting call can start now: none waits, the one that goes next has no room, or a hold of the writer holds the
    /// starts back (G107).
    Idle,
    /// The thread must end.
    Stop,
}

/// The rule of the starts of a shared thread while one of its calls holds the writer (G107, ruling R16): a hold holds
/// the starts back, and after a hold ends one waiting call starts before a new hold holds them back again, so that a
/// chain of transactions cannot hold the starts back for ever.
#[derive(Debug, Default)]
struct HoldGate {
    /// The serial of the hold that held the starts back last (`Control::writer_hold`): two holds of one call are two
    /// holds.
    honored: Option<u64>,
    /// True when a call started since `honored` began to hold the starts back.
    started: bool,
}

impl HoldGate {
    /// True when the first waiting call may start, with `hold` the serial of the hold of the writer now (`None`: no
    /// hold). It only decides: a start counts when it happens (`note_start`), so a call that finds no room does not use
    /// up the one start between two holds.
    fn pick(&mut self, hold: Option<u64>) -> bool {
        match hold {
            None => true,
            Some(hold) if self.honored == Some(hold) => false,
            // A new hold holds at once when a call started since the last one (or there was none).
            Some(hold) if self.honored.is_none() || self.started => {
                self.honored = Some(hold);
                self.started = false;
                false
            }
            // An earlier hold ended and no call started since: one call starts first.
            Some(_) => true,
        }
    }

    /// Notes that a waiting call started.
    fn note_start(&mut self) {
        self.started = true;
    }
}

/// The calls of one runtime thread and their runtimes.
pub(crate) struct Engine {
    start: Start,
    control: Arc<Control>,
    /// The table of the first load.
    table: TableKey,
    /// The runtime of a write thread; `None` after a recreation whose load failed.
    write: Option<Unit>,
    /// A write runtime that must be made again when its last call ends: the reason and the calls that caused it.
    dirty: Option<(&'static str, u64)>,
    /// The runtimes of shared calls that ended clean.
    idle: Vec<Unit>,
    /// The calls that sent `Started` and did not end.
    calls: HashMap<u64, Call>,
    /// The calls that wait for their start, in arrival order.
    waiting: VecDeque<Begun>,
    /// The rule of the starts of a shared thread while one of its calls holds the writer.
    hold_gate: HoldGate,
}

impl Engine {
    /// The first load of the thread. A write thread keeps its runtime; a shared thread drops it through the rule of
    /// the drop: the load gives the table of the thread and proves that the bundle loads there.
    pub(crate) async fn start(start: &Start, control: Arc<Control>) -> Result<(Engine, Vec<RawRegistration>), LoadError> {
        let memory = match start.kind {
            RuntimeKind::Write => start.settings.memory_bytes,
            RuntimeKind::Shared { call_memory_bytes, .. } => call_memory_bytes,
        };
        // The first load of a shared thread is the size of one place.
        let unit = Unit::create(memory, 1, &control, start).await?;
        control.loads.fetch_add(1, Ordering::SeqCst);
        // The host waits for this load until its wall backstop on the real clock plus the grace
        // (`RuntimeThread::start`), not through `running()`.
        let armed = |meter: &LoadMeter| control.arm_first_load(meter.ends_backstop());
        let loaded = unit.load(&start.bundle, &start.imports, start.settings.load_limit, start.timer.as_ref(), None, armed).await;
        let raw = match loaded {
            Ok(raw) => raw,
            Err(error) => {
                release(unit, kind_name(start.kind), &control).await;
                return Err(error);
            }
        };
        // The line of the log gives the size after the GC, also when this load did not run it.
        if !unit.reusable {
            unit.measure_loaded(true).await;
        }
        control.note_loaded(unit.loaded.get());
        tracing::info!(
            bytes = unit.loaded.get(),
            packages = start.bundle.packages.len(),
            "runtime_memory_loaded: the size of a runtime after the load of the server code; the memory of a call is above it"
        );
        let mut engine = Engine {
            start: start.clone(),
            control,
            table: TableKey::of(&raw),
            write: None,
            dirty: None,
            idle: Vec::new(),
            calls: HashMap::new(),
            waiting: VecDeque::new(),
            hold_gate: HoldGate::default(),
        };
        match start.kind {
            RuntimeKind::Write => engine.write = Some(unit),
            RuntimeKind::Shared { .. } => release(unit, "shared", &engine.control).await,
        }
        Ok((engine, raw))
    }

    /// Serves one message of the mailbox and starts no waiting call (`start_next` does); false when the thread must end.
    pub(crate) async fn take(&mut self, message: Message) -> bool {
        let flow = match message {
            Message::Stop => return false,
            Message::Begin(begun) => self.begin(begun).await,
            // Each turn of a call runs in the `TraceContext` of the call (spec 12.2, item 4).
            Message::Answer { call, request, text, bytes, charge } => {
                self.trace_of(call).instrument(self.answer(call, request, (text, bytes), charge)).await
            }
            Message::Cut { call } => self.trace_of(call).instrument(self.cut(call)).await,
            // A hold of the writer ended: the `start_next` after this message tries the start again.
            Message::Wake => Flow::Go,
            Message::Prepare { reply } => {
                let ready = self.prepare_write().await;
                reply(ready);
                Flow::Go
            }
            #[cfg(feature = "test-support")]
            Message::Eval { script, limit, reply } => {
                let answer = match &self.write {
                    Some(unit) => unit.eval(&script, limit).await,
                    None => Err("the thread has no write runtime".to_string()),
                };
                let _ = reply.send(answer);
                Flow::Go
            }
            #[cfg(feature = "test-support")]
            Message::CallMemory { call, reply } => {
                let size = match self.unit_of(call) {
                    Some(unit) => Some(unit.runtime.memory_usage().await.malloc_size),
                    None => None,
                };
                let _ = reply.send(size);
                Flow::Go
            }
            #[cfg(feature = "test-support")]
            Message::PanicInHost { reply } => {
                let answer = match &self.write {
                    Some(unit) => unit.panic_in_host().await,
                    None => Err("the thread has no write runtime".to_string()),
                };
                let _ = reply.send(answer);
                Flow::Go
            }
        };
        flow == Flow::Go && !self.control.stopping()
    }

    /// Takes a call. A nested call of a write runtime starts at once; each other call waits until `start_next` starts
    /// it.
    async fn begin(&mut self, begun: Begun) -> Flow {
        let nested = self.start.kind == RuntimeKind::Write && begun.parent.is_some_and(|parent| self.calls.contains_key(&parent));
        if nested {
            let trace = begun.trace.clone();
            return trace.instrument(self.start_write(begun)).await;
        }
        self.waiting.push_back(begun);
        Flow::Go
    }

    /// The `TraceContext` of the call `id`, which started or waits; none for a call that the thread does not hold.
    fn trace_of(&self, id: u64) -> TraceContext {
        let begun = self.calls.get(&id).map(|call| &call.begun).or_else(|| self.waiting.iter().find(|begun| begun.id == id));
        begun.map_or_else(TraceContext::none, |begun| begun.trace.clone())
    }

    /// The memory limit of the runtime of the call `begun` on a shared thread: its own (`CallStart::memory_bytes`) or the
    /// one of the thread.
    fn memory_of(&self, begun: &Begun) -> usize {
        match self.start.kind {
            RuntimeKind::Shared { call_memory_bytes, .. } => begun.memory_bytes.unwrap_or(call_memory_bytes),
            RuntimeKind::Write => self.start.settings.memory_bytes,
        }
    }

    /// The places of a shared thread that a runtime of `memory` bytes holds.
    fn places_of(&self, memory: usize) -> usize {
        match self.start.kind {
            RuntimeKind::Shared { call_memory_bytes, .. } => crate::call::places_of(memory, call_memory_bytes),
            RuntimeKind::Write => 1,
        }
    }

    /// The places of a shared thread that its runtimes hold: its started calls, its idle runtimes and the runtimes that
    /// it kept, each by its memory (ruling 16 of user-sql-read).
    fn places_taken(&self) -> usize {
        let calls: usize = self.calls.values().map(|call| self.places_of(self.memory_of(&call.begun))).sum();
        let idle: usize = self.idle.iter().map(|unit| unit.places).sum();
        calls.saturating_add(idle).saturating_add(self.control.kept_places.load(Ordering::SeqCst))
    }

    /// True when the waiting call at `index` can start on this shared thread of `calls` places: an idle runtime of its
    /// memory is there, or its places are free. An idle runtime of another memory never goes to it (a raised runtime must
    /// not serve a normal call, nor the reverse); while such runtimes hold the places that it needs, they are dropped.
    async fn shared_room(&mut self, index: usize, calls: usize) -> bool {
        let Some(memory) = self.waiting.get(index).map(|begun| self.memory_of(begun)) else {
            return false;
        };
        if self.idle.iter().any(|unit| unit.memory == memory) {
            return true;
        }
        let needed = self.places_of(memory);
        while self.places_taken().saturating_add(needed) > calls {
            let Some(unit) = self.idle.pop() else { return false };
            release(unit, "shared", &self.control).await;
        }
        true
    }

    /// The index of the waiting call that goes next. A write thread keeps arrival order. A shared thread takes the first
    /// ahead call (a route, a stream route, a registry entry or a listener call), else the first call (G105, ruling R12).
    fn next_waiting(&self) -> Option<usize> {
        if self.waiting.is_empty() {
            return None;
        }
        match self.start.kind {
            RuntimeKind::Write => Some(0),
            RuntimeKind::Shared { .. } => Some(self.waiting.iter().position(|begun| begun.ahead).unwrap_or(0)),
        }
    }

    /// Starts at most one waiting call: the one that `next_waiting` gives, when the thread has room for it (a write
    /// runtime with no call, or free places or an idle runtime of a shared thread). The call that goes next keeps its
    /// turn while it has no room: no other call starts in front of it.
    pub(crate) async fn start_next(&mut self) -> Next {
        if self.control.stopping() {
            return Next::Stop;
        }
        let Some(index) = self.next_waiting() else {
            return Next::Idle;
        };
        // While a started call of a shared thread holds the writer, no call starts (G107); the check comes before
        // `shared_room`, so no idle runtime is dropped for a start that does not come. A write thread runs one top-level
        // call at a time and has no start to hold back (ruling R21).
        if let RuntimeKind::Shared { .. } = self.start.kind {
            let calls = &self.calls;
            let hold = self.control.writer_hold(|call| calls.contains_key(&call));
            if !self.hold_gate.pick(hold) {
                return Next::Idle;
            }
        }
        let room = match self.start.kind {
            RuntimeKind::Write => self.calls.is_empty(),
            RuntimeKind::Shared { calls, .. } => self.shared_room(index, calls).await,
        };
        if !room {
            return Next::Idle;
        }
        let Some(begun) = self.waiting.remove(index) else {
            return Next::Idle;
        };
        // The call leaves the queue now (it starts, or ends at its start): this is the start between two holds.
        self.hold_gate.note_start();
        let trace = begun.trace.clone();
        let flow = match self.start.kind {
            RuntimeKind::Write => trace.instrument(self.start_write(begun)).await,
            RuntimeKind::Shared { .. } => trace.instrument(self.start_shared(begun)).await,
        };
        if flow == Flow::Stop || self.control.stopping() {
            return Next::Stop;
        }
        Next::Started
    }

    async fn start_write(&mut self, begun: Begun) -> Flow {
        let id = begun.id;
        // The slot takes no new session until the runtime settles again (`finish_one`). A nested call finds it busy
        // already; the store is the same.
        self.control.settle(Settle::Busy);
        self.control.send(id, CallEvent::Started);
        // The take of a slot loads a runtime whose last load failed (`prepare_write`), so this load is a fallback only.
        if self.write.is_none()
            && let Err(end) = self.reload_write().await
        {
            if self.calls.is_empty() {
                self.control.settle(Settle::LoadFailed);
            }
            self.control.end(id, end);
            return Flow::Go;
        }
        // A top-level call starts with no out-of-memory rejection of an earlier call of the runtime.
        if begun.parent.is_none()
            && let Some(unit) = &self.write
        {
            unit.state.reset_rejections();
        }
        let action = Action::Enter { target: begun.target, input: begun.input.clone() };
        // The CPU time of the call counts from its first turn, after the reload above (ruling 12).
        self.calls.insert(id, Call::new(begun));
        self.turn(id, action).await
    }

    async fn start_shared(&mut self, mut begun: Begun) -> Flow {
        let id = begun.id;
        let now = self.start.timer.now();
        // A call whose deadline passed while it waited ends as a cut of a waiting call: no `Started`, no load, no JS.
        // With a run limit, that deadline is the bound of the wait for the start.
        if begun.deadline <= now {
            self.control.end(id, CallEnd::Timeout(TimeoutOf::Call));
            return Flow::Go;
        }
        // The limit of an `after` run and of a job runs from here (G105): its load and its turns read this deadline.
        if let Some(limit) = begun.run_limit {
            begun.deadline = end_after(now, limit);
        }
        self.control.send(id, CallEvent::Started);
        let action = Action::Enter { target: begun.target, input: begun.input.clone() };
        // Only an idle runtime of the memory of the call serves it.
        let memory = self.memory_of(&begun);
        let idle = self.idle.iter().rposition(|unit| unit.memory == memory).map(|index| self.idle.remove(index));
        if let Some(unit) = &idle {
            unit.state.reset_rejections();
        }
        self.calls.insert(id, Call::new(begun));
        let unit = match idle {
            Some(unit) => unit,
            None => match self.load_call(id).await {
                Ok(unit) => unit,
                Err(None) => return Flow::Stop,
                Err(Some(end)) => {
                    self.calls.remove(&id);
                    self.control.end(id, end);
                    return Flow::Go;
                }
            },
        };
        if let Some(call) = self.calls.get_mut(&id) {
            call.unit = Some(unit);
        }
        #[cfg(feature = "test-support")]
        self.note_memory_peak();
        self.turn(id, action).await
    }

    /// Notes the memory limits of the runtimes that this shared thread holds now (its calls, its idle runtimes and its
    /// kept runtimes) in the peak of the thread (feature `test-support`): a test checks that the peak never passes the
    /// memory of a thread.
    #[cfg(feature = "test-support")]
    fn note_memory_peak(&self) {
        let RuntimeKind::Shared { call_memory_bytes, .. } = self.start.kind else { return };
        let calls: usize = self.calls.values().filter_map(|call| call.unit.as_ref()).map(|unit| unit.memory).sum();
        let idle: usize = self.idle.iter().map(|unit| unit.memory).sum();
        let kept = self.control.kept_places.load(Ordering::SeqCst).saturating_mul(call_memory_bytes);
        self.control.memory_peak.fetch_max(calls.saturating_add(idle).saturating_add(kept), Ordering::SeqCst);
    }

    /// A new runtime for the call `id` of a shared thread, with the load of the bundle inside the time of the call and
    /// under the load limit. `Err(None)`: the thread stops. A load that fails ends only its call.
    async fn load_call(&mut self, id: u64) -> Result<Unit, Option<CallEnd>> {
        let RuntimeKind::Shared { .. } = self.start.kind else {
            return Err(Some(CallEnd::LoadFailed("a write thread has no call runtime".to_string())));
        };
        let (deadline, budget, memory) = match self.calls.get(&id) {
            Some(call) => (call.begun.deadline, call.budget, self.memory_of(&call.begun)),
            None => return Err(None),
        };
        let unit = match Unit::create(memory, self.places_of(memory), &self.control, &self.start).await {
            Ok(unit) => unit,
            Err(error) => return Err(Some(self.call_load_failed(id, &error))),
        };
        self.control.loads.fetch_add(1, Ordering::SeqCst);
        unit.state.call.set(Some(id));
        unit.state.budget.set(budget);
        // `running()` names the call from the start of its limits, with the earlier of the wall backstop of the load and
        // the deadline of the call.
        let (control, start, timer) = (&self.control, &self.start, self.start.timer.as_ref());
        let armed = |meter: &LoadMeter| control.set_running(Some((id, running_end(deadline, meter.backstop_end(), timer.now()))));
        let loaded = unit.load(&start.bundle, &start.imports, start.settings.load_limit, timer, Some(deadline), armed).await;
        self.control.set_running(None);
        unit.state.call.set(None);
        if let Some(call) = self.calls.get_mut(&id) {
            call.budget = unit.state.budget.get();
        }
        let fired = unit.take_fired();
        let end = match (fired, loaded) {
            (Some(Fired::Stop), _) => None,
            (Some(Fired::Memory), _) => Some(CallEnd::OutOfMemory),
            (Some(Fired::Call | Fired::Cut), _) => Some(CallEnd::Timeout(TimeoutOf::Call)),
            (Some(Fired::Cpu), _) => Some(CallEnd::Timeout(TimeoutOf::Cpu)),
            (Some(Fired::Load | Fired::Turn), _) | (None, Err(LoadError::Timeout(_))) => Some(CallEnd::Timeout(TimeoutOf::Load)),
            (None, Err(LoadError::MemoryLimit { .. })) => Some(CallEnd::OutOfMemory),
            (None, Err(error)) => Some(self.call_load_failed(id, &error)),
            (None, Ok(raw)) if TableKey::of(&raw) != self.table => {
                tracing::error!(
                    call = id,
                    "registration_differs: the runtime of a call registered a table that differs from the table of the thread; the load must register the same hooks and jobs each time"
                );
                Some(CallEnd::LoadFailed("registration_differs".to_string()))
            }
            (None, Ok(_)) => return Ok(unit),
        };
        release(unit, "shared", &self.control).await;
        Err(end)
    }

    fn call_load_failed(&self, id: u64, error: &LoadError) -> CallEnd {
        match crate::stack::load_stack(self.start.stacks.as_deref(), error) {
            Some(stack) => tracing::warn!(
                call = id,
                code = error.code(),
                stack = %stack,
                "call_load_failed: the load of the runtime of a call failed: {}",
                LoadError::Bundle(stack.clone())
            ),
            None => tracing::warn!(call = id, code = error.code(), "call_load_failed: the load of the runtime of a call failed: {error}"),
        }
        CallEnd::LoadFailed(error.to_string())
    }

    /// Makes the runtime of a write thread with a new load (on the real clock, under the load limit).
    async fn reload_write(&mut self) -> Result<(), CallEnd> {
        let unit = Unit::create(self.start.settings.memory_bytes, 1, &self.control, &self.start)
            .await
            .map_err(|error| CallEnd::LoadFailed(error.to_string()))?;
        self.control.loads.fetch_add(1, Ordering::SeqCst);
        // The load runs bundle JS: from the start of its limits, `running()` shows it (call 0, the load) with the end of
        // the wall backstop, so that the watchdog sees a native loop in it.
        let control = &self.control;
        let armed = |meter: &LoadMeter| {
            control.set_running(meter.backstop_end().map(|end| (LOAD_CALL, end)));
            // The test event of the start of the limits of a reload: its end is set, so a test can move its clock past it.
            #[cfg(feature = "test-support")]
            control.reload_starts.note();
        };
        let (start, timer) = (&self.start, self.start.timer.as_ref());
        let loaded = unit.load(&start.bundle, &start.imports, start.settings.load_limit, timer, None, armed).await;
        self.control.set_running(None);
        unit.take_fired();
        let failed = match loaded {
            Ok(raw) if TableKey::of(&raw) == self.table => {
                self.write = Some(unit);
                return Ok(());
            }
            Ok(_) => {
                tracing::error!(
                    "registration_differs: the runtime made again registered a table that differs from the table of the thread; the load must register the same hooks and jobs each time"
                );
                CallEnd::LoadFailed("registration_differs".to_string())
            }
            Err(LoadError::MemoryLimit { .. }) => CallEnd::OutOfMemory,
            Err(LoadError::Timeout(_)) => CallEnd::Timeout(TimeoutOf::Load),
            Err(error) => {
                match crate::stack::load_stack(self.start.stacks.as_deref(), &error) {
                    Some(stack) => tracing::warn!(
                        code = error.code(),
                        stack = %stack,
                        "runtime_load_failed: the load of the write runtime made again failed: {}",
                        LoadError::Bundle(stack.clone())
                    ),
                    None => {
                        tracing::warn!(
                            code = error.code(),
                            "runtime_load_failed: the load of the write runtime made again failed: {error}"
                        );
                    }
                }
                CallEnd::LoadFailed(error.to_string())
            }
        };
        release(unit, "write", &self.control).await;
        Err(failed)
    }

    /// The runtime of the call `id`.
    fn unit_of(&self, id: u64) -> Option<&Unit> {
        match self.start.kind {
            RuntimeKind::Write => self.write.as_ref(),
            RuntimeKind::Shared { .. } => self.calls.get(&id).and_then(|call| call.unit.as_ref()),
        }
    }

    /// The call `id` and its parents that live, from the call up (a write runtime; on a shared thread the call alone).
    fn chain(&self, id: u64) -> Vec<u64> {
        let mut chain = vec![id];
        if self.start.kind != RuntimeKind::Write {
            return chain;
        }
        let mut next = self.calls.get(&id).and_then(|call| call.begun.parent);
        while let Some(parent) = next {
            if chain.contains(&parent) || !self.calls.contains_key(&parent) {
                break;
            }
            chain.push(parent);
            next = self.calls.get(&parent).and_then(|call| call.begun.parent);
        }
        chain
    }

    /// One turn of the call `id`: `action`, then the job queue to its end; then the state of each call of the runtime.
    ///
    /// The reading of the state of the calls is a part of the turn: it can run JS of the call (a `toString` or a
    /// getter of a thrown value), so the limits of the turn stay armed and `running()` names the call until it ends.
    /// When the interrupt fired, the call ends by its limit. On a write runtime, a call that the interrupt stopped
    /// can leave jobs in the one job queue of the runtime; each other call of the runtime then ends too, and the
    /// runtime is made again before any JS runs on it (spec 7.3).
    ///
    /// The primitive requests of the turn go to their callers after it, each only while its call lives and its request
    /// is open: a call that ended in the turn dropped its requests, so the request of a promise that it did not await
    /// is never served, and nothing of it is written (spec 7.3).
    async fn turn(&mut self, id: u64, action: Action) -> Flow {
        // A turn of the call that holds an explicit transaction counts in the CPU limit of that transaction (G112).
        // It is added before the requests of the turn go out, so the writer sees it at a commit of this turn.
        let holder = self.control.writer_meter(id).map(|meter| (meter, self.start.timer.thread_cpu(), self.start.timer.now()));
        let flow = self.run_turn(id, action).await;
        if let Some((meter, cpu, wall)) = holder {
            // With no CPU clock the wall time of the turn counts (fail closed).
            let used = match (cpu, self.start.timer.thread_cpu()) {
                (Some(from), Some(now)) => now.saturating_sub(from),
                _ => self.start.timer.now().saturating_duration_since(wall),
            };
            meter.fetch_add(u64::try_from(used.as_nanos()).unwrap_or(u64::MAX), Ordering::SeqCst);
        }
        // The turn has ended on each path of `run_turn`: `running()` names no call when a request reaches its caller.
        self.control.set_running(None);
        // On a shared thread the CPU time of the call stops at the end of its turn (ruling 14 of g88).
        if matches!(self.start.kind, RuntimeKind::Shared { .. })
            && let Some(call) = self.calls.get_mut(&id)
            && let Some(meter) = call.meter
        {
            call.meter = Some(meter.after_turn(self.start.timer.thread_cpu(), self.start.timer.now()));
        }
        for (call, request, text, bytes, package) in self.control.take_outbox() {
            let open = self.calls.contains_key(&call) && self.unit_of(call).is_some_and(|unit| unit.state.has_request(call, request));
            // The requests of a call that went over its memory limit are dropped (final review of 3a, item 3).
            if open && !self.control.is_over(call) {
                self.control.send(call, CallEvent::Request { request, text, bytes, package });
            }
        }
        if flow == Flow::Stop {
            return flow;
        }
        // A call that went over its memory limit in the turn, and that the interrupt handler did not stop before its JS
        // ended, ends `OutOfMemory` now.
        let mut over: Vec<u64> = self.calls.keys().copied().filter(|call| self.control.is_over(*call)).collect();
        over.sort_unstable();
        for call in over {
            if self.finish(call, CallEnd::OutOfMemory).await == Flow::Stop {
                return Flow::Stop;
            }
        }
        flow
    }

    /// The body of `turn`.
    async fn run_turn(&mut self, id: u64, action: Action) -> Flow {
        let chain = self.chain(id);
        let top = chain.last().copied().unwrap_or(id);
        let Some(deadline) = chain.iter().filter_map(|call| self.calls.get(call)).map(|call| call.begun.deadline).min() else {
            return Flow::Go;
        };
        let budget = self.calls.get(&top).map_or_default(|call| call.budget);
        // The turn limit of the call (a seed call's own, ruling 46) replaces the one of the thread.
        let call_turn_limit = self.calls.get(&top).and_then(|call| call.begun.turn_limit);
        let turn_limit = match self.start.kind {
            RuntimeKind::Shared { turn_limit, .. } => Some(call_turn_limit.unwrap_or(turn_limit)),
            RuntimeKind::Write => None,
        };
        let shared = turn_limit.is_some();
        // A write runtime, and a call with a CPU budget on a shared thread (ruling 14 of g88), counts the CPU time of
        // its turns and checks the ends at the edges of each turn (ruling 8), so that a call that only makes requests
        // ends too.
        let counted = !shared || self.calls.get(&top).is_some_and(|call| call.begun.cpu.is_some());
        let timer = self.start.timer.clone();
        // Before the clocks of the turn are read: the parse is no CPU time of the call. Its wall time counts.
        if let Some(unit) = self.unit_of(id)
            && let Some(end) = unit.parse_changes(id, &action, (&self.control, deadline), &*timer).await
        {
            return self.finish(id, end).await;
        }
        let (turn_wall, turn_cpu) = (timer.now(), timer.thread_cpu());
        // The turn limit of a shared thread counts the CPU time of the turn, with a wall backstop of three turn limits
        // from the start of the turn (ruling 17 of g88).
        let turn_end = turn_limit.and_then(|limit| turn_wall.checked_add(limit.saturating_mul(TURN_BACKSTOP_LIMITS)));
        if counted && let Some(call) = self.calls.get_mut(&id) {
            call.meter = Some(Meter::at_turn(call.meter, Clocks { cpu: turn_cpu, wall: turn_wall }, shared));
        }
        let rest = self.calls.get(&top).and_then(|call| call.rest(turn_cpu, turn_wall));
        // A call past its end before its turn runs no JS. On a shared thread that is its deadline (an answer that waited
        // in the mailbox): the interrupt handler would let a short turn run to its end, as QuickJS polls it only now and
        // then. On a write runtime it is the CPU budget or the deadline (`past_end`).
        let early = if counted {
            past_end(rest, deadline, turn_wall)
        } else if deadline <= timer.now() {
            Some(TimeoutOf::Call)
        } else {
            None
        };
        if let Some(of) = early {
            // The JS value of the action (the resolve function of an answer) goes before the end. A JS value that Rust
            // still holds at the drop of a runtime aborts the process (the abort case of the drop order), so the release
            // of the runtime does not drop such a runtime: it keeps it aside for good, with its places.
            drop(action);
            return self.finish(id, CallEnd::Timeout(of)).await;
        }
        let Some(unit) = self.unit_of(id) else {
            return Flow::Go;
        };
        unit.arm(Some(deadline), turn_end, None, false);
        // The one end on the CPU clock is the first of the rest of the call's budget and of the turn limit: they count
        // from the same point.
        let call_cpu = rest.filter(|_| counted).map(|rest| (rest, Fired::Cpu));
        let first_cpu = [call_cpu, turn_limit.map(|limit| (limit, Fired::Turn))].into_iter().flatten().min_by_key(|(rest, _)| *rest);
        unit.arm_cpu(first_cpu.map(|(rest, fires)| CpuEnd::after(rest, turn_cpu, turn_wall, fires)));
        unit.state.call.set(Some(id));
        unit.state.budget.set(budget);
        let package = self.calls.get(&id).and_then(|call| unit.state.packages.borrow().get(call.begun.target.parts().1).cloned());
        *unit.state.call_package.borrow_mut() = package;
        *unit.state.clock.borrow_mut() = self.calls.get(&top).and_then(|call| call.begun.clock.clone());
        *unit.state.date_clock.borrow_mut() = self.calls.get(&top).and_then(|call| call.begun.date_clock.clone());
        self.control.set_running(Some((id, running_end(deadline, turn_end, timer.now()))));
        let ran = unit.run(id, action).await;
        // A call of a refused heap is judged by its refusal alone: no more JS of it runs.
        let stopped = unit.fired() || unit.heap.refused();
        if let Some(call) = self.calls.get_mut(&id)
            && call.job_error.is_none()
        {
            call.job_error = ran.job_error;
        }
        let mut ids: Vec<u64> = match self.start.kind {
            RuntimeKind::Write => self.calls.keys().copied().collect(),
            RuntimeKind::Shared { .. } => vec![id],
        };
        ids.sort_unstable();
        // The state of the calls is read while the limits of the turn are armed.
        let mut judged = Vec::new();
        if !stopped && ran.failed.is_none() {
            for call in ids {
                judged.push((call, self.judge(call).await));
            }
        }
        let Some(unit) = self.unit_of(id) else {
            return Flow::Go;
        };
        self.control.set_running(None);
        unit.state.call.set(None);
        *unit.state.call_package.borrow_mut() = None;
        let budget = unit.state.budget.get();
        let fired = unit.take_fired();
        let refused = unit.heap.refused();
        if let Some(call) = self.calls.get_mut(&top) {
            call.budget = budget;
        }
        // A heap that refused an allocation ends the call `out_of_memory`, whatever its JS returned or caught (G125),
        // also past a time limit of the call.
        if refused && fired != Some(Fired::Stop) {
            return self.finish(id, CallEnd::OutOfMemory).await;
        }
        if counted {
            // The end of the turn, before its requests go out: a call that used its CPU budget in a turn that did not
            // poll the interrupt past it ends at its budget, also when it settled (ruling 8).
            let now = timer.now();
            let rest = self.calls.get(&top).and_then(|call| call.rest(timer.thread_cpu(), now));
            if let Some(of) = past_end_of_turn(rest, deadline, now, fired.is_some() || ran.failed.is_some()) {
                return self.finish(id, CallEnd::Timeout(of)).await;
            }
        }
        if let Some(fired) = fired {
            let of = match fired {
                Fired::Stop => return Flow::Stop,
                // The answers of the call went over its memory limit while it ran (the M5 ruling).
                Fired::Memory => return self.finish(id, CallEnd::OutOfMemory).await,
                Fired::Turn => TimeoutOf::Turn,
                Fired::Load => TimeoutOf::Load,
                Fired::Cpu => TimeoutOf::Cpu,
                Fired::Call | Fired::Cut => TimeoutOf::Call,
            };
            // On a write runtime this ends each other call of the runtime too (`finish`).
            return self.finish(id, CallEnd::Timeout(of)).await;
        }
        if let Some(end) = ran.failed {
            return self.finish(id, end).await;
        }
        for (call, end) in judged {
            if let Some(end) = end
                && self.finish(call, end).await == Flow::Stop
            {
                return Flow::Stop;
            }
        }
        Flow::Go
    }

    /// The end of the call `id` after a turn, or `None` while it waits. Settled with no request open: its result or
    /// its throw. Settled with a request open: `Floating`. Pending with no request open: `NeverEnds`. A job of the call
    /// that threw ends it with that error when the queue is empty.
    async fn judge(&self, id: u64) -> Option<CallEnd> {
        let call = self.calls.get(&id)?;
        let unit = self.unit_of(id)?;
        // A call that awaits a request of any kind is not `NeverEnds`; only work in flight (not a timer) makes it `Floating`.
        let open = unit.state.has_requests(id);
        let work = unit.state.has_work_in_flight(id);
        let judged = unit.judge(id).await;
        let floating = |end: CallEnd| if work { CallEnd::Floating(Box::new(end)) } else { end };
        let end = match (call.job_error.clone(), judged) {
            (Some(error), Judged::Pending) => Some(error),
            (Some(error), Judged::Settled(_)) => Some(floating(error)),
            (None, Judged::Pending) => (!open).then_some(CallEnd::NeverEnds),
            (None, Judged::Settled(end)) => Some(floating(end)),
        };
        // An out-of-memory error that rejected a promise that nothing handles (a promise reaction at the limit) ends
        // the call as out of memory. A call that caught the `null` form itself handled it, and keeps its own end.
        // A call whose bytes in Rust went over its memory limit (its answers or its request texts) ends as out of
        // memory too, also when it ended by the error of its last request.
        end.map(|end| if unit.state.out_of_memory_unhandled() || self.control.is_over(id) { CallEnd::OutOfMemory } else { end })
    }

    /// Ends the call `id` with `end` (`finish_one`). On a write runtime, an end that makes the runtime again (a
    /// time-out, also a cut; out of memory; a call that can never end; work left behind) ends each other call of the
    /// runtime too, the nested calls first, with `Timeout(Call)`: the JS that the call left (a job, or a reaction on a
    /// promise of module state) would run in the turn of another call of the runtime, filed under that call. The last
    /// end makes the runtime again before any JS runs on it (spec 7.3).
    async fn finish(&mut self, id: u64, end: CallEnd) -> Flow {
        let ends_all = self.start.kind == RuntimeKind::Write && recreation_reason(&end).is_some() && self.calls.contains_key(&id);
        // The CPU budget is the one of the outermost call, which the chain shares: at its end each call of the chain
        // used it up.
        let of = if end == CallEnd::Timeout(TimeoutOf::Cpu) { TimeoutOf::Cpu } else { TimeoutOf::Call };
        let flow = self.finish_one(id, end).await;
        if ends_all {
            let mut others: Vec<u64> = self.calls.keys().copied().collect();
            others.sort_unstable_by(|left, right| right.cmp(left));
            for other in others {
                self.finish_one(other, CallEnd::Timeout(of)).await;
            }
        }
        flow
    }

    /// Charges `charge` of CPU time (the serve of a request of the call `id`) to each call of the chain of `id`: so it
    /// leaves the rest of the budget of the outermost call too.
    fn charge(&mut self, id: u64, charge: Duration) {
        if charge.is_zero() || !self.calls.contains_key(&id) {
            return;
        }
        for call in self.chain(id) {
            if let Some(call) = self.calls.get_mut(&call) {
                call.charged = call.charged.saturating_add(charge);
            }
        }
    }

    /// Ends the call `id` with `end`: its promise and its open requests are dropped (`State::drop_call`), so no JS of it
    /// runs again and Rust holds no JS value of it; its runtime goes through the rule of the drop (or to the idle list
    /// after a clean end); a write runtime is made again when the end needs it and the runtime has no other call. Then
    /// `Ended` goes to the caller.
    async fn finish_one(&mut self, id: u64, end: CallEnd) -> Flow {
        let Some(mut call) = self.calls.remove(&id) else {
            return Flow::Go;
        };
        self.control.forget_answers(id);
        if let Some(unit) = call.unit.as_ref().or(self.write.as_ref()) {
            unit.state.drop_call(id);
        }
        if matches!(end, CallEnd::Floating(_)) {
            tracing::warn!(call = id, "floating_promise: the call ended and left work behind; that work is cancelled");
        }
        let timer = &self.start.timer;
        // The runtime CPU only: the lease adds the charges that it sent, also those whose answers this engine dropped.
        let used = call.begun.cpu.map(|_| call.ran(timer.thread_cpu(), timer.now()));
        match self.start.kind {
            RuntimeKind::Shared { idle_runtimes, .. } => {
                if let Some(unit) = call.unit.take() {
                    // A runtime goes to the idle list only within its growth cap (`keep_after_call`). The GC there can
                    // queue a job of a `FinalizationRegistry`, so the test for a pending job comes after it.
                    let clean = matches!(end, CallEnd::Done { .. })
                        && !unit.job_failed.get()
                        && self.idle.len() < idle_runtimes
                        && unit.keep_after_call().await
                        && !unit.runtime.is_job_pending().await;
                    if clean {
                        self.idle.push(unit);
                    } else {
                        release(unit, "shared", &self.control).await;
                    }
                }
            }
            RuntimeKind::Write => {
                if let Some(reason) = recreation_reason(&end) {
                    let (first, calls) = self.dirty.unwrap_or((reason, 0));
                    self.dirty = Some((first, calls + 1));
                }
                if self.calls.is_empty() {
                    if let Some((reason, calls)) = self.dirty.take() {
                        self.recreate(reason, calls).await;
                    } else if let Some(unit) = &self.write
                        && !unit.keep_after_call().await
                    {
                        self.recreate("memory", 1).await;
                    }
                }
                // A runtime that stays loaded settles before the end goes out: the next session finds its slot ready.
                if self.calls.is_empty() && self.write.is_some() {
                    self.control.settle(Settle::Ready);
                }
            }
        }
        if let Some(cpu) = used {
            self.control.send(id, CallEvent::Used { cpu });
        }
        // The end goes out before the new load: the caller does not wait for it, and the load is not in its CPU time
        // (ruling 12).
        self.control.end(id, end);
        if self.start.kind == RuntimeKind::Write && self.write.is_none() && self.calls.is_empty() {
            // The slot takes no new session until this load ends; a load that fails is tried again by the take of the
            // slot (`prepare_write`), before the writer.
            if !self.control.stopping() {
                let _ = self.reload_write().await;
            }
            self.control.settle(if self.write.is_some() { Settle::Ready } else { Settle::LoadFailed });
        }
        Flow::Go
    }

    /// Loads the write runtime again for the take of a slot whose last load failed (`Settle::LoadFailed`): the session
    /// gets its lease after the load, so the load is not in the writer and not in a hook limit. True when the runtime
    /// is ready.
    async fn prepare_write(&mut self) -> bool {
        if self.start.kind != RuntimeKind::Write || !self.calls.is_empty() {
            return false;
        }
        // The slot is not settled while the load runs: a take that stops its wait (past the wait for a load) frees a
        // slot that no other session takes before the load ends.
        self.control.settle(Settle::Busy);
        if self.write.is_none() {
            let _ = self.reload_write().await;
        }
        let ready = self.write.is_some();
        self.control.settle(if ready { Settle::Ready } else { Settle::LoadFailed });
        ready
    }

    /// Throws the write runtime away (through the rule of the drop) and counts it. The new load comes after the end of
    /// the call is sent.
    async fn recreate(&mut self, reason: &'static str, calls: u64) {
        if let Some(unit) = self.write.take() {
            release(unit, "write", &self.control).await;
        }
        self.control.recreations.fetch_add(1, Ordering::SeqCst);
        tracing::warn!(kind = "write", reason, calls, "runtime_recreated: the runtime is made again with a new load");
    }

    /// The answer to a request: its promise is resolved in the runtime of its call, in a turn of the call. An answer
    /// for a call that ended, or for a request that is not open, is dropped.
    /// The `charge` (the CPU time of the serve) counts for the chain of the call before the turn, whose start checks the
    /// rest of the budget.
    async fn answer(&mut self, id: u64, request: u64, (text, bytes): (String, Option<::bytes::Bytes>), charge: Duration) -> Flow {
        self.control.took_answer(id, text.len().saturating_add(bytes.as_ref().map_or(0, ::bytes::Bytes::len)));
        self.charge(id, charge);
        // The answers of the call went over its memory limit while they waited (the M5 ruling): it ends `OutOfMemory`,
        // and its other answers are dropped.
        if self.control.is_over(id) && self.calls.contains_key(&id) {
            return self.finish(id, CallEnd::OutOfMemory).await;
        }
        let Some(unit) = self.unit_of(id).filter(|_| self.calls.contains_key(&id)) else {
            return Flow::Go;
        };
        if !unit.state.has_request(id, request) {
            return Flow::Go;
        }
        self.turn(id, Action::Resolve { request, text, bytes }).await
    }

    /// A cut: a call that waits for its start ends with no `Started`; a call that started ends at once.
    async fn cut(&mut self, id: u64) -> Flow {
        self.control.take_cut(id);
        if let Some(place) = self.waiting.iter().position(|begun| begun.id == id) {
            self.waiting.remove(place);
            self.control.end(id, CallEnd::Timeout(TimeoutOf::Call));
            return Flow::Go;
        }
        self.finish(id, CallEnd::Timeout(TimeoutOf::Call)).await
    }

    /// The end of the thread: each call that started ends (its channel drops), each call that waits drops, and each
    /// runtime goes through the rule of the drop.
    pub(crate) async fn stop(mut self) {
        let mut units = Vec::new();
        for (id, mut call) in std::mem::take(&mut self.calls) {
            if let Some(unit) = call.unit.take() {
                unit.state.drop_call(id);
                units.push(unit);
            } else if let Some(unit) = &self.write {
                unit.state.drop_call(id);
            }
            self.control.forget(id);
        }
        for begun in std::mem::take(&mut self.waiting) {
            self.control.forget(begun.id);
        }
        for unit in units {
            release(unit, "shared", &self.control).await;
        }
        for unit in std::mem::take(&mut self.idle) {
            release(unit, "shared", &self.control).await;
        }
        if let Some(unit) = self.write.take() {
            release(unit, "write", &self.control).await;
        }
    }

    /// After a panic: each call that started ends with `Recreated("panic")`. No JS runs, and no runtime is dropped.
    /// The channels stay until the thread dropped its mailbox, so that a caller that sees the disconnect gets
    /// `ThreadGone` from its next `begin`.
    pub(crate) fn after_panic(&self) {
        let mut ids: Vec<u64> = self.calls.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            self.control.send(id, CallEvent::Ended(CallEnd::Recreated("panic")));
        }
        self.control.drop_all_permits();
    }
}

/// The end of a counted call (on a write runtime, or with a CPU budget on a shared thread) that is past at `now` (on the
/// clock of the ends), at an edge of a turn: the deadline of the chain when it is past, else the CPU budget when its
/// `rest` is used up. A call past the two ends names the deadline (`call`), as the interrupt handler does, so a zero
/// limit has one reason (fix round 1 of Task 4 of g88).
pub(crate) fn past_end(rest: Option<Duration>, deadline: Instant, now: Instant) -> Option<TimeoutOf> {
    if deadline <= now {
        return Some(TimeoutOf::Call);
    }
    rest.is_some_and(|rest| rest.is_zero()).then_some(TimeoutOf::Cpu)
}

/// The end of a counted call that is past at the end of a turn (`past_end`), only for a call with a CPU
/// budget (`rest` is `Some`) whose turn did not end it already (`ended`: an interrupt fired, or the first step failed
/// with an error that JS cannot catch; that end is the call's). A call with no budget (the data step of a migration)
/// ends at its deadline in the interrupt handler only, as before the hook limits counted CPU time.
fn past_end_of_turn(rest: Option<Duration>, deadline: Instant, now: Instant, ended: bool) -> Option<TimeoutOf> {
    if ended || rest.is_none() {
        return None;
    }
    past_end(rest, deadline, now)
}

/// The end of the running turn or load that the watchdog reads (`Control::set_running`): the earlier of the end of the
/// turn (or the wall backstop of the load) and the deadline of the call.
/// It is never before `now`, the start of the turn: a deadline that was already past at the start is not a turn that
/// is stuck, so the watchdog gives it its full grace.
fn running_end(deadline: Instant, turn_end: Option<Instant>, now: Instant) -> Instant {
    turn_end.map_or(deadline, |end| end.min(deadline)).max(now)
}

/// The name of a kind for the log.
fn kind_name(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Write => "write",
        RuntimeKind::Shared { .. } => "shared",
    }
}

/// The reason to make a write runtime again after a call that ended with `end`; `None` for an end that leaves the
/// runtime as it is (a result, a throw).
fn recreation_reason(end: &CallEnd) -> Option<&'static str> {
    match end {
        CallEnd::Timeout(_) => Some("timeout"),
        CallEnd::OutOfMemory => Some("out_of_memory"),
        CallEnd::NeverEnds => Some("never_ends"),
        CallEnd::Floating(_) => Some("floating_promise"),
        CallEnd::Done { .. } | CallEnd::Thrown { .. } | CallEnd::LoadFailed(_) | CallEnd::Recreated(_) => None,
    }
}

#[cfg(test)]
mod table_key_tests {
    use ferrobase_data::PackageName;

    use super::{TableKey, canonical};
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

    /// RT9: the canonical text, and so the hash of a table, differs for each field of a route that the load compares.
    #[test]
    fn the_canonical_text_differs_for_each_route_field() {
        let base = route();
        let variants: Vec<(&str, RawRegistration)> = vec![
            ("public", RawRegistration { public: Some(0.0), ..route() }),
            ("public none", RawRegistration { public: None, ..route() }),
            ("stream", RawRegistration { stream: Some(1.0), ..route() }),
            ("stream none", RawRegistration { stream: None, ..route() }),
            ("method", RawRegistration { method: Some("POST".to_string()), ..route() }),
            ("path", RawRegistration { path: Some("/b".to_string()), ..route() }),
            ("function", RawRegistration { function: false, ..route() }),
            ("package", RawRegistration { package: PackageName::parse("crm").unwrap(), ..route() }),
        ];
        for (field, other) in variants {
            assert_ne!(canonical(&base), canonical(&other), "{field}");
            assert_ne!(TableKey::of(std::slice::from_ref(&base)), TableKey::of(std::slice::from_ref(&other)), "{field}");
        }
        assert_eq!(canonical(&base), canonical(&route()));
        let nan = RawRegistration { public: Some(f64::NAN), ..route() };
        assert_eq!(canonical(&nan), canonical(&nan.clone()));
    }
}

#[cfg(test)]
mod interrupt_tests {
    use std::sync::{Arc, Mutex};

    use rquickjs::allocator::Allocator;

    use super::{Ends, Fired, interrupt};
    use crate::heap::{CountingAllocator, Heap};
    use crate::runtime::{Control, EngineCounts};

    /// A stop of the thread and a refusal of the heap in one turn: the stop wins, so the call does not end as an
    /// out-of-memory call and the thread ends.
    #[test]
    fn a_stop_wins_over_a_refusal() {
        let heap = Heap::new();
        heap.set_limit(0);
        assert!(CountingAllocator(heap.clone()).alloc(1).is_null());
        assert!(heap.refused());
        let control: Arc<Control> = Arc::new(Control::new(1, EngineCounts::new()));
        control.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let ends = Mutex::new(Ends::default());
        assert!(interrupt(&ends, &heap, &control, &ferrobase_data::SystemTimer));
        assert_eq!(ends.into_inner().unwrap().fired, Some(Fired::Stop));
    }
}

#[cfg(test)]
mod hold_gate_tests {
    use super::HoldGate;

    /// Review Focus 8 (G107, ruling R16): a hold holds the starts back; two holds one after the other let one call start
    /// between them; a hold after a start holds at once. The holds are serials (`Control::writer_hold`).
    #[test]
    fn one_call_starts_between_two_holds() {
        let mut gate = HoldGate::default();
        assert!(gate.pick(None), "no hold: a call starts");
        gate.note_start();
        assert!(!gate.pick(Some(1)), "the first hold holds the starts back");
        assert!(!gate.pick(Some(1)));
        assert!(gate.pick(Some(2)), "a new hold right after the first: one call starts first");
        gate.note_start();
        assert!(!gate.pick(Some(2)), "then the new hold holds the starts back");
        assert!(gate.pick(None));
        gate.note_start();
        assert!(!gate.pick(Some(3)), "a call started since the last hold: the new hold holds at once");
    }

    /// Fix round 1: the gate only decides; a start counts when it happens (`note_start`). A pick that found no room for
    /// the call does not use up the one start between two holds.
    #[test]
    fn a_start_with_no_room_does_not_use_up_the_start_between_two_holds() {
        let mut gate = HoldGate::default();
        assert!(!gate.pick(Some(1)), "the first hold holds the starts back");
        assert!(gate.pick(Some(2)), "a new hold: one call may start");
        assert!(gate.pick(Some(2)), "it found no room and did not start: it still may");
        gate.note_start();
        assert!(!gate.pick(Some(2)), "it started: the hold holds the starts back");
        assert!(gate.pick(None), "no hold: a call may start");
        assert!(gate.pick(Some(3)), "no call started since the last hold (no room): one call may start first");
    }
}

#[cfg(test)]
mod turn_end_tests {
    use std::time::{Duration, Instant};

    use super::{past_end_of_turn, running_end};
    use crate::TimeoutOf;

    /// G105 (a): the watchdog abandons a thread at the end of its turn plus the grace. A deadline that was past before
    /// the turn started is not a turn that is stuck: the end that the watchdog reads is never before the start.
    #[test]
    fn the_end_that_the_watchdog_reads_is_never_before_the_start_of_the_turn() {
        let now = Instant::now();
        let past = now - Duration::from_secs(5);
        assert_eq!(running_end(past, None, now), now);
        assert_eq!(running_end(past, Some(now + Duration::from_secs(1)), now), now);
        assert_eq!(running_end(now + Duration::from_secs(9), Some(now + Duration::from_secs(1)), now), now + Duration::from_secs(1));
    }

    /// Final review item 4: a turn that ended its call by itself (a step that failed with an error that JS cannot catch,
    /// or an interrupt) keeps that end past the deadline; only a turn that did not end its call ends at the deadline.
    /// A runtime test cannot reach the failed step past a deadline: the entry function is async, so a throw of a hook
    /// is a rejection, not a failed step.
    #[test]
    fn a_turn_that_ended_its_call_keeps_its_end_past_the_deadline() {
        let (now, hour) = (Instant::now(), Duration::from_secs(3600));
        assert_eq!(past_end_of_turn(Some(hour), now, now, true), None);
        assert_eq!(past_end_of_turn(Some(Duration::ZERO), now, now, true), None);
        assert_eq!(past_end_of_turn(Some(hour), now, now, false), Some(TimeoutOf::Call));
        assert_eq!(past_end_of_turn(Some(Duration::ZERO), now + hour, now, false), Some(TimeoutOf::Cpu));
    }

    /// Fix round 1 of Task 4 of g88: a call past its deadline and its CPU budget ends `call`, the reason of the
    /// interrupt handler, so a zero limit has one reason.
    #[test]
    fn a_call_past_its_deadline_and_its_cpu_budget_ends_call() {
        let now = Instant::now();
        assert_eq!(past_end_of_turn(Some(Duration::ZERO), now, now, false), Some(TimeoutOf::Call));
    }

    /// Final review item 4: a call with no CPU budget (the data step of a migration) gets no check at the end of a turn.
    #[test]
    fn a_call_with_no_cpu_budget_gets_no_check_at_the_end_of_a_turn() {
        let now = Instant::now();
        assert_eq!(past_end_of_turn(None, now, now, false), None);
    }
}

#[cfg(test)]
mod load_meter_tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use ferrobase_data::HookTimer;

    use super::LoadMeter;

    /// A clock whose wall time the test moves and whose thread CPU clock cannot be read.
    struct NoCpu {
        base: Instant,
        wall: Mutex<Duration>,
    }

    impl HookTimer for NoCpu {
        fn now(&self) -> Instant {
            self.base + *self.wall.lock().unwrap()
        }

        fn thread_cpu(&self) -> Option<Duration> {
            None
        }
    }

    /// Review item I3 of Task 6, ruling 4: when the thread CPU clock cannot be read, the CPU limit of a load counts
    /// wall time (fail closed). The load is past at `limit` of wall time, before the wall backstop of two limits.
    #[test]
    fn a_load_whose_cpu_clock_cannot_be_read_ends_at_its_limit_of_wall_time() {
        let limit = Duration::from_millis(10);
        let timer = NoCpu { base: Instant::now(), wall: Mutex::new(Duration::ZERO) };
        let meter = LoadMeter::start(limit, &timer, false);
        *timer.wall.lock().unwrap() = limit - Duration::from_nanos(1);
        assert!(!meter.past(&timer));
        *timer.wall.lock().unwrap() = limit;
        assert!(meter.past(&timer));
    }
}

#[cfg(test)]
mod meter_tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use ferrobase_data::HookTimer;

    use super::{Clocks, Meter};

    /// A clock whose wall time and thread CPU time the test moves; with `cpu` false its CPU clock cannot be read.
    struct Fake {
        base: Instant,
        clocks: Mutex<(Duration, Duration)>,
        cpu: bool,
    }

    impl Fake {
        fn new(cpu: bool) -> Fake {
            Fake { base: Instant::now(), clocks: Mutex::new((Duration::ZERO, Duration::ZERO)), cpu }
        }

        /// Time on the CPU: the wall clock and the CPU clock move.
        fn run(&self, by: Duration) {
            let mut clocks = self.clocks.lock().unwrap();
            clocks.0 += by;
            clocks.1 += by;
        }

        /// Time off the CPU: only the wall clock moves.
        fn wait(&self, by: Duration) {
            self.clocks.lock().unwrap().0 += by;
        }

        fn clocks(&self) -> Clocks {
            Clocks { cpu: self.thread_cpu(), wall: self.now() }
        }
    }

    impl HookTimer for Fake {
        fn now(&self) -> Instant {
            self.base + self.clocks.lock().unwrap().0
        }

        fn thread_cpu(&self) -> Option<Duration> {
            self.cpu.then(|| self.clocks.lock().unwrap().1)
        }
    }

    /// Starts a turn of `meter` on a shared thread.
    fn turn(meter: Option<Meter>, timer: &Fake) -> Meter {
        Meter::at_turn(meter, timer.clocks(), true)
    }

    /// Ends a turn of `meter` on a shared thread.
    fn end(meter: Meter, timer: &Fake) -> Meter {
        meter.after_turn(timer.thread_cpu(), timer.now())
    }

    /// Ruling 14 of g88: on a shared thread each call counts only the CPU time of its own turns. A runs 5 s and 1 s, B
    /// 5 s and 1 s, interleaved: each used 6 s, though 11 s of thread CPU time passed from the first turn of A to its
    /// end. Mutation: the meter counts from the first turn (as on a write runtime) → A used 11 s.
    #[test]
    fn two_interleaved_calls_each_count_only_their_own_turns() {
        let timer = Fake::new(true);
        let mut a = turn(None, &timer);
        timer.run(Duration::from_secs(5));
        a = end(a, &timer);
        let mut b = turn(None, &timer);
        timer.run(Duration::from_secs(5));
        b = end(b, &timer);
        a = turn(Some(a), &timer);
        timer.run(Duration::from_secs(1));
        assert_eq!(a.ran(timer.thread_cpu(), timer.now()), Duration::from_secs(6), "inside the turn");
        a = end(a, &timer);
        b = turn(Some(b), &timer);
        timer.run(Duration::from_secs(1));
        b = end(b, &timer);
        // Time between the turns of a call does not count.
        timer.run(Duration::from_secs(7));
        assert_eq!(a.ran(timer.thread_cpu(), timer.now()), Duration::from_secs(6));
        assert_eq!(b.ran(timer.thread_cpu(), timer.now()), Duration::from_secs(6));
    }

    /// A turn that waits off the CPU adds no CPU time.
    #[test]
    fn a_turn_that_waits_off_the_cpu_adds_no_cpu_time() {
        let timer = Fake::new(true);
        let meter = turn(None, &timer);
        timer.wait(Duration::from_secs(15));
        timer.run(Duration::from_millis(1));
        assert_eq!(end(meter, &timer).ran(timer.thread_cpu(), timer.now()), Duration::from_millis(1));
    }

    /// Ruling 14 of g88, C5: when the thread CPU clock cannot be read, each turn counts its wall time (fail closed), and
    /// the time between two turns still does not count.
    #[test]
    fn an_unreadable_cpu_clock_counts_wall_time() {
        let timer = Fake::new(false);
        let mut meter = turn(None, &timer);
        timer.wait(Duration::from_secs(2));
        meter = end(meter, &timer);
        timer.wait(Duration::from_secs(10));
        meter = turn(Some(meter), &timer);
        timer.wait(Duration::from_secs(3));
        assert_eq!(meter.ran(timer.thread_cpu(), timer.now()), Duration::from_secs(5));
    }

    /// On a write runtime the meter keeps the clocks of the first turn: it counts the thread CPU time since then (the
    /// turns of the call and of its nested calls).
    #[test]
    fn a_write_runtime_counts_from_the_first_turn() {
        let timer = Fake::new(true);
        let meter = Meter::at_turn(None, timer.clocks(), false);
        timer.run(Duration::from_secs(2));
        let meter = Meter::at_turn(Some(meter), timer.clocks(), false);
        timer.run(Duration::from_secs(3));
        assert_eq!(meter.ran(timer.thread_cpu(), timer.now()), Duration::from_secs(5));
    }
}
