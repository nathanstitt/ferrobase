//! One runtime of server code on its own thread: the load of the bundle, the module `ferrobase:server`, the globals
//! of part 3a and the limits (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6.1, 6.7, 7.1, 7.2 and 7.4).
//!
//! The thread owns one QuickJS runtime, one context and a current-thread tokio runtime that drives the QuickJS job
//! queue. Other threads reach it only through its mailbox. Also here: the runtime of the thin slice's `HookRuntime`
//! and of `evaluate_pure` (`limited_runtime`, `CONSOLE`), until Task 14 removes `HookRuntime`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rquickjs::{
    ArrayBuffer, AsyncContext, AsyncRuntime, Ctx, Function, Module, Object, Persistent, Promise, Runtime, promise::PromiseState,
};
use tokio::sync::mpsc;

use crate::error::{Thrown, cut, describe};
use crate::{Bundle, LoadError, RawRegistration, RegistrationKind};

/// The memory limit of the runtime of `HookRuntime` and `evaluate_pure`.
pub(crate) const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// The longest text of one field of a log event of server code (`context`, `message`, `extra`): 8 KiB. Longer text is
/// cut.
pub const MAX_LOG_TEXT_BYTES: usize = 8 * 1024;

/// The log text that one run of server code (in this version: the load) can write: 1 MiB. Later log calls of the run
/// are dropped, and one `warn` event `log_budget_spent` says so.
pub const LOG_BUDGET_BYTES: usize = 1024 * 1024;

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

/// The time limit of a script of `RuntimeThread::eval_for_tests`.
#[cfg(feature = "test-support")]
const TEST_EVAL_LIMIT: Duration = Duration::from_secs(10);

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
    Eval { script: String, reply: std::sync::mpsc::Sender<Result<String, String>> },
    /// Calls a host function that panics, from JS.
    #[cfg(feature = "test-support")]
    PanicInHost { reply: std::sync::mpsc::Sender<Result<String, String>> },
}

/// One runtime on its own thread. Dropping it ends the thread.
///
/// The runtime and its context never leave the thread: each request is a message. A pool (Task 12) holds the
/// runtime threads; `start` gives the raw registration table of the load for `Registrations::check`.
pub struct RuntimeThread {
    mailbox: Option<mpsc::UnboundedSender<Message>>,
    thread: Option<JoinHandle<()>>,
    #[cfg(feature = "test-support")]
    ended: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl RuntimeThread {
    /// Starts a thread, loads `bundle` in a new runtime on it, and returns the thread with the raw registration table
    /// of the load. A load that fails ends the thread before this function returns, so its runtime is dropped.
    ///
    /// # Errors
    ///
    /// The bundle does not parse, throws or rejects (`LoadError::Bundle`), awaits a promise that nothing resolves
    /// (`LoadError::Bundle`), runs past `settings.load_limit` (`LoadError::Timeout`) or past `settings.memory_bytes`
    /// (`LoadError::MemoryLimit`); the module `ferrobase:server` fails (`LoadError::Glue`); QuickJS fails
    /// (`LoadError::Engine`); or the thread does not start or ends (`LoadError::Thread`).
    pub fn start(bundle: &Bundle, settings: &RuntimeSettings) -> Result<(RuntimeThread, Vec<RawRegistration>), LoadError> {
        let (mailbox, inbox) = mpsc::unbounded_channel();
        let (loaded, load_result) = std::sync::mpsc::sync_channel(1);
        let code = bundle.code.clone();
        let settings = *settings;
        // The events of server code go to the subscriber of the thread that starts the runtime.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        #[cfg(feature = "test-support")]
        let (ended_sender, ended) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("ferrobase-js".to_string())
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || {
                #[cfg(feature = "test-support")]
                let _ended = ended_sender;
                let _dispatch = tracing::dispatcher::set_default(&dispatch);
                serve(&code, settings, inbox, &loaded);
            })
            .map_err(|error| LoadError::Thread(error.to_string()))?;
        let runtime = RuntimeThread {
            mailbox: Some(mailbox),
            thread: Some(thread),
            #[cfg(feature = "test-support")]
            ended: Mutex::new(Some(ended)),
        };
        match load_result.recv() {
            Ok(Ok(raw)) => Ok((runtime, raw)),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(LoadError::Thread("the runtime thread ended before its load ended".to_string())),
        }
    }

    /// Evaluates `script` as a global script on the runtime, runs the jobs that it leaves, and gives its value as
    /// text; a promise gives the value that it resolves to. The error is the text of the thrown value.
    ///
    /// # Errors
    ///
    /// The script throws or rejects, or the thread ended.
    #[cfg(feature = "test-support")]
    pub fn eval_for_tests(&self, script: &str) -> Result<String, String> {
        let (reply, answer) = std::sync::mpsc::channel();
        self.send(Message::Eval { script: script.to_string(), reply })?;
        answer.recv().map_err(|_| "the runtime thread ended".to_string())?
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
        answer.recv().map_err(|_| "the runtime thread ended".to_string())?
    }

    /// A channel that disconnects when the thread returns; `None` after the first call.
    #[cfg(feature = "test-support")]
    pub fn ended_for_tests(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        self.ended.lock().ok().and_then(|mut ended| ended.take())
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
            // A thread that ended already has no receiver; the join below then returns at once.
            let _ = mailbox.send(Message::Stop);
        }
        if let Some(thread) = self.thread.take() {
            // A thread that panicked gives its panic here; the panic was already printed, and the runtime is gone.
            let _ = thread.join();
        }
    }
}

/// The body of a runtime thread: the load, then the mailbox until `Stop` or until the owner is dropped.
fn serve(
    code: &str,
    settings: RuntimeSettings,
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
        let engine = match Engine::load(code, &settings).await {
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
    /// The bytes of log text of the run.
    logged: Cell<usize>,
    /// True when the log budget of the run is spent.
    spent: Cell<bool>,
}

impl State {
    /// The native `register`: the index of the registration, or -1 when the table is closed.
    #[expect(clippy::too_many_arguments, reason = "the native function takes the arguments of the JS call, one each")]
    fn register(
        &self,
        kind: &str,
        collection: Option<String>,
        operation: Option<String>,
        job: Option<String>,
        attempts: Option<f64>,
        function: bool,
        position: String,
    ) -> rquickjs::Result<i64> {
        if !self.open.get() {
            return Ok(-1);
        }
        let kind = RegistrationKind::of_name(kind).ok_or_else(|| native_error("register", "an unknown registration kind"))?;
        let mut raw = self.raw.borrow_mut();
        let index = i64::try_from(raw.len()).map_err(|_| native_error("register", "too many registrations"))?;
        raw.push(RawRegistration { kind, collection, operation, job, attempts, function, position });
        Ok(index)
    }

    /// The native `log`: one event with the target `ferrobase::server_code`, inside the log budget of the run.
    fn log(&self, level: &str, context: String, message: String, extra: Option<String>) -> rquickjs::Result<()> {
        let context = cut(context, MAX_LOG_TEXT_BYTES);
        let message = cut(message, MAX_LOG_TEXT_BYTES);
        let extra = extra.map(|extra| cut(extra, MAX_LOG_TEXT_BYTES));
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
fn set_natives(ctx: &Ctx<'_>, state: &Rc<State>) -> rquickjs::Result<()> {
    let natives = Object::new(ctx.clone())?;
    let registrations = state.clone();
    natives.set(
        "register",
        Function::new(
            ctx.clone(),
            move |kind: String,
                  collection: Option<String>,
                  operation: Option<String>,
                  job: Option<String>,
                  attempts: Option<f64>,
                  function: bool,
                  position: String| { registrations.register(&kind, collection, operation, job, attempts, function, position) },
        )?,
    )?;
    let log = state.clone();
    natives.set(
        "log",
        Function::new(ctx.clone(), move |level: String, context: String, message: String, extra: Option<String>| {
            log.log(&level, context, message, extra)
        })?,
    )?;
    natives.set("randomBytes", Function::new(ctx.clone(), random_bytes)?)?;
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
    async fn load(code: &str, settings: &RuntimeSettings) -> Result<(Engine, Vec<RawRegistration>), LoadError> {
        let runtime = AsyncRuntime::new()?;
        runtime.set_memory_limit(settings.memory_bytes).await;
        runtime.set_max_stack_size(JS_STACK_BYTES).await;
        let deadlines = Arc::new(Mutex::new(Deadlines::default()));
        let handler = deadlines.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || interrupt(&handler)))).await;
        let context = AsyncContext::full(&runtime).await?;
        let engine = Engine { runtime, context, deadlines, state: Rc::new(State::default()) };
        let id = engine.arm(settings.load_limit)?;
        engine.state.open.set(true);
        let evaluated = engine.evaluate(code, settings.memory_bytes).await;
        engine.state.open.set(false);
        engine.disarm(id)?;
        if engine.take_fired()? {
            return Err(LoadError::Timeout(settings.load_limit));
        }
        evaluated?;
        let raw = engine.state.raw.take();
        Ok((engine, raw))
    }

    /// Evaluates `ferrobase:server` and the entry module, and runs the jobs until none is left.
    async fn evaluate(&self, code: &str, memory: usize) -> Result<(), LoadError> {
        let loading = self
            .context
            .with(|ctx| -> Result<Loading, LoadError> {
                set_natives(&ctx, &self.state)?;
                let (_, module) = Module::declare(ctx.clone(), MODULE, SERVER_MODULE)
                    .and_then(Module::eval)
                    .map_err(|error| LoadError::Glue(describe(&ctx, error)))?;
                let module = Persistent::save(&ctx, module);
                let (_, entry) = Module::declare(ctx.clone(), ENTRY, code)
                    .and_then(Module::eval)
                    .map_err(|error| load_error(Thrown::with_stack(&ctx, error), memory))?;
                Ok(Loading { module, entry: Persistent::save(&ctx, entry) })
            })
            .await?;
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
                    PromiseState::Resolved => Ok(()),
                    PromiseState::Pending => Err(LoadError::Bundle(NEVER_RESOLVES.to_string())),
                    PromiseState::Rejected => match entry.result::<rquickjs::Value>() {
                        Some(Err(error)) => Err(load_error(Thrown::with_stack(&ctx, error), memory)),
                        _ => Err(LoadError::Bundle("the entry module was rejected with no reason".to_string())),
                    },
                }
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
            Message::Eval { script, reply } => {
                let _ = reply.send(self.eval(&script).await);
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
    async fn eval(&self, script: &str) -> Result<String, String> {
        let id = self.arm(TEST_EVAL_LIMIT).map_err(|error| error.to_string())?;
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
            .with(|ctx| -> Result<rquickjs::Persistent<rquickjs::Value<'static>>, String> {
                let value: rquickjs::Value = ctx.eval(script).map_err(|error| thrown_text(Thrown::with_stack(&ctx, error)))?;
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
                match promise.result::<rquickjs::Value>() {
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
fn text_of(value: rquickjs::Value<'_>) -> Result<String, String> {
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
