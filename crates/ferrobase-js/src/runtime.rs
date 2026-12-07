//! One runtime of server code on its own thread: the load of the bundle, the module `ferrobase:server`, the globals
//! of part 3a and the limits (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6.1, 6.7, 7.1, 7.2 and 7.4).
//!
//! The thread owns one QuickJS runtime, one context and a current-thread tokio runtime that drives the QuickJS job
//! queue. Other threads reach it only through its mailbox, and never wait for it without a bound. Also here: the
//! runtime of the thin slice's `HookRuntime` and of `evaluate_pure` (`limited_runtime`, `CONSOLE`), until Task 14
//! removes `HookRuntime`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ferrobase_data::{HookTimer, SystemTimer};
use rquickjs::{
    ArrayBuffer, AsyncContext, AsyncRuntime, Ctx, Function, Module, Object, Persistent, Promise, Runtime, Value, promise::PromiseState,
};
use tokio::sync::mpsc;

use crate::error::{Thrown, cut, describe, escape_control};
use crate::table::{MAX_ADDRESS_BYTES, MAX_JOB_NAME_BYTES, MAX_OPERATION_BYTES, MAX_POSITION_BYTES, MAX_REGISTRATIONS};
use crate::{Bundle, LoadError, RawRegistration, RegistrationKind};

/// The memory limit of the runtime of `HookRuntime` and `evaluate_pure`.
pub(crate) const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// The longest text of one field of a log event of server code (`context`, `message`, `extra`): 8 KiB, after the
/// escape of its control characters. Longer text is cut.
pub const MAX_LOG_TEXT_BYTES: usize = 8 * 1024;

/// The log text that one run of server code (in this version: the load) can write: 1 MiB. Later log calls of the run
/// are dropped, and one `warn` event `log_budget_spent` says so.
pub const LOG_BUDGET_BYTES: usize = 1024 * 1024;

/// The time that the host waits for a runtime thread past its own limit: for the reply of a load after the load
/// limit, and for the end of the thread after a stop. A thread that does not answer in this time is abandoned.
pub const THREAD_GRACE: Duration = Duration::from_secs(2);

/// The stack that QuickJS lets JS use: 1 MiB. A deeper recursion throws `RangeError`.
const JS_STACK_BYTES: usize = 1024 * 1024;

/// The stack of a runtime thread. It is larger than `JS_STACK_BYTES`, so that the frames of QuickJS and of the
/// native functions above the limit of JS fit.
const THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// The name of the entry module in each message and stack frame. It is never a path of the host.
const ENTRY: &str = "server/index.js";

/// The name of the module that Rust declares.
const MODULE: &str = "ferrobase:server";

/// The JS half of `ferrobase:server`.
const SERVER_MODULE: &str = include_str!("server_module.js");

/// The message of a load whose entry module waits for a promise that nothing can resolve (spec 7.2).
const NEVER_RESOLVES: &str = "the entry module awaits a promise that nothing resolves";

/// The longest text of the `kind` and `tooLong` fields of a registration record of `server_module.js`.
const MAX_FIELD_NAME_BYTES: usize = 16;

/// The runtime threads that the host abandoned in this process (see [`abandoned_threads`]).
static ABANDONED: AtomicUsize = AtomicUsize::new(0);

/// The number of runtime threads that this process abandoned: a load or a stop that did not answer in its limit plus
/// [`THREAD_GRACE`]. Each one keeps one core busy until the process ends (see [`RuntimeThread`]).
#[must_use]
pub fn abandoned_threads() -> usize {
    ABANDONED.load(Ordering::SeqCst)
}

/// The limits of one runtime (spec section 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeSettings {
    /// The memory limit of the runtime, in bytes: 128 MiB by default.
    pub memory_bytes: usize,
    /// The time that the load of the bundle can take: 5 s by default.
    pub load_limit: Duration,
}

impl Default for RuntimeSettings {
    fn default() -> RuntimeSettings {
        RuntimeSettings { memory_bytes: 128 * 1024 * 1024, load_limit: Duration::from_secs(5) }
    }
}

/// What the owner of a runtime thread sends to it.
enum Message {
    /// Ends the thread.
    Stop,
    /// Evaluates a script and replies with its value as text, or the text of its error.
    #[cfg(feature = "test-support")]
    Eval { script: String, limit: Duration, reply: std::sync::mpsc::Sender<Result<String, String>> },
    /// Calls a host function that panics, from JS.
    #[cfg(feature = "test-support")]
    PanicInHost { reply: std::sync::mpsc::Sender<Result<String, String>> },
}

/// What a runtime thread does at the start of its load.
#[derive(Clone)]
struct Start {
    code: String,
    settings: RuntimeSettings,
    timer: Arc<dyn HookTimer>,
    /// False only for the tests of the native loops that the guards of `ferrobase:server` refuse.
    guards: bool,
}

/// One runtime on its own thread. Dropping it ends the thread.
///
/// The runtime and its context never leave the thread: each request is a message. A pool (Task 12) holds the
/// runtime threads; `start` gives the raw registration table of the load for `Registrations::check`.
///
/// The host never waits for the thread without a bound. Some native functions of QuickJS-ng run a loop in C that does
/// not call the interrupt handler (`ferrobase:server` refuses the known ones). When a load does not answer in its
/// limit plus [`THREAD_GRACE`], or the thread does not end in [`THREAD_GRACE`] after a stop, the host abandons the
/// thread: it does not join it, it logs the `error` event `runtime_thread_abandoned`, and [`abandoned_threads`] counts
/// it. An abandoned thread keeps one core busy, and holds its memory, until the process ends: only an interrupt poll
/// inside the engine's loop, or a runtime in a separate process, can end it.
pub struct RuntimeThread {
    mailbox: Option<mpsc::UnboundedSender<Message>>,
    thread: Option<JoinHandle<()>>,
    /// Disconnects when the thread returns.
    ended: std::sync::mpsc::Receiver<()>,
    #[cfg(feature = "test-support")]
    eval_limit: Duration,
    #[cfg(feature = "test-support")]
    ended_for_tests: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl RuntimeThread {
    /// Starts a thread, loads `bundle` in a new runtime on it, and returns the thread with the raw registration table
    /// of the load. A load that fails ends the thread before this function returns, so its runtime is dropped (or,
    /// when the thread does not answer, abandons it).
    ///
    /// # Errors
    ///
    /// The bundle does not parse, throws or rejects, leaves a rejection that it does not handle, or awaits a promise
    /// that nothing resolves (`LoadError::Bundle`); it runs past `settings.load_limit` (`LoadError::Timeout`), also in
    /// a native call that ends after the limit or that never ends (then the thread is abandoned); it runs past
    /// `settings.memory_bytes` (`LoadError::MemoryLimit`); it makes more than `MAX_REGISTRATIONS` registrations
    /// (`LoadError::Registration`); the module `ferrobase:server` fails (`LoadError::Glue`); QuickJS fails
    /// (`LoadError::Engine`); or the thread does not start or ends (`LoadError::Thread`).
    pub fn start(bundle: &Bundle, settings: &RuntimeSettings) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        RuntimeThread::start_with_timer(bundle, settings, Arc::new(SystemTimer))
    }

    /// As `start`, with the clock that measures the load: after the evaluation of the entry module and after the job
    /// drain, a load that `timer` gives as past the load limit fails with `LoadError::Timeout` (a long native call
    /// does not stop at the interrupt). The interrupt handler uses the real clock.
    ///
    /// # Errors
    ///
    /// As for `start`.
    pub fn start_with_timer(
        bundle: &Bundle,
        settings: &RuntimeSettings,
        timer: Arc<dyn HookTimer>,
    ) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        RuntimeThread::spawn(Start { code: bundle.code.clone(), settings: *settings, timer, guards: true })
    }

    /// As `start`, with no guards of the native loops (see `server_module.js`): for the tests of the native loops and
    /// of an abandoned thread only.
    ///
    /// # Errors
    ///
    /// As for `start`.
    #[cfg(feature = "test-support")]
    pub fn start_unguarded_for_tests(
        bundle: &Bundle,
        settings: &RuntimeSettings,
    ) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        RuntimeThread::spawn(Start { code: bundle.code.clone(), settings: *settings, timer: Arc::new(SystemTimer), guards: false })
    }

    fn spawn(start: Start) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        let (mailbox, inbox) = mpsc::unbounded_channel();
        let (loaded, load_result) = std::sync::mpsc::sync_channel(1);
        let (ended_sender, ended) = std::sync::mpsc::channel::<()>();
        #[cfg(feature = "test-support")]
        let (test_sender, test_ended) = std::sync::mpsc::channel::<()>();
        let settings = start.settings;
        // The events of server code go to the subscriber of the thread that starts the runtime.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let thread = std::thread::Builder::new()
            .name("ferrobase-js".to_string())
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || {
                let _ended = ended_sender;
                #[cfg(feature = "test-support")]
                let _test_ended = test_sender;
                let _dispatch = tracing::dispatcher::set_default(&dispatch);
                serve(start, inbox, &loaded);
            })
            .map_err(|error| LoadError::Thread(error.to_string()))?;
        let mut runtime = RuntimeThread {
            mailbox: Some(mailbox),
            thread: Some(thread),
            ended,
            #[cfg(feature = "test-support")]
            eval_limit: settings.load_limit,
            #[cfg(feature = "test-support")]
            ended_for_tests: Mutex::new(Some(test_ended)),
        };
        let answer = match settings.load_limit.checked_add(THREAD_GRACE) {
            Some(wait) => load_result.recv_timeout(wait),
            // A limit too large for a `Duration` is a limit that never comes.
            None => load_result.recv().map_err(|_| RecvTimeoutError::Disconnected),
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

    /// Gives up the thread: it is not joined, and nothing is sent to it again.
    fn abandon(&mut self, during: &'static str) {
        self.mailbox = None;
        self.thread = None;
        let abandoned = ABANDONED.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::error!(
            during,
            abandoned,
            "runtime_thread_abandoned: the runtime thread did not answer in its limit; it keeps one core busy until the process ends"
        );
    }

    /// Evaluates `script` as a global script on the runtime, under the load limit of the runtime, runs the jobs that
    /// it leaves, and gives its value as text; a promise gives the value that it resolves to. The error is the text of
    /// the thrown value. The wait for the answer has the limit plus [`THREAD_GRACE`].
    ///
    /// # Errors
    ///
    /// The script throws or rejects, the thread does not answer in time, or the thread ended.
    #[cfg(feature = "test-support")]
    pub fn eval_for_tests(&self, script: &str) -> Result<String, String> {
        let (reply, answer) = std::sync::mpsc::channel();
        self.send(Message::Eval { script: script.to_string(), limit: self.eval_limit, reply })?;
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
        self.send(Message::PanicInHost { reply })?;
        answer.recv_timeout(THREAD_GRACE).map_err(|error| format!("the runtime thread did not answer: {error}"))?
    }

    /// A channel that disconnects when the thread returns; `None` after the first call.
    #[cfg(feature = "test-support")]
    pub fn ended_for_tests(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        self.ended_for_tests.lock().ok().and_then(|mut ended| ended.take())
    }

    #[cfg(feature = "test-support")]
    fn send(&self, message: Message) -> Result<(), String> {
        let sent = self.mailbox.as_ref().is_some_and(|mailbox| mailbox.send(message).is_ok());
        if sent { Ok(()) } else { Err("the runtime thread ended".to_string()) }
    }
}

impl Drop for RuntimeThread {
    fn drop(&mut self) {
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

/// The body of a runtime thread: the load, then the mailbox until `Stop` or until the owner is dropped.
fn serve(
    start: Start,
    mut inbox: mpsc::UnboundedReceiver<Message>,
    loaded: &std::sync::mpsc::SyncSender<Result<Vec<RawRegistration>, LoadError>>,
) {
    let tokio = match tokio::runtime::Builder::new_current_thread().build() {
        Ok(tokio) => tokio,
        Err(error) => {
            let _ = loaded.send(Err(LoadError::Thread(error.to_string())));
            return;
        }
    };
    tokio.block_on(async move {
        let engine = match Engine::load(&start).await {
            Ok((engine, raw)) => {
                if loaded.send(Ok(raw)).is_err() {
                    return;
                }
                engine
            }
            Err(error) => {
                let _ = loaded.send(Err(error));
                return;
            }
        };
        // The runtime lives until its owner stops the thread or is dropped.
        while let Some(message) = inbox.recv().await {
            if !engine.handle(message).await {
                break;
            }
        }
    });
}

/// The deadlines of the JS that runs now. The interrupt handler stops JS when one of them is past.
#[derive(Default)]
struct Deadlines {
    active: Vec<(u64, Instant)>,
    next: u64,
    /// True when the handler stopped JS at a deadline since the last `take_fired`.
    fired: bool,
}

/// The interrupt handler: true (stop) when a deadline is past. A poisoned lock stops JS.
fn interrupt(deadlines: &Mutex<Deadlines>) -> bool {
    let Ok(mut deadlines) = deadlines.lock() else {
        return true;
    };
    let now = Instant::now();
    let past = deadlines.active.iter().any(|(_, at)| *at <= now);
    if past {
        deadlines.fired = true;
    }
    past
}

/// What the native functions of `ferrobase:server` share on the runtime thread.
#[derive(Default)]
struct State {
    /// True while the entry module loads: only then does a registration count.
    open: Cell<bool>,
    /// The registrations of the load, in the order of the calls.
    raw: RefCell<Vec<RawRegistration>>,
    /// The position of the first registration past `MAX_REGISTRATIONS`.
    too_many: RefCell<Option<String>>,
    /// The bytes of log text of the run.
    logged: Cell<usize>,
    /// True when the log budget of the run is spent.
    spent: Cell<bool>,
    /// Promise rejections that nothing handles now: +1 for each one that QuickJS reports, -1 when it is handled later.
    unhandled: Cell<i64>,
    /// The reason of the last rejection that was not handled.
    rejection: RefCell<Option<String>>,
    /// True when a rejection that nothing handled was the out-of-memory error.
    out_of_memory: Cell<bool>,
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
    let converted = text.clone().to_cstring()?;
    let bytes = converted.as_bytes();
    if bytes.len() > limit {
        return Ok(Bounded::TooLong);
    }
    Ok(Bounded::Text(String::from_utf8_lossy(bytes).into_owned()))
}

/// The first `limit` bytes of the text `value` at most (a cut character becomes U+FFFD), with no copy of the rest.
fn cut_text(value: &Value<'_>, limit: usize) -> rquickjs::Result<Option<String>> {
    let Some(text) = value.as_string() else {
        return Ok(None);
    };
    let converted = text.clone().to_cstring()?;
    let bytes = converted.as_bytes();
    Ok(Some(String::from_utf8_lossy(&bytes[..bytes.len().min(limit)]).into_owned()))
}

/// The text of a field that must be a short text, or a native error.
fn field_text(record: &Object<'_>, name: &'static str) -> rquickjs::Result<String> {
    match bounded(&record.get::<_, Value>(name)?, MAX_FIELD_NAME_BYTES)? {
        Bounded::Text(text) => Ok(text),
        Bounded::Absent | Bounded::TooLong => Err(native_error("register", "a field of the registration record is not valid")),
    }
}

impl State {
    /// The native `register`: the index of the registration, -1 when the table is closed, -2 past
    /// `MAX_REGISTRATIONS`. The record is an object with no prototype that `server_module.js` makes, so each read is
    /// of an own data property.
    fn register(&self, record: &Object<'_>) -> rquickjs::Result<i64> {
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
        let job = text("job", MAX_JOB_NAME_BYTES)?;
        let attempts: Option<f64> = record.get::<_, Value>("attempts")?.as_number();
        let function = record.get::<_, Value>("function")?.as_bool().unwrap_or(false);
        let mut raw = self.raw.borrow_mut();
        let index = i64::try_from(raw.len()).map_err(|_| native_error("register", "too many registrations"))?;
        raw.push(RawRegistration { kind, collection, operation, job, attempts, function, position, too_long });
        Ok(index)
    }

    /// The native `log`: one event with the target `ferrobase::server_code`, inside the log budget of the run. Each
    /// text is cut, and its control characters are escaped, so that one call gives one line of the log.
    fn log(&self, level: &str, context: &Value<'_>, message: &Value<'_>, extra: &Value<'_>) -> rquickjs::Result<()> {
        let field = |value: &Value<'_>| -> rquickjs::Result<Option<String>> {
            Ok(cut_text(value, MAX_LOG_TEXT_BYTES)?.map(|text| escape_control(&text, MAX_LOG_TEXT_BYTES)))
        };
        let context = field(context)?.unwrap_or_default();
        let message = field(message)?.unwrap_or_default();
        let extra = field(extra)?;
        let size = context.len() + message.len() + extra.as_ref().map_or(0, String::len);
        let logged = self.logged.get().saturating_add(size);
        if logged > LOG_BUDGET_BYTES {
            if !self.spent.replace(true) {
                tracing::warn!(
                    budget = LOG_BUDGET_BYTES,
                    "log_budget_spent: the server code logged more text than the budget of one run; later log calls of the run are dropped"
                );
            }
            return Ok(());
        }
        self.logged.set(logged);
        let (context, message, extra) = (context.as_str(), message.as_str(), extra.as_deref());
        match level {
            "debug" => tracing::debug!(target: "ferrobase::server_code", context, message, extra),
            "info" => tracing::info!(target: "ferrobase::server_code", context, message, extra),
            "warn" => tracing::warn!(target: "ferrobase::server_code", context, message, extra),
            "error" => tracing::error!(target: "ferrobase::server_code", context, message, extra),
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
}

/// The static name of a field that `server_module.js` reports as too long.
fn too_long_name(name: &str) -> Option<&'static str> {
    match name {
        "collection" => Some("collection"),
        "operation" => Some("operation"),
        "job" => Some("job"),
        _ => None,
    }
}

fn native_error(function: &'static str, message: &str) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("ferrobase:server", function, message)
}

/// The native `randomBytes`: `count` random bytes from the operating system, at most 65,536.
fn random_bytes(ctx: Ctx<'_>, count: usize) -> rquickjs::Result<ArrayBuffer<'_>> {
    if count > 65536 {
        return Err(native_error("randomBytes", "more than 65536 bytes"));
    }
    let mut bytes = vec![0_u8; count];
    getrandom::fill(&mut bytes).map_err(|error| native_error("randomBytes", &error.to_string()))?;
    ArrayBuffer::new(ctx, bytes)
}

/// Sets the global `__ferrobaseNative`, which the module `ferrobase:server` takes and removes.
fn set_natives(ctx: &Ctx<'_>, state: &Rc<State>, guards: bool) -> rquickjs::Result<()> {
    let natives = Object::new(ctx.clone())?;
    let registrations = state.clone();
    natives.set("register", Function::new(ctx.clone(), move |record: Object<'_>| registrations.register(&record))?)?;
    let log = state.clone();
    natives.set(
        "log",
        Function::new(ctx.clone(), move |level: String, context: Value<'_>, message: Value<'_>, extra: Value<'_>| {
            log.log(&level, &context, &message, &extra)
        })?,
    )?;
    natives.set("randomBytes", Function::new(ctx.clone(), random_bytes)?)?;
    natives.set("isProxy", Function::new(ctx.clone(), |value: Value<'_>| value.is_proxy())?)?;
    natives.set("guards", guards)?;
    ctx.globals().set("__ferrobaseNative", natives)
}

/// The runtime, its context, the deadlines of its interrupt handler and the state of its native functions.
struct Engine {
    runtime: AsyncRuntime,
    context: AsyncContext,
    deadlines: Arc<Mutex<Deadlines>>,
    state: Rc<State>,
}

/// The two module promises of a load.
struct Loading {
    module: Persistent<Promise<'static>>,
    entry: Persistent<Promise<'static>>,
}

impl Engine {
    async fn load(start: &Start) -> Result<(Engine, Vec<RawRegistration>), LoadError> {
        let settings = &start.settings;
        let runtime = AsyncRuntime::new()?;
        runtime.set_memory_limit(settings.memory_bytes).await;
        runtime.set_max_stack_size(JS_STACK_BYTES).await;
        let deadlines = Arc::new(Mutex::new(Deadlines::default()));
        let handler = deadlines.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || interrupt(&handler)))).await;
        let state = Rc::new(State::default());
        let tracker = state.clone();
        runtime
            .set_host_promise_rejection_tracker(Some(Box::new(move |_ctx, _promise, reason, handled| {
                tracker.track_rejection(reason, handled);
            })))
            .await;
        let context = AsyncContext::full(&runtime).await?;
        let engine = Engine { runtime, context, deadlines, state };
        let started = start.timer.now();
        let past = || start.timer.now().saturating_duration_since(started) >= settings.load_limit;
        let id = engine.arm(settings.load_limit)?;
        engine.state.open.set(true);
        let result = async {
            let loading = engine.start_modules(&start.code, settings.memory_bytes, start.guards).await;
            // A native call does not stop at the interrupt; it can end after the deadline.
            if past() {
                return Err(LoadError::Timeout(settings.load_limit));
            }
            let settled = engine.settle(loading?, settings.memory_bytes).await;
            if past() {
                return Err(LoadError::Timeout(settings.load_limit));
            }
            settled
        }
        .await;
        engine.state.open.set(false);
        engine.disarm(id)?;
        if engine.take_fired()? || matches!(result, Err(LoadError::Timeout(_))) {
            return Err(LoadError::Timeout(settings.load_limit));
        }
        if let Some(position) = engine.state.too_many.take() {
            return Err(LoadError::Registration {
                message: format!("the bundle makes more than {MAX_REGISTRATIONS} registrations"),
                position,
            });
        }
        result?;
        let raw = engine.state.raw.take();
        Ok((engine, raw))
    }

    /// Evaluates `ferrobase:server` and the entry module (their synchronous parts).
    async fn start_modules(&self, code: &str, memory: usize, guards: bool) -> Result<Loading, LoadError> {
        self.context
            .with(|ctx| -> Result<Loading, LoadError> {
                set_natives(&ctx, &self.state, guards)?;
                let (_, module) = Module::declare(ctx.clone(), MODULE, SERVER_MODULE)
                    .and_then(Module::eval)
                    .map_err(|error| LoadError::Glue(describe(&ctx, error)))?;
                let module = Persistent::save(&ctx, module);
                let (_, entry) = Module::declare(ctx.clone(), ENTRY, code)
                    .and_then(Module::eval)
                    .map_err(|error| load_error(Thrown::with_stack(&ctx, error), memory))?;
                Ok(Loading { module, entry: Persistent::save(&ctx, entry) })
            })
            .await
    }

    /// Runs the jobs until none is left, and reads the end of the two modules, then the rejections that nothing
    /// handled.
    async fn settle(&self, loading: Loading, memory: usize) -> Result<(), LoadError> {
        let idle = self.runtime.idle().await;
        self.context
            .with(|ctx| -> Result<(), LoadError> {
                let module = loading.module.restore(&ctx)?;
                let entry = loading.entry.restore(&ctx)?;
                if let Err(job) = idle {
                    let thrown =
                        job.into_value(&ctx).map_or_else(|error| Thrown::Message(error.to_string()), |value| Thrown::read(value, true));
                    return Err(load_error(thrown, memory));
                }
                match module.state() {
                    PromiseState::Resolved => {}
                    PromiseState::Rejected | PromiseState::Pending => {
                        return Err(LoadError::Glue("the module ferrobase:server did not load".to_string()));
                    }
                }
                match entry.state() {
                    PromiseState::Resolved => {}
                    PromiseState::Pending => return Err(LoadError::Bundle(NEVER_RESOLVES.to_string())),
                    PromiseState::Rejected => {
                        return match entry.result::<Value>() {
                            Some(Err(error)) => Err(load_error(Thrown::with_stack(&ctx, error), memory)),
                            _ => Err(LoadError::Bundle("the entry module was rejected with no reason".to_string())),
                        };
                    }
                }
                if self.state.out_of_memory.get() {
                    return Err(LoadError::MemoryLimit { bytes: memory });
                }
                if self.state.unhandled.get() > 0 {
                    let reason = self.state.rejection.borrow().clone().unwrap_or_else(|| "no reason".to_string());
                    return Err(LoadError::Bundle(format!("a promise rejection was not handled during the load: {reason}")));
                }
                Ok(())
            })
            .await
    }

    /// Adds a deadline `limit` from now, and gives its id.
    fn arm(&self, limit: Duration) -> Result<u64, LoadError> {
        let mut deadlines = self.deadlines.lock().map_err(|_| LoadError::Poisoned)?;
        let id = deadlines.next;
        deadlines.next += 1;
        // A limit too large for the clock is a deadline that never comes.
        if let Some(at) = Instant::now().checked_add(limit) {
            deadlines.active.push((id, at));
        }
        Ok(id)
    }

    fn disarm(&self, id: u64) -> Result<(), LoadError> {
        let mut deadlines = self.deadlines.lock().map_err(|_| LoadError::Poisoned)?;
        deadlines.active.retain(|(active, _)| *active != id);
        Ok(())
    }

    /// True when the interrupt handler stopped JS at a deadline since the last call.
    fn take_fired(&self) -> Result<bool, LoadError> {
        let mut deadlines = self.deadlines.lock().map_err(|_| LoadError::Poisoned)?;
        Ok(std::mem::take(&mut deadlines.fired))
    }

    /// Serves one message of the mailbox; false when the thread must end.
    async fn handle(&self, message: Message) -> bool {
        match message {
            Message::Stop => false,
            #[cfg(feature = "test-support")]
            Message::Eval { script, limit, reply } => {
                let _ = reply.send(self.eval(&script, limit).await);
                true
            }
            #[cfg(feature = "test-support")]
            Message::PanicInHost { reply } => {
                let _ = reply.send(self.panic_in_host().await);
                true
            }
        }
    }

    #[cfg(feature = "test-support")]
    async fn eval(&self, script: &str, limit: Duration) -> Result<String, String> {
        let id = self.arm(limit).map_err(|error| error.to_string())?;
        let result = self.eval_and_settle(script).await;
        self.disarm(id).map_err(|error| error.to_string())?;
        if self.take_fired().map_err(|error| error.to_string())? {
            return Err("the script ran past its time limit".to_string());
        }
        result
    }

    #[cfg(feature = "test-support")]
    async fn eval_and_settle(&self, script: &str) -> Result<String, String> {
        let saved = self
            .context
            .with(|ctx| -> Result<Persistent<Value<'static>>, String> {
                let value: Value = ctx.eval(script).map_err(|error| thrown_text(Thrown::with_stack(&ctx, error)))?;
                Ok(Persistent::save(&ctx, value))
            })
            .await?;
        let idle = self.runtime.idle().await;
        self.context
            .with(|ctx| -> Result<String, String> {
                let value = saved.restore(&ctx).map_err(|error| error.to_string())?;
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
            .await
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

/// The text of a value of `eval_for_tests`.
#[cfg(feature = "test-support")]
fn text_of(value: Value<'_>) -> Result<String, String> {
    value.get::<rquickjs::Coerced<String>>().map(|text| text.0).map_err(|error| error.to_string())
}

#[cfg(feature = "test-support")]
fn thrown_text(thrown: Thrown) -> String {
    match thrown {
        Thrown::OutOfMemory => "out of memory".to_string(),
        Thrown::Message(message) => message,
    }
}

/// The load error of a thrown value of the server bundle.
fn load_error(thrown: Thrown, memory: usize) -> LoadError {
    match thrown {
        Thrown::OutOfMemory => LoadError::MemoryLimit { bytes: memory },
        Thrown::Message(message) => LoadError::Bundle(message),
    }
}

/// The deadline of the running script of `HookRuntime` or `evaluate_pure`, `None` when no script runs.
pub(crate) type Deadline = Arc<Mutex<Option<Instant>>>;

/// A runtime with the memory limit of `HookRuntime` and `evaluate_pure`, and an interrupt handler that stops a script
/// at the deadline and sets the flag, so that a timeout is told apart from a thrown error.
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

/// The console of `HookRuntime`. It turns every argument into text in JS so the native function takes one string and
/// cannot throw.
pub(crate) const CONSOLE: &str = r#"
(native) => {
    const text = (value) => {
        if (typeof value === 'string') return value
        try {
            const json = JSON.stringify(value)
            if (json !== undefined) return json
        } catch (e) {}
        try { return String(value) } catch (e) { return '[unprintable]' }
    }
    // A log call must never change a hook's result: the native call rejects strings that
    // are not valid UTF-8 (a lone surrogate), so every failure ends in a fixed ASCII line.
    const log = (...args) => {
        try {
            native(args.map(text).join(' '))
        } catch (e) {
            try { native('[unprintable log call]') } catch (e2) {}
        }
    }
    return { log }
}
"#;
