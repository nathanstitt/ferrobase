//! Facts about rquickjs 0.15 that the runtime pool depends on (docs/specs/2026-12-06-js-runtime-3-design.md, section 21).
//! An upgrade that changes one of them fails here. The results are in docs/plans/2026-12-06-js-runtime-3a-facts.md.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use rquickjs::{
    AsyncContext, AsyncRuntime, Ctx, Function, Module, Object, Persistent, Promise,
    module::{Declarations, Exports, ModuleDef},
    prelude::Async,
    promise::PromiseState,
};

fn on_one_thread<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(work)
}

/// The text of the exception that QuickJS holds after `rquickjs::Error::Exception`.
fn caught(ctx: &Ctx<'_>) -> (Option<String>, Option<String>, Option<String>) {
    let thrown = ctx.catch();
    if thrown.is_null() {
        return (None, Some("null".to_string()), None);
    }
    let Some(exception) = thrown.as_exception() else {
        return (None, thrown.as_string().and_then(|s| s.to_string().ok()), None);
    };
    (exception.get("name").ok(), exception.message(), exception.stack())
}

/// Risk 2, proof 1: an async function of JS awaits a Rust future, and the promise resolves with its value.
#[test]
fn an_async_function_awaits_a_rust_future() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let (gate, opened) = tokio::sync::oneshot::channel::<i32>();
        let opened = Arc::new(tokio::sync::Mutex::new(Some(opened)));
        let result: i32 = context
            .async_with(async |ctx| {
                let wait = Function::new(
                    ctx.clone(),
                    Async(move || {
                        let opened = opened.clone();
                        async move { opened.lock().await.take().unwrap().await.unwrap() }
                    }),
                )
                .unwrap();
                ctx.globals().set("wait", wait).unwrap();
                let promise: Promise = ctx.eval("(async () => (await wait()) + 1)()").unwrap();
                gate.send(41).unwrap();
                promise.into_future::<i32>().await.unwrap()
            })
            .await
            .unwrap();
        assert_eq!(result, 42);
    });
}

/// Risk 2, proof 2: while call A waits on a Rust future, a second call B runs on the same context and
/// gives its result; then A ends. The two calls are two `async_with` futures on one thread: the lock of
/// the runtime is free while A's future is pending.
#[test]
fn a_nested_call_runs_while_the_first_call_waits() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let (gate, opened) = tokio::sync::oneshot::channel::<()>();
        let opened = Arc::new(tokio::sync::Mutex::new(Some(opened)));
        let (started, a_waits) = tokio::sync::oneshot::channel::<()>();
        let started = Arc::new(Mutex::new(Some(started)));
        context
            .with(|ctx| {
                let wait = Function::new(
                    ctx.clone(),
                    Async(move || {
                        let opened = opened.clone();
                        let started = started.clone();
                        async move {
                            started.lock().unwrap().take().unwrap().send(()).unwrap();
                            opened.lock().await.take().unwrap().await.unwrap();
                        }
                    }),
                )
                .unwrap();
                ctx.globals().set("wait", wait).unwrap();
                ctx.eval::<(), _>("globalThis.order = []").unwrap();
            })
            .await;
        let call_a = context.async_with(async |ctx| {
            let promise: Promise = ctx.eval("(async () => { order.push('A start'); await wait(); order.push('A end') })()").unwrap();
            promise.into_future::<()>().await.unwrap();
        });
        let call_b = async {
            a_waits.await.unwrap();
            let b: String = context.async_with(async |ctx| ctx.eval::<String, _>("order.push('B'); 'B result'").unwrap()).await.unwrap();
            gate.send(()).unwrap();
            b
        };
        let (a, b) = tokio::join!(call_a, call_b);
        a.unwrap();
        assert_eq!(b, "B result");
        let order: Vec<String> = context.with(|ctx| ctx.eval("order").unwrap()).await;
        assert_eq!(order, ["A start", "B", "A end"]);
    });
}

/// Counts the wake-ups of one waker.
#[derive(Default)]
struct Wakes(AtomicUsize);

impl std::task::Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// Risk 2, a limit of proof 2: the futures of a runtime have one waker, the last poller's. When two
/// `async_with` futures wait at one time and the last one to poll is dropped, the wake-up of the first is
/// lost: a Rust future that the first awaits ends, and only the dropped future's waker is woken. A pool
/// that runs many calls at one time on one runtime (spec 7.8, model (b)), or a nested call that is cut
/// while its parent waits, must have one task that polls the runtime (`AsyncRuntime::drive`).
#[test]
fn a_dropped_poller_takes_the_wake_up_of_the_runtime_with_it() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let (gate, opened) = tokio::sync::oneshot::channel::<()>();
        let opened = Arc::new(Mutex::new(Some(opened)));
        context
            .with(|ctx| {
                let wait = Function::new(
                    ctx.clone(),
                    Async(move || {
                        let opened = opened.lock().unwrap().take();
                        async move {
                            if let Some(opened) = opened {
                                let _ = opened.await;
                            }
                        }
                    }),
                )
                .unwrap();
                ctx.globals().set("wait", wait).unwrap();
                let never = Function::new(ctx.clone(), Async(std::future::pending::<()>)).unwrap();
                ctx.globals().set("never", never).unwrap();
            })
            .await;
        let mut first = Box::pin(context.async_with(async |ctx| {
            let promise: Promise = ctx.eval("(async () => { await wait() })()").unwrap();
            promise.into_future::<()>().await.unwrap();
        }));
        let first_wakes = Arc::new(Wakes::default());
        let first_waker = std::task::Waker::from(first_wakes.clone());
        assert!(first.as_mut().poll(&mut std::task::Context::from_waker(&first_waker)).is_pending());
        let mut second = Box::pin(context.async_with(async |ctx| {
            let promise: Promise = ctx.eval("(async () => { await never() })()").unwrap();
            promise.into_future::<()>().await.unwrap();
        }));
        let second_wakes = Arc::new(Wakes::default());
        let second_waker = std::task::Waker::from(second_wakes.clone());
        assert!(second.as_mut().poll(&mut std::task::Context::from_waker(&second_waker)).is_pending());
        drop(second);
        gate.send(()).unwrap();
        assert_eq!((first_wakes.0.load(Ordering::SeqCst), second_wakes.0.load(Ordering::SeqCst)), (0, 1));
        // The first call is not lost: a poll ends it. Nothing polls it unless a driver does.
        assert!(first.as_mut().poll(&mut std::task::Context::from_waker(&first_waker)).is_ready());
    });
}

/// Risk 2, proof 3: the interrupt handler reads a shared list of deadlines and stops JS at the earliest.
#[test]
fn the_interrupt_handler_stops_at_the_earliest_of_two_deadlines() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let deadlines = Arc::new(Mutex::new(vec![Instant::now() + Duration::from_secs(3600), Instant::now()]));
        // The index of the deadline that was past when the handler stopped JS; `usize::MAX` for none.
        let past = Arc::new(AtomicUsize::new(usize::MAX));
        {
            let deadlines = deadlines.clone();
            let past = past.clone();
            runtime
                .set_interrupt_handler(Some(Box::new(move || {
                    let now = Instant::now();
                    let deadlines = deadlines.lock().unwrap();
                    let earliest = deadlines.iter().enumerate().min_by_key(|(_, at)| **at);
                    match earliest {
                        Some((index, at)) if now >= *at => {
                            past.store(index, Ordering::SeqCst);
                            true
                        }
                        _ => false,
                    }
                })))
                .await;
        }
        let context = AsyncContext::full(&runtime).await.unwrap();
        let name = context
            .with(|ctx| {
                let error = ctx.eval::<(), _>("for (;;) {}").unwrap_err();
                assert!(matches!(error, rquickjs::Error::Exception), "{error}");
                caught(&ctx).0
            })
            .await;
        assert_eq!(past.load(Ordering::SeqCst), 1);
        // QuickJS-ng throws an uncatchable `InternalError: interrupted`.
        assert_eq!(name.as_deref(), Some("InternalError"));
    });
}

/// Risk 2, proofs 4 and 5: with 1,000 promises that never resolve and a Rust future that never ends,
/// an allocation past the memory limit throws QuickJS's out-of-memory error. The runtime then still runs a
/// small script, and the runtime and the context drop with no panic and no abort.
#[test]
fn the_memory_limit_with_pending_promises_throws_and_the_runtime_still_drops() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        runtime.set_memory_limit(16 * 1024 * 1024).await;
        let context = AsyncContext::full(&runtime).await.unwrap();
        let (_never, never_opened) = tokio::sync::oneshot::channel::<()>();
        let never_opened = Arc::new(tokio::sync::Mutex::new(Some(never_opened)));
        context
            .with(|ctx| {
                let wait = Function::new(
                    ctx.clone(),
                    Async(move || {
                        let opened = never_opened.clone();
                        async move {
                            let _ = opened.lock().await.take().unwrap().await;
                        }
                    }),
                )
                .unwrap();
                ctx.globals().set("wait", wait).unwrap();
                ctx.eval::<(), _>(
                    "globalThis.held = []; for (let i = 0; i < 1000; i++) held.push(new Promise(() => {})); globalThis.rust = wait()",
                )
                .unwrap();
            })
            .await;
        let (name, message, after) = context
            .with(|ctx| {
                let error = ctx.eval::<(), _>("(() => { const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) })()").unwrap_err();
                assert!(matches!(error, rquickjs::Error::Exception), "{error}");
                let (name, message, _) = caught(&ctx);
                let after: i32 = ctx.eval("1 + 1").unwrap();
                (name, message, after)
            })
            .await;
        println!("the thrown value at the memory limit: name {name:?}, message {message:?}");
        // Whether QuickJS has memory left to make the error object depends on the allocator of the system: on macOS
        // it has none and throws `null`; on Linux (glibc) it throws `InternalError: out of memory`. `Thrown::of`
        // reads each of the two as out of memory, and no other value.
        let thrown = (name.as_deref(), message.as_deref());
        assert!(thrown == (None, Some("null")) || thrown == (Some("InternalError"), Some("out of memory")), "{thrown:?}");
        assert_eq!(after, 2);
        drop(context);
        drop(runtime);
    });
}

/// Spec 7.4 and 7.8: the memory limit and the heap belong to the whole runtime, not to one context. What one
/// context holds makes an allocation of another context of the same runtime fail. So a context for each call
/// cannot give each call its own memory limit (QuickJS: `JS_SetMemoryLimit` sets `rt->malloc_state`).
#[test]
fn the_memory_limit_is_shared_by_the_contexts_of_a_runtime() {
    let runtime = rquickjs::Runtime::new().unwrap();
    runtime.set_memory_limit(16 * 1024 * 1024);
    let holder = rquickjs::Context::full(&runtime).unwrap();
    let other = rquickjs::Context::full(&runtime).unwrap();
    let allocate = "'b'.repeat(8 << 20).length";
    other.with(|ctx| assert_eq!(ctx.eval::<i32, _>(allocate).unwrap(), 8 << 20, "8 MiB fit when no context holds memory"));
    holder.with(|ctx| ctx.eval::<(), _>("globalThis.held = 'a'.repeat(10 << 20)").unwrap());
    other.with(|ctx| {
        let error = ctx.eval::<i32, _>(allocate).unwrap_err();
        assert!(matches!(error, rquickjs::Error::Exception), "{error}");
        let (name, message, _) = caught(&ctx);
        let out_of_memory =
            matches!((name.as_deref(), message.as_deref()), (None, Some("null")) | (Some("InternalError"), Some("out of memory")));
        assert!(out_of_memory, "{name:?} {message:?}");
    });
    holder.with(|ctx| ctx.eval::<(), _>("globalThis.held = null").unwrap());
    runtime.run_gc();
    other.with(|ctx| assert_eq!(ctx.eval::<i32, _>(allocate).unwrap(), 8 << 20, "the memory of the other context is free again"));
}

/// Risk 9, fact 1: an ES module loads in a second context of one runtime, and each context has its own module
/// state. The module `m` is declared and evaluated in each context; the counter of one context does not move the
/// counter of the other.
#[test]
fn an_es_module_loads_in_a_second_context_with_its_own_module_state() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let first = AsyncContext::full(&runtime).await.unwrap();
        let second = AsyncContext::full(&runtime).await.unwrap();
        for context in [&first, &second] {
            context
                .with(|ctx| {
                    Module::declare(ctx.clone(), "m", "let count = 0; export const next = () => ++count").unwrap();
                    let entry = Module::declare(ctx.clone(), "entry", "import { next } from 'm'; globalThis.next = next").unwrap();
                    let (_, promise) = entry.eval().unwrap();
                    promise.finish::<()>().unwrap();
                })
                .await;
        }
        let one: i32 = first.with(|ctx| ctx.eval("next()").unwrap()).await;
        let two: i32 = first.with(|ctx| ctx.eval("next()").unwrap()).await;
        let other: i32 = second.with(|ctx| ctx.eval("next()").unwrap()).await;
        assert_eq!((one, two, other), (1, 2, 1));
    });
}

/// The resolve function of the promise that the last call of `wait()` made, held by Rust.
type Held = Rc<RefCell<Option<Persistent<Function<'static>>>>>;

/// Sets the global `wait()`: it makes a promise, gives its resolve function to `held`, and returns the promise.
fn set_wait<'js>(ctx: &Ctx<'js>, held: &Held) {
    let held = held.clone();
    let wait = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> rquickjs::Result<Promise<'js>> {
        let (promise, resolve, _reject) = ctx.promise()?;
        *held.borrow_mut() = Some(Persistent::save(&ctx, resolve));
        Ok(promise)
    })
    .unwrap();
    ctx.globals().set("wait", wait).unwrap();
}

/// The marks of all contexts of a test, in the order of the calls of `mark(n)`.
type Marks = Rc<RefCell<Vec<i32>>>;

/// Sets the global `mark(n)`, which pushes `n` to `marks`.
fn set_mark(ctx: &Ctx<'_>, marks: &Marks) {
    let marks = marks.clone();
    let mark = Function::new(ctx.clone(), move |n: i32| marks.borrow_mut().push(n)).unwrap();
    ctx.globals().set("mark", mark).unwrap();
}

/// Calls the resolve function that `held` holds, in its context, with `value`.
async fn resolve(context: &AsyncContext, held: &Held, value: &str) {
    let resolve = held.borrow_mut().take().unwrap();
    context.with(|ctx| resolve.restore(&ctx).unwrap().call::<_, ()>((value,)).unwrap()).await;
}

/// Risk 9, fact 2: Rust holds the resolve function of a promise, and the JS that awaits the promise goes on only
/// when Rust calls it. Until then, the runtime is idle and the JS after the promise has not run.
#[test]
fn rust_resolves_a_promise_that_it_holds_and_the_js_goes_on() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let held = Held::default();
        context
            .with(|ctx| {
                set_wait(&ctx, &held);
                ctx.eval::<(), _>("globalThis.out = 'before'; wait().then((v) => { globalThis.out = v })").unwrap();
            })
            .await;
        runtime.idle().await.unwrap();
        let waiting: String = context.with(|ctx| ctx.eval("out").unwrap()).await;
        assert_eq!(waiting, "before");
        resolve(&context, &held, "after").await;
        runtime.idle().await.unwrap();
        let resumed: String = context.with(|ctx| ctx.eval("out").unwrap()).await;
        assert_eq!(resumed, "after");
    });
}

/// Risk 9, fact 2: the jobs that one resolve makes run to their end before Rust gives the next resolve, so the JS
/// between two resolves belongs to one context. Each context has a chain of two `then` steps.
#[test]
fn the_jobs_of_one_resolve_run_before_the_next_resolve() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let marks = Marks::default();
        let mut calls = Vec::new();
        for (first, second) in [(1, 2), (3, 4)] {
            let context = AsyncContext::full(&runtime).await.unwrap();
            let held = Held::default();
            context
                .with(|ctx| {
                    set_wait(&ctx, &held);
                    set_mark(&ctx, &marks);
                    let source = format!("wait().then(() => {{ mark({first}); return 0 }}).then(() => mark({second}))");
                    ctx.eval::<(), _>(source).unwrap();
                })
                .await;
            calls.push((context, held));
        }
        runtime.idle().await.unwrap();
        assert!(marks.borrow().is_empty(), "no mark before a resolve: {:?}", marks.borrow());
        let [(a, a_held), (b, b_held)] = &calls[..] else { unreachable!() };
        resolve(a, a_held, "a").await;
        runtime.idle().await.unwrap();
        assert_eq!(*marks.borrow(), [1, 2]);
        resolve(b, b_held, "b").await;
        runtime.idle().await.unwrap();
        assert_eq!(*marks.borrow(), [1, 2, 3, 4]);
    });
}

/// Risk 9, fact 3: a context that awaits a promise that nothing resolves is dropped with the resolve function that
/// Rust held. Its JS never runs, the engine's own counter shows its memory free, and another context of the runtime
/// still runs.
#[test]
fn a_dropped_context_with_a_promise_that_nothing_resolves_runs_no_js_and_frees_its_memory() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let marks = Marks::default();
        let other = AsyncContext::full(&runtime).await.unwrap();
        let dropped = AsyncContext::full(&runtime).await.unwrap();
        let held = Held::default();
        dropped
            .with(|ctx| {
                set_wait(&ctx, &held);
                set_mark(&ctx, &marks);
                ctx.eval::<(), _>("globalThis.held = ['x'.repeat(8 << 20)]; (async () => { await wait(); mark(9) })()").unwrap();
            })
            .await;
        runtime.idle().await.unwrap();
        assert!(held.borrow().is_some(), "the context awaits the held promise");
        let held_bytes = runtime.memory_usage().await.malloc_size;
        drop(held.borrow_mut().take());
        drop(dropped);
        runtime.run_gc().await;
        runtime.idle().await.unwrap();
        let freed_bytes = runtime.memory_usage().await.malloc_size;
        println!("malloc_size: {held_bytes} with the context, {freed_bytes} after its drop");
        assert!(marks.borrow().is_empty(), "the dropped context ran JS: {:?}", marks.borrow());
        assert!(freed_bytes < held_bytes - (4 << 20), "held {held_bytes} bytes, {freed_bytes} after the drop");
        let after: i32 = other.with(|ctx| ctx.eval("1 + 1").unwrap()).await;
        assert_eq!(after, 2);
    });
}

/// Risk 9, a fact of the turn limit: an interrupt stops the JS of one context, and when the interrupt handler
/// returns false again, the other context and the interrupted context of the same runtime both run JS.
#[test]
fn an_interrupt_in_one_context_leaves_the_other_context_usable() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let interrupt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        {
            let interrupt = interrupt.clone();
            let calls = calls.clone();
            runtime
                .set_interrupt_handler(Some(Box::new(move || {
                    if calls.fetch_add(1, Ordering::SeqCst) + 1 == 3 {
                        interrupt.store(true, Ordering::SeqCst);
                    }
                    interrupt.load(Ordering::SeqCst)
                })))
                .await;
        }
        let a = AsyncContext::full(&runtime).await.unwrap();
        let b = AsyncContext::full(&runtime).await.unwrap();
        let name = a
            .with(|ctx| {
                let error = ctx.eval::<(), _>("for (;;) {}").unwrap_err();
                assert!(matches!(error, rquickjs::Error::Exception), "{error}");
                caught(&ctx).0
            })
            .await;
        assert_eq!(name.as_deref(), Some("InternalError"));
        assert!(calls.load(Ordering::SeqCst) >= 3, "the handler set the flag");
        interrupt.store(false, Ordering::SeqCst);
        let in_b: i32 = b.with(|ctx| ctx.eval("1 + 1").unwrap()).await;
        let in_a: i32 = a.with(|ctx| ctx.eval("2 + 2").unwrap()).await;
        assert_eq!((in_b, in_a), (2, 4));
    });
}

/// The registrations of the module `ferrobase:server` of this test: `collection operation` for each.
type Registered = Rc<RefCell<Vec<String>>>;

struct ServerModule;

impl ModuleDef for ServerModule {
    fn declare(declarations: &Declarations<'_>) -> rquickjs::Result<()> {
        declarations.declare("hooks")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> rquickjs::Result<()> {
        let registered: Registered = ctx.userdata::<Registered>().map(|r| r.clone()).ok_or(rquickjs::Error::Unknown)?;
        // The functions stay in JS, in a table that Rust reads by index.
        let table = rquickjs::Array::new(ctx.clone())?;
        ctx.globals().set("__table", table)?;
        let before = Function::new(ctx.clone(), move |collection: String, operation: String, function: Function<'_>| {
            let table: rquickjs::Array = function.ctx().globals().get("__table")?;
            table.set(table.len(), function)?;
            registered.borrow_mut().push(format!("{collection} {operation}"));
            rquickjs::Result::Ok(())
        })?;
        let hooks = Object::new(ctx.clone())?;
        hooks.set("before", before)?;
        exports.export("hooks", hooks)?;
        Ok(())
    }
}

/// Risk 3: an ES module imports a module that Rust declares, and its registration call fills a table of Rust.
#[test]
fn a_module_that_rust_declares_is_imported_by_an_es_module() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let registered: Registered = Rc::default();
        let seen = registered.clone();
        let promise = context
            .with(|ctx| {
                assert!(ctx.store_userdata(registered).is_ok());
                Module::declare_def::<ServerModule, _>(ctx.clone(), "ferrobase:server").unwrap();
                let promise = Module::evaluate(
                    ctx.clone(),
                    "server/index.js",
                    "import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'create', () => 'called')",
                )
                .unwrap();
                Persistent::save(&ctx, promise)
            })
            .await;
        runtime.idle().await.unwrap();
        let result: String = context
            .with(|ctx| {
                let promise = promise.restore(&ctx).unwrap();
                assert_eq!(promise.state(), PromiseState::Resolved);
                let table: rquickjs::Array = ctx.globals().get("__table").unwrap();
                let function: Function = table.get(0).unwrap();
                function.call(()).unwrap()
            })
            .await;
        assert_eq!(*seen.borrow(), ["notes/notes create"]);
        assert_eq!(result, "called");
    });
}

/// Spec 7.2 and 7.3: a module whose top-level `await` never resolves is seen as "pending with no job":
/// its promise is pending after the job queue is empty, and the runtime has no job.
#[test]
fn a_module_with_a_top_level_await_that_never_resolves_is_seen_as_pending() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let promise = context
            .with(|ctx| {
                let promise =
                    Module::evaluate(ctx.clone(), "server/index.js", "await new Promise(() => {})\nexport const never = 1").unwrap();
                Persistent::save(&ctx, promise)
            })
            .await;
        runtime.idle().await.unwrap();
        let job_pending = runtime.is_job_pending().await;
        let state = context.with(|ctx| promise.restore(&ctx).unwrap().state()).await;
        assert_eq!((state, job_pending), (PromiseState::Pending, false));
    });
}

/// Risk 6: each frame of `exception.stack()` of an ES module has the module's name, a line and a column.
#[test]
fn a_stack_frame_of_a_module_has_its_name_line_and_column() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let source = "function first() {\n    second()\n}\nfunction second() {\n    third()\n}\nfunction third() {\n    throw new Error('deep')\n}\nfirst()\n";
        let stack = context
            .with(|ctx| {
                let promise = Module::evaluate(ctx.clone(), "server/index.js", source).unwrap();
                let error = promise.finish::<()>().unwrap_err();
                assert!(matches!(error, rquickjs::Error::Exception), "{error}");
                caught(&ctx).2.unwrap()
            })
            .await;
        println!("stack:\n{stack}");
        let frames: Vec<&str> = stack.lines().filter(|line| line.contains("server/index.js:")).collect();
        let positions: Vec<(String, u32, u32)> = frames
            .iter()
            .map(|frame| {
                let at = frame.trim().trim_start_matches("at ");
                let (name, place) = at.split_once(" (").unwrap();
                let place = place.trim_end_matches(')').trim_start_matches("server/index.js:");
                let (line, column) = place.split_once(':').unwrap();
                (name.to_string(), line.parse().unwrap(), column.parse().unwrap())
            })
            .collect();
        let names: Vec<&str> = positions.iter().map(|(name, _, _)| name.as_str()).collect();
        let lines: Vec<u32> = positions.iter().map(|(_, line, _)| *line).collect();
        assert_eq!(names[..3], ["third", "second", "first"], "{stack}");
        assert_eq!(lines[..3], [8, 5, 2], "{stack}");
        // Columns start at 1 and point at the callee: `Error` of `new Error` (column 15), `third` and `second`
        // (column 5).
        let columns: Vec<u32> = positions.iter().map(|(_, _, column)| *column).collect();
        assert_eq!(columns[..3], [15, 5, 5], "{stack}");
    });
}
