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

/// The JS half of the product's module `ferrobase:server`.
const SERVER_MODULE: &str = include_str!("../src/server_module.js");

/// Sets the global `__ferrobaseNative` that `ferrobase:server` takes at its load: `register` pushes the collection
/// of each registration to `table` and returns its index; `log` and `randomBytes` do nothing.
fn set_server_natives(ctx: &Ctx<'_>, table: &Rc<RefCell<Vec<String>>>) {
    let natives = Object::new(ctx.clone()).unwrap();
    let table = table.clone();
    let register = Function::new(ctx.clone(), move |record: Object<'_>| {
        let mut table = table.borrow_mut();
        table.push(record.get::<_, String>("collection")?);
        rquickjs::Result::Ok(i32::try_from(table.len() - 1).unwrap())
    })
    .unwrap();
    natives.set("register", register).unwrap();
    natives.set("log", Function::new(ctx.clone(), || {}).unwrap()).unwrap();
    natives.set("randomBytes", Function::new(ctx.clone(), |length: usize| vec![0_u8; length]).unwrap()).unwrap();
    ctx.globals().set("__ferrobaseNative", natives).unwrap();
}

/// The entry module of the tests with the product's modules: one registration, and a counter in module state.
const ENTRY: &str = "import { hooks } from 'ferrobase:server'\nlet count = 0\nhooks.before('notes/notes', 'create', () => 'called')\nglobalThis.next = () => ++count\n";

/// Loads `ferrobase:server` (the product's JS) and `ENTRY` into `context`, as `src/runtime.rs` loads a bundle. Gives the
/// name and the message of the error when `ferrobase:server` throws at its load.
async fn load_server_module(context: &AsyncContext, table: &Rc<RefCell<Vec<String>>>) -> Result<(), (Option<String>, Option<String>)> {
    context
        .with(|ctx| {
            set_server_natives(&ctx, table);
            let (_, module) = Module::declare(ctx.clone(), "ferrobase:server", SERVER_MODULE).and_then(Module::eval).unwrap();
            if module.finish::<()>().is_err() {
                let (name, message, _) = caught(&ctx);
                return Err((name, message));
            }
            let (_, loaded) = Module::declare(ctx.clone(), "server/index.js", ENTRY).and_then(Module::eval).unwrap();
            loaded.finish::<()>().unwrap();
            Ok(())
        })
        .await
}

/// Risk 9, fact 1, a difference found with the product's module: QuickJS-ng adds the global `DOMException` to a
/// context of `JS_NewContext` (`AsyncContext::full`) only while the runtime has no class `DOMException`
/// (`JS_AddIntrinsicAToB`). So only the first such context of a runtime has it. A context of
/// `AsyncContext::custom::<intrinsic::All>` gets it each time (and has no `atob`).
#[test]
fn only_the_first_full_context_of_a_runtime_has_the_global_dom_exception() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let first = AsyncContext::full(&runtime).await.unwrap();
        let second = AsyncContext::full(&runtime).await.unwrap();
        let custom = AsyncContext::custom::<rquickjs::context::intrinsic::All>(&runtime).await.unwrap();
        let probe = "[typeof DOMException, typeof atob].join(' ')";
        let mut seen = Vec::new();
        for context in [&first, &second, &custom] {
            seen.push(context.with(|ctx| ctx.eval::<String, _>(probe).unwrap()).await);
        }
        assert_eq!(seen, ["function function", "undefined function", "function undefined"]);
    });
}

/// Risk 9, fact 1, with the product's modules, in contexts made as `src/runtime.rs` makes its one context
/// (`AsyncContext::full`): `ferrobase:server` loads in the first context of a runtime and throws
/// `ReferenceError: DOMException is not defined` in the second.
#[test]
fn the_server_module_does_not_load_in_a_second_full_context_of_a_runtime() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let first = AsyncContext::full(&runtime).await.unwrap();
        let second = AsyncContext::full(&runtime).await.unwrap();
        let tables = [Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new()))];
        let loaded_first = load_server_module(&first, &tables[0]).await;
        let loaded_second = load_server_module(&second, &tables[1]).await;
        assert_eq!(loaded_first, Ok(()));
        assert_eq!(loaded_second, Err((Some("ReferenceError".to_string()), Some("DOMException is not defined".to_string()))));
    });
}

/// Risk 9, fact 1, with the product's modules: in two contexts that each have `DOMException`
/// (`AsyncContext::custom::<intrinsic::All>`), `ferrobase:server` and an entry module load in each, as
/// `src/runtime.rs` loads them in its one context. Each context fills its own table of registrations, and the module
/// state of the entry is separate. (This states what the engine does; the choice of the context's intrinsics is
/// not made here.)
#[test]
fn the_server_module_loads_in_a_second_context_with_its_own_table_and_module_state() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let first = AsyncContext::custom::<rquickjs::context::intrinsic::All>(&runtime).await.unwrap();
        let second = AsyncContext::custom::<rquickjs::context::intrinsic::All>(&runtime).await.unwrap();
        let mut tables = Vec::new();
        for context in [&first, &second] {
            let table = Rc::new(RefCell::new(Vec::new()));
            assert_eq!(load_server_module(context, &table).await, Ok(()));
            tables.push(table);
        }
        runtime.idle().await.unwrap();
        let one: i32 = first.with(|ctx| ctx.eval("next()").unwrap()).await;
        let two: i32 = first.with(|ctx| ctx.eval("next()").unwrap()).await;
        let other: i32 = second.with(|ctx| ctx.eval("next()").unwrap()).await;
        assert_eq!((one, two, other), (1, 2, 1));
        let tables: Vec<Vec<String>> = tables.iter().map(|table| table.borrow().clone()).collect();
        assert_eq!(tables, [["notes/notes"], ["notes/notes"]]);
    });
}

/// Risk 9, fact 1: a change to a built-in prototype or a global of one context is not seen in another context of
/// the same runtime.
#[test]
fn a_change_to_the_built_ins_of_one_context_is_not_seen_in_another_context() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let a = AsyncContext::full(&runtime).await.unwrap();
        let b = AsyncContext::full(&runtime).await.unwrap();
        let in_a: String = a
            .with(|ctx| {
                ctx.eval("Array.prototype.leak = 7; Object.prototype.leak2 = 8; globalThis.g = 1; String([[].leak, ({}).leak2, g])")
                    .unwrap()
            })
            .await;
        let in_b: String =
            b.with(|ctx| ctx.eval("String([[].leak === undefined, ({}).leak2 === undefined, typeof g === 'undefined'])").unwrap()).await;
        assert_eq!((in_a.as_str(), in_b.as_str()), ("7,8,1", "true,true,true"));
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

/// Risk 9, fact 3, its safe half: a context whose jobs ran to their end and that awaits a promise that nothing
/// resolves is dropped with the resolve function that Rust held. With no job of it in the queue, its JS never runs
/// again, the engine's own counters show its memory and its objects free, and another context of the runtime still
/// runs. (A job that is still in the queue at the drop does run: see
/// `a_job_left_in_the_queue_by_a_stopped_call_runs_at_the_start_of_the_next_turn`.)
#[test]
fn a_dropped_context_with_a_promise_that_nothing_resolves_runs_no_js_and_frees_its_memory() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let marks = Marks::default();
        let other = AsyncContext::full(&runtime).await.unwrap();
        runtime.run_gc().await;
        let baseline = runtime.memory_usage().await;
        let dropped = AsyncContext::full(&runtime).await.unwrap();
        let held = Held::default();
        dropped
            .with(|ctx| {
                set_wait(&ctx, &held);
                set_mark(&ctx, &marks);
                let source = "globalThis.held = ['x'.repeat(8 << 20)]; Promise.resolve().then(() => mark(1)); (async () => { await wait(); mark(9) })()";
                ctx.eval::<(), _>(source).unwrap();
            })
            .await;
        runtime.idle().await.unwrap();
        assert_eq!(*marks.borrow(), [1], "the queued job of the context ran to its end before the drop");
        assert!(held.borrow().is_some(), "the context awaits the held promise");
        let held_bytes = runtime.memory_usage().await.malloc_size;
        drop(held.borrow_mut().take());
        drop(dropped);
        runtime.run_gc().await;
        runtime.idle().await.unwrap();
        let freed = runtime.memory_usage().await;
        println!(
            "malloc_size: {held_bytes} with the context, {} after its drop; obj_count {} before the context, {} after its drop",
            freed.malloc_size, baseline.obj_count, freed.obj_count
        );
        assert_eq!(*marks.borrow(), [1], "the dropped context ran JS");
        assert!(freed.malloc_size < held_bytes - (4 << 20), "held {held_bytes} bytes, {} after the drop", freed.malloc_size);
        assert_eq!(freed.obj_count, baseline.obj_count, "the objects of the dropped context are free");
        let after: i32 = other.with(|ctx| ctx.eval("1 + 1").unwrap()).await;
        assert_eq!(after, 2);
    });
}

/// An interrupt handler that stops JS while the returned flag is set.
async fn interrupt_while_set(runtime: &AsyncRuntime) -> Arc<std::sync::atomic::AtomicBool> {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler = flag.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || handler.load(Ordering::SeqCst)))).await;
    flag
}

/// Risk 9, fact 3, what the engine does (it is not what the spec first stated): an interrupt stops a job of
/// context A inside `idle()` while A has one more job in the queue. `idle()` returns the error, and the job stays
/// in the runtime's one queue (`JS_EnqueueJob` keeps the job's context alive). A is dropped. B queues its own job.
/// The next `idle()` runs A's job first, then B's.
#[test]
fn a_job_left_in_the_queue_by_a_stopped_call_runs_at_the_start_of_the_next_turn() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let interrupt = interrupt_while_set(&runtime).await;
        let marks = Marks::default();
        let a = AsyncContext::full(&runtime).await.unwrap();
        let b = AsyncContext::full(&runtime).await.unwrap();
        a.with(|ctx| {
            set_mark(&ctx, &marks);
            ctx.eval::<(), _>("Promise.resolve().then(() => { Promise.resolve().then(() => mark(1)); for (;;) {} })").unwrap();
        })
        .await;
        interrupt.store(true, Ordering::SeqCst);
        let stopped = runtime.idle().await;
        interrupt.store(false, Ordering::SeqCst);
        assert!(stopped.is_err(), "the interrupt stopped the job of A");
        assert!(marks.borrow().is_empty(), "the next job of A did not run in the stopped idle()");
        drop(a);
        runtime.run_gc().await;
        b.with(|ctx| {
            set_mark(&ctx, &marks);
            ctx.eval::<(), _>("Promise.resolve().then(() => mark(2))").unwrap();
        })
        .await;
        runtime.idle().await.unwrap();
        assert_eq!(*marks.borrow(), [1, 2], "the job of the dropped context A runs first, in the turn of B");
    });
}

/// Risk 9, fact 3, the clock of the left job: the job that a stopped call of A left in the queue runs in the next
/// turn, under that turn's interrupt. The interrupt for the turn of B stops the loop of A's job; that `idle()`
/// returns the error and B's own job does NOT run in it. B's job runs in the `idle()` after that.
#[test]
fn a_left_job_runs_under_the_interrupt_of_the_next_turn_and_holds_the_job_of_that_turn() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let interrupt = interrupt_while_set(&runtime).await;
        let marks = Marks::default();
        let a = AsyncContext::full(&runtime).await.unwrap();
        let b = AsyncContext::full(&runtime).await.unwrap();
        a.with(|ctx| {
            set_mark(&ctx, &marks);
            let source = "Promise.resolve().then(() => { Promise.resolve().then(() => { mark(1); for (;;) {} }); for (;;) {} })";
            ctx.eval::<(), _>(source).unwrap();
        })
        .await;
        interrupt.store(true, Ordering::SeqCst);
        let first = runtime.idle().await;
        interrupt.store(false, Ordering::SeqCst);
        assert!(first.is_err(), "the interrupt stopped the first job of A");
        drop(a);
        runtime.run_gc().await;
        b.with(|ctx| {
            set_mark(&ctx, &marks);
            ctx.eval::<(), _>("Promise.resolve().then(() => mark(2))").unwrap();
        })
        .await;
        // The turn of B: its interrupt is set, as when the turn of B reaches its end.
        interrupt.store(true, Ordering::SeqCst);
        let turn_of_b = runtime.idle().await;
        interrupt.store(false, Ordering::SeqCst);
        assert!(turn_of_b.is_err(), "the interrupt of the turn of B stopped the loop of A's left job");
        assert_eq!(*marks.borrow(), [1], "A's left job ran; B's job did not run in that idle()");
        runtime.idle().await.unwrap();
        assert_eq!(*marks.borrow(), [1, 2]);
    });
}

/// The memory counters of a runtime after `run_gc`.
async fn collected(runtime: &AsyncRuntime) -> rquickjs::runtime::MemoryUsage {
    runtime.run_gc().await;
    runtime.memory_usage().await
}

/// Makes a context that holds 8 MiB and awaits the promise of `wait()`, whose resolve function `held` keeps.
async fn awaiting_context(runtime: &AsyncRuntime, held: &Held) -> AsyncContext {
    let context = AsyncContext::full(runtime).await.unwrap();
    context
        .with(|ctx| {
            set_wait(&ctx, held);
            ctx.eval::<(), _>("globalThis.big = ['x'.repeat(8 << 20)]; (async () => { await wait() })()").unwrap();
        })
        .await;
    runtime.idle().await.unwrap();
    assert!(held.borrow().is_some(), "the context awaits the held promise");
    context
}

/// Risk 9, the drop order (safe case): a resolve function that Rust holds keeps its context and its memory after
/// the drop of the context. Its drop before the drop of the runtime frees them, and the runtime drops.
#[test]
fn a_resolve_function_dropped_after_its_context_frees_the_context() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let baseline = collected(&runtime).await;
        let held = Held::default();
        let context = awaiting_context(&runtime, &held).await;
        drop(context);
        let kept = collected(&runtime).await;
        drop(held.borrow_mut().take());
        let freed = collected(&runtime).await;
        println!("malloc_size: {} with the resolve function, {} after its drop", kept.malloc_size, freed.malloc_size);
        assert!(kept.malloc_size > baseline.malloc_size + (8 << 20), "the held resolve function keeps the context");
        assert!(freed.malloc_size < kept.malloc_size - (4 << 20));
        assert_eq!(freed.obj_count, baseline.obj_count);
        drop(runtime);
    });
}

/// Risk 9, the drop order (safe case): a `Persistent` of a plain object outlives its context, and its drop before
/// the drop of the runtime frees the memory.
#[test]
fn a_persistent_that_outlives_its_context_and_not_the_runtime_is_safe() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let baseline = collected(&runtime).await;
        let context = AsyncContext::full(&runtime).await.unwrap();
        let kept = context
            .with(|ctx| {
                ctx.eval::<(), _>("globalThis.big = ['x'.repeat(8 << 20)]").unwrap();
                Persistent::save(&ctx, ctx.globals().get::<_, Object>("big").unwrap())
            })
            .await;
        drop(context);
        let while_kept = collected(&runtime).await;
        drop(kept);
        let freed = collected(&runtime).await;
        assert!(while_kept.malloc_size > baseline.malloc_size + (8 << 20), "the Persistent keeps the 8 MiB");
        assert!(freed.malloc_size < while_kept.malloc_size - (4 << 20));
        assert_eq!(freed.obj_count, baseline.obj_count);
        drop(runtime);
    });
}

/// The environment variable that makes this test binary run one aborting case in a child process.
const ABORT_CASE: &str = "FERROBASE_FACTS_ABORT_CASE";

/// The line that a child prints just before the drop of the runtime.
const BEFORE_RUNTIME_DROP: &str = "the case drops the runtime now";

/// In the child (the variable is set): runs `case`, which must end by the drop of the runtime. In the parent: runs
/// the test `name` of this binary in a child process and asserts that the child reached the drop of the runtime
/// and that the process aborted at QuickJS's assertion of `JS_FreeRuntime`.
#[cfg(unix)]
fn assert_aborts(name: &str, case: impl std::future::Future<Output = ()>) {
    use std::os::unix::process::ExitStatusExt;
    if std::env::var_os(ABORT_CASE).is_some() {
        on_one_thread(case);
        println!("the runtime dropped with no abort");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env(ABORT_CASE, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains(BEFORE_RUNTIME_DROP), "the child did not reach the drop of the runtime:\n{stdout}\n{stderr}");
    assert_eq!(output.status.signal(), Some(6), "the child did not abort (SIGABRT):\n{stdout}\n{stderr}");
    assert!(stderr.contains("list_empty(&rt->gc_obj_list)"), "{stderr}");
}

/// Risk 9, the drop order (aborting case): the context is dropped, and the resolve function that a native closure
/// of the context also holds (through the shared cell) is kept to the drop of the runtime. The cycle keeps the
/// context, and the drop of the runtime aborts the process.
#[cfg(unix)]
#[test]
fn a_held_resolve_function_in_a_cycle_to_the_runtime_drop_aborts_the_process() {
    assert_aborts("a_held_resolve_function_in_a_cycle_to_the_runtime_drop_aborts_the_process", async {
        let runtime = AsyncRuntime::new().unwrap();
        let held = Held::default();
        let context = awaiting_context(&runtime, &held).await;
        drop(context);
        drop(held);
        println!("{BEFORE_RUNTIME_DROP}");
        drop(runtime);
    });
}

/// Risk 9, the drop order (aborting case): a `Persistent` of a plain function that outlives the runtime aborts the
/// process at the drop of the runtime.
#[cfg(unix)]
#[test]
fn a_persistent_that_outlives_the_runtime_aborts_the_process() {
    assert_aborts("a_persistent_that_outlives_the_runtime_aborts_the_process", async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let kept = context.with(|ctx| Persistent::save(&ctx, ctx.eval::<Function, _>("() => 1").unwrap())).await;
        drop(context);
        println!("{BEFORE_RUNTIME_DROP}");
        drop(runtime);
        // Not reached when the fact holds; a drop of `kept` with no runtime is not safe.
        std::mem::forget(kept);
    });
}

/// Risk 9, the drop order (aborting case): a native closure that captures a `Persistent` of its own context's
/// global object, with no promise at all, makes a cycle that the GC cannot see; the drop of the runtime aborts.
#[cfg(unix)]
#[test]
fn a_native_closure_that_holds_a_persistent_of_its_context_aborts_the_process() {
    assert_aborts("a_native_closure_that_holds_a_persistent_of_its_context_aborts_the_process", async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        context
            .with(|ctx| {
                let global = Persistent::save(&ctx, ctx.globals());
                let keep = Function::new(ctx.clone(), move || {
                    let _ = &global;
                })
                .unwrap();
                ctx.globals().set("keep", keep).unwrap();
            })
            .await;
        drop(context);
        runtime.run_gc().await;
        println!("{BEFORE_RUNTIME_DROP}");
        drop(runtime);
    });
}

/// Risk 9, a fact of the turn limit: an interrupt stops the JS of one context, and when the interrupt handler
/// returns false again, the other context and the interrupted context of the same runtime both run JS. The loop of
/// A has an end (10^7 turns), so a handler that never stops it makes the evaluation return, and the test fails
/// instead of a hang.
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
                let error = ctx.eval::<(), _>("for (let i = 0; i < 1e7; i++) {}").expect_err("the interrupt did not stop the loop");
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
