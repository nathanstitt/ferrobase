//! One runtime of the pool: an OS thread with a current-thread tokio runtime, one rquickjs `AsyncRuntime`
//! and its context, and a mailbox. Model (a) runs the calls of the mailbox one after the other; model (b)
//! runs each call as a task of the thread, so the calls take turns at each `await`.
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::Poll;
use std::time::{Duration, Instant};

use rquickjs::{AsyncContext, AsyncRuntime, Ctx, Function, Object, Value, prelude::Async, prelude::Opt};
use tokio::sync::oneshot;

use crate::writer::{Command, Counters, TxRequest};

/// The mailbox of a runtime thread.
pub type Mailbox = tokio::sync::mpsc::UnboundedSender<Job>;

/// The loop count of `hook_compute`: about 1 ms of JS on the measuring machine (`calibrate` gave 46,000 to
/// 48,000 loops for 0.9 ms in a release build).
pub const COMPUTE_COUNT: u32 = 52_000;

/// The server code of the harness, one script for both models. Each function is a kind of call.
const BUNDLE: &str = r"
globalThis.__calls = {
    hook_get: async (ctx) => { const row = await ctx.db.get(ctx.id); if (row != null) throw new Error('the id exists') },
    hook_empty: (ctx) => {},
    hook_compute: (ctx) => { let x = 0; for (let i = 0; i < __COMPUTE; i++) x = (x * 31 + i) | 0; globalThis.__sink = x },
    slow: async (ctx) => { await ctx.slow() },
    job: async (ctx) => { await ctx.sleep(20); await ctx.db.get(ctx.id) },
    cut_loop: async (ctx) => {
        // The loop starts when no call of this runtime has an earlier deadline, so that it runs to its own limit:
        // else the interrupt at an earlier deadline (a waiting hook's 100 ms) can stop it first, by chance.
        // The check and the loop are in one turn of the thread, so no call can come between them.
        while (!ctx.firstToEnd()) await ctx.untilFirstToEnd()
        for (;;) {}
    },
    cut_wait: async (ctx) => { await ctx.never() },
    cut_oom: () => { const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) },
    cut_never: async () => { await new Promise(() => {}) },
    gate_then_handle: async (ctx) => {
        await ctx.gate()
        try { await ctx.db.get(ctx.id, ctx.call) } catch (e) {}
        try { ctx.log('after the gate', ctx.call) } catch (e) {}
        try { await ctx.enqueue('job', ctx.call) } catch (e) {}
        __probe(ctx.call)
    },
    gate_then_global: async (ctx) => {
        await ctx.gate()
        try { await db.get(ctx.id, ctx.call) } catch (e) {}
        try { log('after the gate', ctx.call) } catch (e) {}
        __probe(ctx.call)
    },
    scope_get_gate_put: async (ctx) => {
        await ctx.db.get(ctx.id, ctx.call)
        await ctx.gate()
        try { await ctx.db.put(ctx.id + '-late', 'late', ctx.call) } catch (e) {}
        __probe(ctx.call)
    },
    scope_gate_then_throw: async (ctx) => { __probe(ctx.call); await ctx.gate(); throw new Error('the hook rejects the write') },
    other_global_put: async (ctx) => { await ctx.gate(); await db.put(ctx.id, 'from another call', ctx.call) },
    other_global_put_now: async (ctx) => {
        await ctx.gate()
        const put = db.put(ctx.id, 'from another call', ctx.call)
        __probe(ctx.call)
        await put
    },
    scope_probe_gate: async (ctx) => { __probe(ctx.call); await ctx.gate() },
    spin_until_gate: (ctx) => { __probe(ctx.call); while (!ctx.opened()) {} __probe(ctx.call) },
    probe_now: (ctx) => { __probe(ctx.call) },
    floating: (ctx) => {
        ctx.sleep(5).then(() => db.get(ctx.id, ctx.call)).catch(() => {}).finally(() => __probe(ctx.call))
    },
}
";

/// What the harness tells a runtime.
pub enum Job {
    /// A hook call that the writer sends; its result goes back on `tx` as `TxRequest::Done`.
    Hook(HookCall),
    /// A call that is not in the writer scope: a slow call, a job, a cut, a test call.
    Call(CallRequest),
    /// Gives the JS memory of the runtime now (model (b) answers while calls wait; model (a) after its call).
    Measure(oneshot::Sender<usize>),
    /// Ends the thread.
    Stop,
}

/// A hook call of the writer.
pub struct HookCall {
    /// The id of the call.
    pub call: u64,
    /// The function of `__calls`.
    pub kind: &'static str,
    /// The id of the row.
    pub id: String,
    /// The deadline of the call (the record limit).
    pub deadline: Instant,
    /// The channel of the open transaction.
    pub tx: mpsc::Sender<TxRequest>,
}

/// A call outside the writer scope.
pub struct CallRequest {
    /// The id of the call.
    pub call: u64,
    /// The function of `__calls`.
    pub kind: &'static str,
    /// The id of a row.
    pub id: String,
    /// The time limit of the call.
    pub limit: Duration,
    /// A gate that the test opens (`ctx.gate()`); no gate resolves at once.
    pub gate: Option<oneshot::Receiver<()>>,
    /// The result. A dropped sender means that the runtime was recreated while the call ran.
    pub done: oneshot::Sender<Outcome>,
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The function returned or its promise resolved.
    Ok,
    /// The function threw or its promise rejected.
    Thrown(String),
    /// The call passed its deadline: the interrupt handler stopped its JS, or the driver stopped the wait.
    Timeout,
    /// The runtime reached its memory limit.
    OutOfMemory,
    /// The call awaits a promise that nothing resolves (spec 7.3): pending with no job and no primitive call.
    Never,
    /// A job of the runtime failed while this call's future drove the job queue (model (b)): the error is
    /// not this call's.
    OtherJobFailed,
    /// The runtime was recreated while the call ran.
    Recreated,
}

/// The settings of one runtime thread.
#[derive(Clone)]
pub struct Settings {
    /// Model (b): the calls of the mailbox run at one time, as tasks of the thread.
    pub concurrent: bool,
    /// Model (b), candidate (i): an own context for each call. Else one context for the runtime.
    pub context_per_call: bool,
    /// The memory limit of the runtime.
    pub memory: usize,
    /// The wait of `ctx.slow()`.
    pub slow: Duration,
    /// The counters of the harness.
    pub counters: Arc<Counters>,
    /// The writer.
    pub writer: mpsc::Sender<Command>,
    /// The probe of the tests: `__probe(tag)` sends the tag.
    pub probe: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
    /// Counts the slow calls that wait now.
    pub slow_waiting: Arc<AtomicUsize>,
    /// Wakes a waiter when `slow_waiting` changes.
    pub slow_changed: Arc<tokio::sync::Notify>,
    /// The gates of the tests for calls that the writer starts, by row id: `ctx.gate()` of a hook takes its gate here.
    pub gates: Arc<Mutex<HashMap<String, oneshot::Receiver<()>>>>,
}

/// The handle of a runtime thread.
pub struct RuntimeThread {
    /// The mailbox.
    pub mailbox: Mailbox,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The number of recreations.
    pub recreations: Arc<AtomicUsize>,
}

impl RuntimeThread {
    /// Starts a runtime thread.
    pub fn start(index: usize, settings: Settings) -> Self {
        let (mailbox, jobs) = tokio::sync::mpsc::unbounded_channel();
        let recreations = Arc::new(AtomicUsize::new(0));
        let made = recreations.clone();
        let thread = std::thread::Builder::new()
            .name(format!("runtime-{index}"))
            .stack_size(1 << 20)
            .spawn(move || {
                let tokio = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
                let local = tokio::task::LocalSet::new();
                local.block_on(&tokio, serve(settings, jobs, made));
            })
            .unwrap();
        Self { mailbox, thread: Some(thread), recreations }
    }
}

impl Drop for RuntimeThread {
    fn drop(&mut self) {
        let _ = self.mailbox.send(Job::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The deadlines of the active calls of a runtime, and the call whose deadline the handler saw past.
#[derive(Default)]
struct Deadlines {
    active: Vec<(u64, Instant)>,
    fired: Option<u64>,
    /// Wakes each waiter of `ctx.untilFirstToEnd()` when a call leaves `active`.
    left: Arc<tokio::sync::Notify>,
}

/// A runtime and its shared context.
struct Engine {
    runtime: AsyncRuntime,
    context: AsyncContext,
    state: Rc<RefCell<ContextState>>,
    deadlines: Arc<Mutex<Deadlines>>,
}

/// What the globals of one context (`db`, `log`) believe about the current call: the call that last
/// started in this context, and its open transaction. With one call for each context (model (a), and
/// model (b) candidate (i)) it is right. With many calls in one context (model (b) candidate (ii)) it is the
/// last call that started, which is not always the caller.
#[derive(Default)]
struct ContextState {
    call: Option<u64>,
    tx: Option<mpsc::Sender<TxRequest>>,
    cancel: Option<Arc<AtomicBool>>,
}

fn fail(message: &str) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("harness", "primitive", message)
}

/// Where a primitive call goes: the open transaction of its call, or the writer as its own command.
#[derive(Clone)]
struct Route {
    cancel: Option<Arc<AtomicBool>>,
    tx: Option<mpsc::Sender<TxRequest>>,
    counters: Arc<Counters>,
    writer: mpsc::Sender<Command>,
}

impl Route {
    /// The check of each primitive: a cut call makes no request.
    fn refused(&self) -> bool {
        let cut = self.cancel.as_ref().is_some_and(|cancel| cancel.load(Ordering::SeqCst));
        if cut {
            self.counters.refused.fetch_add(1, Ordering::SeqCst);
        }
        cut
    }

    async fn get(&self, id: String, tag: u64) -> rquickjs::Result<Option<String>> {
        if self.refused() {
            return Err(fail("the call was cut"));
        }
        let (reply, answer) = oneshot::channel();
        let sent = match &self.tx {
            Some(tx) => tx.send(TxRequest::Get { tag, id, reply }).is_ok(),
            None => self.writer.send(Command::Get { tag, id, reply }).is_ok(),
        };
        if !sent {
            return Err(fail("the transaction is closed"));
        }
        answer.await.map_err(|_| fail("no answer"))?.map_err(|e| fail(&e))
    }

    async fn put(&self, id: String, title: String, tag: u64) -> rquickjs::Result<()> {
        if self.refused() {
            return Err(fail("the call was cut"));
        }
        let (reply, answer) = oneshot::channel();
        let sent = match &self.tx {
            Some(tx) => tx.send(TxRequest::Put { tag, id, title, reply }).is_ok(),
            None => self.writer.send(Command::Put { tag, id, title, reply }).is_ok(),
        };
        if !sent {
            return Err(fail("the transaction is closed"));
        }
        answer.await.map_err(|_| fail("no answer"))?.map_err(|e| fail(&e))
    }

    fn log(&self, tag: u64) -> rquickjs::Result<()> {
        if self.refused() {
            return Err(fail("the call was cut"));
        }
        if self.counters.is_cut(tag) {
            self.counters.log_after_cut.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn enqueue(&self, tag: u64) -> rquickjs::Result<()> {
        if self.refused() {
            return Err(fail("the call was cut"));
        }
        if self.counters.is_cut(tag) {
            self.counters.enqueue_after_cut.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

fn tag(value: Opt<i64>) -> u64 {
    value.0.and_then(|v| u64::try_from(v).ok()).unwrap_or(0)
}

/// The object `db` with `get` and `put` on `route`. `route` gives the route at the time of each call.
fn db_object<'js>(ctx: &Ctx<'js>, route: Rc<dyn Fn() -> Route>) -> rquickjs::Result<Object<'js>> {
    let db = Object::new(ctx.clone())?;
    let for_get = route.clone();
    db.set(
        "get",
        Function::new(
            ctx.clone(),
            Async(move |id: String, t: Opt<i64>| {
                let route = for_get();
                async move { route.get(id, tag(t)).await }
            }),
        )?,
    )?;
    db.set(
        "put",
        Function::new(
            ctx.clone(),
            Async(move |id: String, title: String, t: Opt<i64>| {
                let route = route();
                async move { route.put(id, title, tag(t)).await }
            }),
        )?,
    )?;
    Ok(db)
}

/// Makes a context with the globals and the bundle. The globals `db` and `log` read `state`.
/// In model (b) the load of the bundle can fail: the interrupt handler stops any JS of the runtime once the
/// deadline of another call has passed, until that call's task removes its deadline.
async fn new_context(runtime: &AsyncRuntime, settings: &Settings, state: &Rc<RefCell<ContextState>>) -> Result<AsyncContext, Outcome> {
    let context = AsyncContext::full(runtime).await.unwrap();
    let global_route = {
        let state = state.clone();
        let (counters, writer) = (settings.counters.clone(), settings.writer.clone());
        Rc::new(move || {
            let state = state.borrow();
            Route { cancel: state.cancel.clone(), tx: state.tx.clone(), counters: counters.clone(), writer: writer.clone() }
        }) as Rc<dyn Fn() -> Route>
    };
    let probe = settings.probe.clone();
    context
        .with(|ctx| {
            let set_up = || -> rquickjs::Result<()> {
                let globals = ctx.globals();
                globals.set("db", db_object(&ctx, global_route.clone())?)?;
                let log_route = global_route.clone();
                globals.set("log", Function::new(ctx.clone(), move |_message: String, t: Opt<i64>| log_route().log(tag(t)))?)?;
                globals.set(
                    "__probe",
                    Function::new(ctx.clone(), move |t: i64| {
                        if let (Some(probe), Ok(t)) = (&probe, u64::try_from(t)) {
                            let _ = probe.send(t);
                        }
                    }),
                )?;
                globals.set("__COMPUTE", COMPUTE_COUNT)?;
                ctx.eval::<(), _>(BUNDLE)
            };
            set_up().map_err(|e| thrown(&ctx, &e))
        })
        .await?;
    Ok(context)
}

async fn new_engine(settings: &Settings) -> Engine {
    let runtime = AsyncRuntime::new().unwrap();
    runtime.set_memory_limit(settings.memory).await;
    let deadlines = Arc::new(Mutex::new(Deadlines::default()));
    let handler = deadlines.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            let now = Instant::now();
            let mut deadlines = handler.lock().unwrap();
            let earliest = deadlines.active.iter().min_by_key(|(_, at)| *at).copied();
            match earliest {
                Some((call, at)) if now >= at => {
                    deadlines.fired = Some(call);
                    true
                }
                _ => false,
            }
        })))
        .await;
    let state = Rc::new(RefCell::new(ContextState::default()));
    // A new runtime has no deadline yet, so no interrupt can stop this load.
    let context = new_context(&runtime, settings, &state).await.expect("the bundle loads in a new runtime");
    Engine { runtime, context, state, deadlines }
}

/// One call, in the form that both kinds of job share.
struct Run {
    call: u64,
    kind: &'static str,
    id: String,
    deadline: Instant,
    tx: Option<mpsc::Sender<TxRequest>>,
    gate: Option<oneshot::Receiver<()>>,
    cancel: Arc<AtomicBool>,
    /// The deadlines of the runtime that runs the call (for `ctx.firstToEnd()`); set when the call starts.
    deadlines: Arc<Mutex<Deadlines>>,
}

impl Run {
    /// The cut of the call: each later primitive call of its handles is refused. The tests also record
    /// the id, so that the writer and the counters can count what the call still does.
    fn cut(&self, settings: &Settings) {
        self.cancel.store(true, Ordering::SeqCst);
        if settings.probe.is_some() {
            settings.counters.cut(self.call);
        }
    }

    fn of(job: Job) -> Option<(Self, Reply)> {
        match job {
            Job::Hook(hook) => {
                let reply = Reply::Hook(hook.tx.clone());
                Some((
                    Self {
                        call: hook.call,
                        kind: hook.kind,
                        id: hook.id,
                        deadline: hook.deadline,
                        tx: Some(hook.tx),
                        gate: None,
                        cancel: Arc::default(),
                        deadlines: Arc::default(),
                    },
                    reply,
                ))
            }
            Job::Call(call) => Some((
                Self {
                    call: call.call,
                    kind: call.kind,
                    id: call.id,
                    deadline: Instant::now() + call.limit,
                    tx: None,
                    gate: call.gate,
                    cancel: Arc::default(),
                    deadlines: Arc::default(),
                },
                Reply::Call(call.done),
            )),
            Job::Stop | Job::Measure(_) => None,
        }
    }
}

/// Where the result of a call goes.
enum Reply {
    Hook(mpsc::Sender<TxRequest>),
    Call(oneshot::Sender<Outcome>),
}

impl Reply {
    fn send(self, outcome: &Outcome) {
        match self {
            Self::Hook(tx) => {
                let request = match outcome {
                    Outcome::Ok => TxRequest::Done { result: Ok(()) },
                    Outcome::Timeout => TxRequest::TimedOut,
                    other => TxRequest::Done { result: Err(format!("{other:?}")) },
                };
                let _ = tx.send(request);
            }
            Self::Call(done) => {
                let _ = done.send(outcome.clone());
            }
        }
    }
}

/// The `ctx` object of one call: its handles carry the call.
fn call_object<'js>(
    ctx: &Ctx<'js>,
    run: &Run,
    settings: &Settings,
    gate: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
) -> rquickjs::Result<Object<'js>> {
    let object = Object::new(ctx.clone())?;
    object.set("id", run.id.as_str())?;
    object.set("call", i64::try_from(run.call).unwrap_or(0))?;
    let route = Route {
        cancel: Some(run.cancel.clone()),
        tx: run.tx.clone(),
        counters: settings.counters.clone(),
        writer: settings.writer.clone(),
    };
    let for_db = route.clone();
    object.set("db", db_object(ctx, Rc::new(move || for_db.clone()))?)?;
    let for_log = route.clone();
    object.set("log", Function::new(ctx.clone(), move |_message: String, t: Opt<i64>| for_log.log(tag(t)))?)?;
    object.set(
        "enqueue",
        Function::new(
            ctx.clone(),
            Async(move |_name: String, t: Opt<i64>| {
                let route = route.clone();
                async move { route.enqueue(tag(t)) }
            }),
        )?,
    )?;
    let (slow, waiting, changed) = (settings.slow, settings.slow_waiting.clone(), settings.slow_changed.clone());
    object.set(
        "slow",
        Function::new(
            ctx.clone(),
            Async(move || {
                let (waiting, changed) = (waiting.clone(), changed.clone());
                async move {
                    waiting.fetch_add(1, Ordering::SeqCst);
                    changed.notify_waiters();
                    tokio::time::sleep(slow).await;
                    waiting.fetch_sub(1, Ordering::SeqCst);
                    changed.notify_waiters();
                }
            }),
        )?,
    )?;
    object.set(
        "sleep",
        Function::new(ctx.clone(), Async(|ms: u32| async move { tokio::time::sleep(Duration::from_millis(u64::from(ms))).await }))?,
    )?;
    object.set("never", Function::new(ctx.clone(), Async(std::future::pending::<()>))?)?;
    // Synchronous: JS that loops on it holds the thread until the test opens the gate (no gate: open at once).
    let for_opened = gate.clone();
    object
        .set("opened", Function::new(ctx.clone(), move || for_opened.borrow_mut().as_mut().is_none_or(|gate| gate.try_recv().is_ok()))?)?;
    // Synchronous: true when no other active call of the runtime has an earlier deadline than this call.
    let (call, deadline) = (run.call, run.deadline);
    let first_to_end = move |deadlines: &Deadlines| deadlines.active.iter().all(|(other, at)| *other == call || *at >= deadline);
    let for_check = run.deadlines.clone();
    object.set("firstToEnd", Function::new(ctx.clone(), move || first_to_end(&for_check.lock().unwrap()))?)?;
    // Resolves when no other active call of the runtime has an earlier deadline: an event (a call leaves), not a poll.
    let for_wait = run.deadlines.clone();
    object.set(
        "untilFirstToEnd",
        Function::new(
            ctx.clone(),
            Async(move || {
                let deadlines = for_wait.clone();
                async move {
                    loop {
                        let left = deadlines.lock().unwrap().left.clone();
                        let notified = left.notified();
                        if first_to_end(&deadlines.lock().unwrap()) {
                            return;
                        }
                        notified.await;
                    }
                }
            }),
        )?,
    )?;
    object.set(
        "gate",
        Function::new(
            ctx.clone(),
            Async(move || {
                let gate = gate.borrow_mut().take();
                async move {
                    if let Some(gate) = gate {
                        gate.await.map_err(|_| fail("the gate was dropped"))?;
                    }
                    rquickjs::Result::Ok(())
                }
            }),
        )?,
    )?;
    Ok(object)
}

/// The outcome of a thrown value.
fn thrown(ctx: &Ctx<'_>, error: &rquickjs::Error) -> Outcome {
    if !matches!(error, rquickjs::Error::Exception) {
        return Outcome::Thrown(error.to_string());
    }
    let value: Value = ctx.catch();
    if value.is_null() {
        return Outcome::OutOfMemory;
    }
    if let Some(exception) = value.as_exception() {
        let message = exception.message().unwrap_or_default();
        if message == "out of memory" {
            return Outcome::OutOfMemory;
        }
        if message == "interrupted" {
            return Outcome::Timeout;
        }
        return Outcome::Thrown(message);
    }
    Outcome::Thrown(format!("a value of type {}", value.type_name()))
}

/// Model (a): runs one call on `context`, to its end, its deadline, or the state "pending with no job".
/// The call's own future polls the runtime: it is the only poller while it runs.
async fn run_call(runtime: &AsyncRuntime, context: &AsyncContext, run: &mut Run, settings: &Settings) -> Outcome {
    let gate = run.gate.take().or_else(|| settings.gates.lock().unwrap().remove(&run.id));
    let gate = Rc::new(RefCell::new(gate));
    let call = &*run;
    let work = context.async_with(async |ctx| -> Outcome {
        let calls: Object = match ctx.globals().get("__calls") {
            Ok(calls) => calls,
            Err(error) => return thrown(&ctx, &error),
        };
        let function: Function = calls.get(call.kind).unwrap();
        let object = match call_object(&ctx, call, settings, gate) {
            Ok(object) => object,
            Err(error) => return thrown(&ctx, &error),
        };
        let value: Value = match function.call((object,)) {
            Ok(value) => value,
            Err(error) => return thrown(&ctx, &error),
        };
        let Some(promise) = value.into_promise() else { return Outcome::Ok };
        match promise.into_future::<()>().await {
            Ok(()) => Outcome::Ok,
            Err(error) => thrown(&ctx, &error),
        }
    });
    let mut work = pin!(work);
    let mut limit = pin!(tokio::time::sleep_until(call.deadline.into()));
    std::future::poll_fn(|cx| {
        if let Poll::Ready(result) = work.as_mut().poll(cx) {
            return Poll::Ready(result.unwrap_or(Outcome::OtherJobFailed));
        }
        // The lock of the runtime is free between two polls, so this check is ready at once.
        if let Poll::Ready(false) = pin!(runtime.is_job_pending()).poll(cx) {
            return Poll::Ready(Outcome::Never);
        }
        if limit.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Outcome::Timeout);
        }
        Poll::Pending
    })
    .await
}

/// Model (a): runs `run` and says if the runtime must be recreated.
async fn one_call(engine: &Engine, mut run: Run, reply: Reply, settings: &Settings, recreations: &AtomicUsize) -> bool {
    {
        let mut state = engine.state.borrow_mut();
        state.call = Some(run.call);
        state.tx.clone_from(&run.tx);
        state.cancel = Some(run.cancel.clone());
    }
    run.deadlines = engine.deadlines.clone();
    engine.deadlines.lock().unwrap().active.push((run.call, run.deadline));
    let mut outcome = run_call(&engine.runtime, &engine.context, &mut run, settings).await;
    {
        let mut deadlines = engine.deadlines.lock().unwrap();
        deadlines.active.clear();
        deadlines.left.notify_waiters();
        if deadlines.fired.take().is_some() && matches!(outcome, Outcome::Thrown(_) | Outcome::Timeout) {
            outcome = Outcome::Timeout;
        }
    }
    *engine.state.borrow_mut() = ContextState::default();
    // The end of the call is its cut: work that it left behind gets no answer (spec 7.3).
    run.cut(settings);
    // Work left behind (a promise that the call did not await) still runs on the job queue of this
    // runtime, and a global would take the next call for its own. Only a new runtime drops it.
    let left_work = engine.runtime.is_job_pending().await;
    let recreate = matches!(outcome, Outcome::Timeout | Outcome::OutOfMemory | Outcome::Never) || left_work;
    if recreate {
        recreations.fetch_add(1, Ordering::SeqCst);
    }
    reply.send(&outcome);
    recreate
}

async fn serve(settings: Settings, mut jobs: tokio::sync::mpsc::UnboundedReceiver<Job>, recreations: Arc<AtomicUsize>) {
    let mut engine = new_engine(&settings).await;
    if !settings.concurrent {
        while let Some(job) = jobs.recv().await {
            if let Job::Measure(answer) = job {
                let usage = engine.runtime.memory_usage().await;
                let _ = answer.send(usize::try_from(usage.malloc_size).unwrap_or(0));
                continue;
            }
            let Some((run, reply)) = Run::of(job) else { break };
            if one_call(&engine, run, reply, &settings, &recreations).await {
                drop(engine);
                engine = new_engine(&settings).await;
            }
        }
        return;
    }
    serve_concurrent(settings, jobs, engine, &recreations).await;
}

/// The reply and the cancel flag of each running call, by call id.
type Replies = HashMap<u64, (Reply, Arc<AtomicBool>)>;

/// Model (b): each call is a task of this thread; a recreation aborts every task of the runtime.
async fn serve_concurrent(
    settings: Settings,
    mut jobs: tokio::sync::mpsc::UnboundedReceiver<Job>,
    engine: Engine,
    recreations: &Arc<AtomicUsize>,
) {
    let mut engine = Rc::new(engine);
    let mut driver = drive(&engine.runtime);
    let mut tasks = tokio::task::JoinSet::new();
    let (recreate, mut recreate_asked) = tokio::sync::mpsc::unbounded_channel::<()>();
    // The reply of each task, so that a recreation answers each one.
    let replies: Rc<RefCell<Replies>> = Rc::default();
    loop {
        tokio::select! {
            job = jobs.recv() => {
                let Some(job) = job else { break };
                if let Job::Measure(answer) = job {
                    let usage = engine.runtime.memory_usage().await;
                    let _ = answer.send(usize::try_from(usage.malloc_size).unwrap_or(0));
                    continue;
                }
                let Some((run, reply)) = Run::of(job) else { break };
                replies.borrow_mut().insert(run.call, (reply, run.cancel.clone()));
                let (engine, settings, recreate, replies) = (engine.clone(), settings.clone(), recreate.clone(), replies.clone());
                tasks.spawn_local(async move {
                    let call = run.call;
                    let (outcome, again) = concurrent_call(&engine, run, &settings).await;
                    if let Some((reply, _)) = replies.borrow_mut().remove(&call) {
                        reply.send(&outcome);
                    }
                    if again {
                        let _ = recreate.send(());
                    }
                });
            }
            Some(()) = recreate_asked.recv() => {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                recreations.fetch_add(1, Ordering::SeqCst);
                for (call, (reply, cancel)) in replies.borrow_mut().drain() {
                    cancel.store(true, Ordering::SeqCst);
                    if settings.probe.is_some() {
                        settings.counters.cut(call);
                    }
                    reply.send(&Outcome::Recreated);
                }
                driver.abort();
                engine = Rc::new(new_engine(&settings).await);
                driver = drive(&engine.runtime);
                while recreate_asked.try_recv().is_ok() {}
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
    driver.abort();
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
}

/// Model (b): a task that drives the job queue and the Rust futures of the runtime when no call does: a
/// call that was cut, or work that a call left behind, goes on when its awaited promise resolves. A job that
/// fails here belongs to no call that Rust knows; the harness drops the error.
fn drive(runtime: &AsyncRuntime) -> tokio::task::JoinHandle<()> {
    let runtime = runtime.weak();
    tokio::task::spawn_local(async move {
        while let Some(runtime) = runtime.try_ref() {
            let drive = runtime.drive();
            drop(runtime);
            if Box::pin(drive).await.is_ok() {
                return;
            }
        }
    })
}

/// Model (b): starts a call with `with` (a short lock of the runtime) and gives the receiver of its result.
/// The promise of the call is awaited by a future that is spawned into the runtime, which the driver task
/// polls. No call polls the runtime itself: rquickjs 0.15 keeps one waker for the futures of a runtime (the
/// last poller's), so a call's future that is dropped while it waits would take the wake-up of the others
/// with it (`tests/quickjs_facts.rs`). `Err` is a call that ended in its first turn.
async fn start_call(context: &AsyncContext, run: &mut Run, settings: &Settings) -> Result<oneshot::Receiver<Outcome>, Outcome> {
    let gate = run.gate.take().or_else(|| settings.gates.lock().unwrap().remove(&run.id));
    let gate = Rc::new(RefCell::new(gate));
    let call = &*run;
    context
        .with(|ctx| {
            let calls: Object = ctx.globals().get("__calls").map_err(|e| thrown(&ctx, &e))?;
            let function: Function = calls.get(call.kind).map_err(|e| thrown(&ctx, &e))?;
            let object = call_object(&ctx, call, settings, gate).map_err(|e| thrown(&ctx, &e))?;
            let value: Value = function.call((object,)).map_err(|e| thrown(&ctx, &e))?;
            let Some(promise) = value.into_promise() else { return Err(Outcome::Ok) };
            let (done, result) = oneshot::channel();
            let own = ctx.clone();
            ctx.spawn(async move {
                let outcome = match promise.into_future::<()>().await {
                    Ok(()) => Outcome::Ok,
                    Err(error) => thrown(&own, &error),
                };
                let _ = done.send(outcome);
            });
            Ok(result)
        })
        .await
}

/// Model (b): one call among others. Returns its outcome and whether the runtime must be recreated.
async fn concurrent_call(engine: &Engine, mut run: Run, settings: &Settings) -> (Outcome, bool) {
    let own_state = Rc::new(RefCell::new(ContextState { call: Some(run.call), tx: run.tx.clone(), cancel: Some(run.cancel.clone()) }));
    let own_context = if settings.context_per_call {
        match new_context(&engine.runtime, settings, &own_state).await {
            Ok(context) => Some(context),
            Err(outcome) => {
                run.cut(settings);
                return (outcome, false);
            }
        }
    } else {
        None
    };
    if own_context.is_none() {
        // Candidate (ii): the one context's globals now believe that this call is the caller.
        let mut state = engine.state.borrow_mut();
        state.call = Some(run.call);
        state.tx.clone_from(&run.tx);
        state.cancel = Some(run.cancel.clone());
    }
    let context = own_context.as_ref().unwrap_or(&engine.context);
    run.deadlines = engine.deadlines.clone();
    engine.deadlines.lock().unwrap().active.push((run.call, run.deadline));
    let mut outcome = match start_call(context, &mut run, settings).await {
        Err(ended) => ended,
        Ok(result) => match tokio::time::timeout_at(run.deadline.into(), result).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Outcome::Recreated,
            // The call is cut: its promise stays in the runtime and its handles refuse each later call.
            Err(_) => Outcome::Timeout,
        },
    };
    {
        let mut deadlines = engine.deadlines.lock().unwrap();
        deadlines.active.retain(|(call, _)| *call != run.call);
        deadlines.left.notify_waiters();
        if deadlines.fired == Some(run.call) && matches!(outcome, Outcome::Thrown(_) | Outcome::Timeout) {
            deadlines.fired = None;
            outcome = Outcome::Timeout;
        }
    }
    if own_context.is_none() && engine.state.borrow().call == Some(run.call) {
        *engine.state.borrow_mut() = ContextState::default();
    }
    run.cut(settings);
    // A time-out of a wait cancels this call only (its future is dropped); the memory limit recreates the runtime.
    // A failed job of another call leaves the runtime in an unknown state too.
    (outcome.clone(), matches!(outcome, Outcome::OutOfMemory | Outcome::OtherJobFailed))
}

/// The loop count of `hook_compute` for about 1 ms, measured on this machine.
pub fn calibrate() -> u32 {
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    context.with(|ctx| {
        let run: Function = ctx.eval("(n) => { let x = 0; for (let i = 0; i < n; i++) x = (x * 31 + i) | 0; return x }").unwrap();
        let mut count = 10_000_u32;
        loop {
            let started = Instant::now();
            for _ in 0..20 {
                run.call::<_, i32>((count,)).unwrap();
            }
            let each = started.elapsed() / 20;
            if each >= Duration::from_micros(900) {
                return count;
            }
            count = count.saturating_mul(2).min(u32::try_from(u128::from(count) * 1000 / each.as_micros().max(1)).unwrap_or(u32::MAX));
        }
    })
}
