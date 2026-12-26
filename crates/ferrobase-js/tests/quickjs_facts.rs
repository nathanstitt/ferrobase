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

/// The JS half of the product: the module `ferrobase:runtime`.
const SERVER_MODULE: &str = include_str!("../src/server_module.js");

/// The text of `ferrobase:seed-clock`, which `ferrobase:runtime` imports. The engine declares it before the runtime module
/// (`Engine::start_runtime`), and so do the tests.
const SEED_CLOCK_MODULE: &str = include_str!("../../../client/src/seed-clock.js");

/// The fixed text of each instance of `ferrobase:server`.
const INSTANCE_MODULE: &str = include_str!("../src/instance.js");

/// Sets the global that the product's runtime module takes at its load: `__ferrobaseNative` (the shared natives), where
/// `log`, `randomBytes`, `budget` (the check of the `JSON` wrappers) and `setEntry` (the entry function of the calls,
/// which the module gives at its load) do nothing, and `buildJson` is the text of `BuildIdentity::unknown()`.
/// Gives the natives of one package, which the test stages in `ferrobase:runtime` for the instance of `ferrobase:server`:
/// `register` pushes the collection of each registration to `table` and returns its index, and `request`, `requestBytes`
/// and `log` do nothing.
fn set_server_natives<'js>(ctx: &Ctx<'js>, table: &Rc<RefCell<Vec<String>>>) -> Object<'js> {
    let package = Object::new(ctx.clone()).unwrap();
    let table = table.clone();
    let register = Function::new(ctx.clone(), move |record: Object<'_>| {
        let mut table = table.borrow_mut();
        table.push(record.get::<_, String>("collection")?);
        rquickjs::Result::Ok(i32::try_from(table.len() - 1).unwrap())
    })
    .unwrap();
    package.set("register", register).unwrap();
    package.set("log", Function::new(ctx.clone(), || {}).unwrap()).unwrap();
    package.set("request", Function::new(ctx.clone(), || {}).unwrap()).unwrap();
    package.set("requestBytes", Function::new(ctx.clone(), || {}).unwrap()).unwrap();
    let natives = Object::new(ctx.clone()).unwrap();
    natives.set("log", Function::new(ctx.clone(), || {}).unwrap()).unwrap();
    natives.set("randomBytes", Function::new(ctx.clone(), |length: usize| vec![0_u8; length]).unwrap()).unwrap();
    natives.set("budget", Function::new(ctx.clone(), || {}).unwrap()).unwrap();
    natives.set("setEntry", Function::new(ctx.clone(), |_entry: Function<'_>| {}).unwrap()).unwrap();
    // The module parses the build identity at its load, as `set_natives` gives it.
    natives.set("buildJson", ferrobase_data::BuildIdentity::unknown().to_json()).unwrap();
    natives
        .set(
            "setViewGetters",
            Function::new(ctx.clone(), |_buffer: Function<'_>, _offset: Function<'_>, _length: Function<'_>| {}).unwrap(),
        )
        .unwrap();
    ctx.globals().set("__ferrobaseNative", natives).unwrap();
    // The module's `files` names four functions that `web/files.js` of the web script defines, and its `mail` names one
    // that `web/mail.js` defines, and its `push` one that `web/push.js` defines. The facts do not load the web script, so
    // these globals stand in for them; no fact calls them.
    ctx.eval::<(), _>("globalThis.filesPut = globalThis.filesGet = globalThis.filesUrl = globalThis.filesDelete = () => {}").unwrap();
    ctx.eval::<(), _>("globalThis.mailSend = globalThis.pushSend = () => {}").unwrap();
    package
}

/// The entry module of the tests with the product's modules: one registration, and a counter in module state.
const ENTRY: &str = "import { hooks } from 'ferrobase:server'\nlet count = 0\nhooks.before('notes/notes', 'create', () => 'called')\nglobalThis.next = () => ++count\n";

/// Loads `ferrobase:server` (the product's JS) and `ENTRY` into `context`, as `src/runtime.rs` loads a bundle. Gives the
/// name and the message of the error when `ferrobase:server` throws at its load.
async fn load_server_module(context: &AsyncContext, table: &Rc<RefCell<Vec<String>>>) -> Result<(), (Option<String>, Option<String>)> {
    context
        .with(|ctx| {
            let package = set_server_natives(&ctx, table);
            Module::declare(ctx.clone(), "ferrobase:seed-clock", SEED_CLOCK_MODULE).unwrap();
            let (declared, module) = Module::declare(ctx.clone(), "ferrobase:runtime", SERVER_MODULE).and_then(Module::eval).unwrap();
            if module.finish::<()>().is_err() {
                let (name, message, _) = caught(&ctx);
                return Err((name, message));
            }
            declared.get::<_, Function>("stage").unwrap().call::<_, ()>((package,)).unwrap();
            let (_, instance) = Module::declare(ctx.clone(), "ferrobase:server", INSTANCE_MODULE).and_then(Module::eval).unwrap();
            instance.finish::<()>().unwrap();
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
        .args([crate::support::test_path(module_path!(), name).as_str(), "--exact", "--nocapture", "--test-threads=1"])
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

/// An interrupt handler that stops JS always.
async fn interrupt_always(runtime: &AsyncRuntime) {
    runtime.set_interrupt_handler(Some(Box::new(|| true))).await;
}

/// Facts file, section 13.1, J4: the interrupt counter of a context starts at 0, so a new context polls the handler
/// at its first function entry. With a handler that says "stop", no statement of the first evaluation runs.
#[test]
fn a_new_context_polls_the_interrupt_handler_at_its_first_entry() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        interrupt_always(&runtime).await;
        let marks = Marks::default();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let failed = context
            .with(|ctx| {
                set_mark(&ctx, &marks);
                let failed = ctx.eval::<(), _>("mark(1)").is_err();
                drop(ctx.catch());
                failed
            })
            .await;
        assert!(failed, "the first evaluation of a new context was not stopped");
        assert!(marks.borrow().is_empty(), "a statement ran before the first poll: {:?}", marks.borrow());
    });
}

/// When the handler stops JS in a test of `no_js_catches_the_interrupt`.
#[derive(Clone, Copy, PartialEq)]
enum StopAt {
    /// During the evaluation of the source.
    Evaluation,
    /// During the first `idle()` after the evaluation.
    Jobs,
}

/// Runs `source` in a new runtime whose context ran `0` first (a new context polls at its first entry), with the
/// handler at "stop" during `at`. After it, the handler is off and `idle()` runs until `Ok`. Gives the marks and the
/// state of the global promise `p` (`None` when the source sets none).
async fn stopped_source(at: StopAt, source: &str) -> (Vec<i32>, Option<PromiseState>) {
    let runtime = AsyncRuntime::new().unwrap();
    let interrupt = interrupt_while_set(&runtime).await;
    let marks = Marks::default();
    let context = AsyncContext::full(&runtime).await.unwrap();
    context
        .with(|ctx| {
            set_mark(&ctx, &marks);
            ctx.eval::<(), _>("0").unwrap();
            if at == StopAt::Evaluation {
                interrupt.store(true, Ordering::SeqCst);
            }
            if ctx.eval::<(), _>(source).is_err() {
                drop(ctx.catch());
            }
        })
        .await;
    interrupt.store(at == StopAt::Jobs, Ordering::SeqCst);
    let _ = runtime.idle().await;
    interrupt.store(false, Ordering::SeqCst);
    while runtime.idle().await.is_err() {}
    let state = context
        .with(|ctx| ctx.globals().get::<_, rquickjs::Value>("p").ok().and_then(rquickjs::Value::into_promise).map(|p| p.state()))
        .await;
    let marks = marks.borrow().clone();
    drop(context);
    (marks, state)
}

/// Facts file, section 13.1, J6: no JS sees the interrupt: no `catch`, no `finally`, no promise handler, no async
/// function before or after an `await`, no outer async function, no generator `finally` and no microtask. The
/// promise of a stopped job stays pending. `LOOP` is the loop that the interrupt stops.
#[test]
fn no_js_catches_the_interrupt() {
    const LOOP: &str = "for (;;) {}";
    const PENDING: Option<PromiseState> = Some(PromiseState::Pending);
    // The third column is the state of `p`. The source of the fourth row sets `p` after the async function returns its
    // promise; the interrupt stops the function before that, so `p` is never set.
    let cases = [
        (StopAt::Evaluation, "try { LOOP } catch (e) { mark(1) } finally { mark(2) }; mark(3)", None),
        (StopAt::Jobs, "globalThis.p = Promise.resolve().then(() => { LOOP }).catch(() => mark(1)).finally(() => mark(2))", PENDING),
        (
            StopAt::Jobs,
            "globalThis.p = (async () => { try { await null; LOOP } catch (e) { mark(1) } finally { mark(2) } })(); p.catch(() => mark(3))",
            PENDING,
        ),
        (
            StopAt::Evaluation,
            "globalThis.p = (async () => { try { LOOP } catch (e) { mark(1) } finally { mark(2) } })(); p.catch(() => mark(3))",
            None,
        ),
        (
            StopAt::Jobs,
            "const inner = async () => { await null; LOOP }; globalThis.p = (async () => { try { await inner() } catch (e) { mark(1) } finally { mark(2) } })()",
            PENDING,
        ),
        (StopAt::Evaluation, "function* g() { try { yield 1; LOOP } finally { mark(1) } }; for (const x of g()) {}; mark(2)", None),
        (StopAt::Jobs, "queueMicrotask(() => { try { LOOP } catch (e) { mark(1) } finally { mark(2) } })", None),
    ];
    on_one_thread(async {
        for (at, source, expected) in cases {
            let (marks, state) = stopped_source(at, &source.replace("LOOP", LOOP)).await;
            assert!(marks.is_empty(), "{source}: JS ran after the interrupt: {marks:?}");
            assert_eq!(state, expected, "{source}");
        }
    });
}

/// Facts file, section 13.1, J8: server code can throw an error that its own `catch` and `finally` do not see. So an
/// error that JS cannot catch does not mean that the interrupt fired: the engine reads its own flag.
#[test]
fn server_code_can_throw_an_error_that_it_cannot_catch() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let marks = Marks::default();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let failed = context
            .with(|ctx| {
                set_mark(&ctx, &marks);
                let failed = ctx
                    .eval::<(), _>("try { throw new InternalError('mine') } catch (e) { mark(1) } finally { mark(2) }; mark(3)")
                    .is_err();
                drop(ctx.catch());
                failed
            })
            .await;
        assert!(failed, "the evaluation did not fail");
        assert!(marks.borrow().is_empty(), "{:?}", marks.borrow());
    });
}

/// Facts file, section 13.1, J9: `idle()` returns at the first job that throws, and the later jobs stay in the
/// queue. A loop of `idle()` until `Ok` runs each of them.
#[test]
fn idle_returns_at_a_job_that_throws_and_leaves_the_next_jobs() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let marks = Marks::default();
        let context = AsyncContext::full(&runtime).await.unwrap();
        context
            .with(|ctx| {
                set_mark(&ctx, &marks);
                ctx.eval::<(), _>("queueMicrotask(() => { throw new Error('x') }); Promise.resolve().then(() => mark(1))").unwrap();
            })
            .await;
        let first = runtime.idle().await;
        assert!(first.is_err(), "the first idle() did not stop at the job that throws");
        assert!(runtime.is_job_pending().await, "no job is left after the job that throws");
        assert!(marks.borrow().is_empty(), "{:?}", marks.borrow());
        while runtime.idle().await.is_err() {}
        assert_eq!(*marks.borrow(), [1]);
    });
}

/// Facts file, section 13.1, J10: `rquickjs` keeps the exception of a failed job in the runtime, and the exception
/// holds its context. So after the drop of the context of a call whose microtask threw, the objects of that context
/// are still counted. The runtime still drops with no abort (`rquickjs` frees the kept exceptions first).
#[test]
fn a_job_error_keeps_the_context_of_its_call_in_the_runtime() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let first = AsyncContext::full(&runtime).await.unwrap();
        let before = collected(&runtime).await;
        let second = AsyncContext::full(&runtime).await.unwrap();
        second
            .with(|ctx| {
                ctx.eval::<(), _>("globalThis.big = ['x'.repeat(8 << 20)]; queueMicrotask(() => { throw new Error('x') })").unwrap();
            })
            .await;
        let idle = runtime.idle().await;
        assert!(idle.is_err(), "the microtask did not throw");
        drop(idle);
        drop(second);
        let after = collected(&runtime).await;
        println!("obj_count {} before the second context, {} after its drop", before.obj_count, after.obj_count);
        assert!(after.obj_count > before.obj_count, "{} {}", after.obj_count, before.obj_count);
        drop(first);
        drop(runtime);
    });
}

/// Facts file, section 13.1, J15: a call that the interrupt stopped leaves jobs in the queue (a plain job, an async
/// loop, a loop that forks). With the jobs in the queue the object count is above 0. The context and then the runtime
/// drop with no abort, and no job runs.
#[test]
fn a_runtime_drops_with_jobs_in_its_queue_and_runs_none() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let interrupt = interrupt_while_set(&runtime).await;
        let marks = Marks::default();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let source = "Promise.resolve().then(() => mark(1)); (async () => { for (;;) await null })(); \
                      async function f() { for (;;) { await null; f(); f() } }; f(); for (;;) {}";
        let failed = context
            .with(|ctx| {
                set_mark(&ctx, &marks);
                ctx.eval::<(), _>("0").unwrap();
                interrupt.store(true, Ordering::SeqCst);
                let failed = ctx.eval::<(), _>(source).is_err();
                drop(ctx.catch());
                failed
            })
            .await;
        assert!(failed, "the interrupt did not stop the source");
        assert!(runtime.is_job_pending().await, "the stopped call left no job");
        drop(context);
        let left = collected(&runtime).await;
        assert!(left.obj_count > 0, "{}", left.obj_count);
        drop(runtime);
        assert!(marks.borrow().is_empty(), "a job of the dropped runtime ran: {:?}", marks.borrow());
    });
}

/// The source of a call that ends clean: a `FinalizationRegistry`, a `WeakRef`, cyclic garbage, and an async
/// function that awaits the promise of `wait()`.
const CLEAN_CALL: &str = "globalThis.fr = new FinalizationRegistry((v) => v); globalThis.w = new WeakRef({}); \
                          (function () { const o = {}; o.self = o; fr.register(o, 77) })(); \
                          for (let i = 0; i < 1000; i++) { const o = { i }; o.self = o }; \
                          (async () => { await wait() })()";

/// Runs `CLEAN_CALL` in a new context of `runtime`, runs the jobs, and drops the context. `held` keeps the resolve
/// function of `wait()`.
async fn clean_call(runtime: &AsyncRuntime, held: &Held) {
    let context = AsyncContext::full(runtime).await.unwrap();
    context
        .with(|ctx| {
            set_wait(&ctx, held);
            ctx.eval::<(), _>(CLEAN_CALL).unwrap();
        })
        .await;
    runtime.idle().await.unwrap();
    assert!(held.borrow().is_some(), "the call awaits the held promise");
    drop(context);
}

/// Facts file, section 13.1, J16: an empty runtime has the object count 0, and a call that ends clean leaves 0 after
/// the drop of the resolve function that Rust held and of its context, and a GC.
#[test]
fn a_clean_call_leaves_no_object_after_the_drop_of_its_context() {
    on_one_thread(async {
        let empty = AsyncRuntime::new().unwrap();
        assert_eq!(collected(&empty).await.obj_count, 0);
        drop(empty);
        let runtime = AsyncRuntime::new().unwrap();
        let held = Held::default();
        let context = AsyncContext::full(&runtime).await.unwrap();
        context
            .with(|ctx| {
                set_wait(&ctx, &held);
                ctx.eval::<(), _>(CLEAN_CALL).unwrap();
            })
            .await;
        runtime.idle().await.unwrap();
        drop(held.borrow_mut().take());
        drop(context);
        let left = collected(&runtime).await.obj_count;
        if left != 0 {
            // A leftover aborts the drop of the runtime.
            std::mem::forget(held);
            std::mem::forget(runtime);
            panic!("the clean call left {left} objects");
        }
        drop(runtime);
    });
}

/// Facts file, section 13.1, J16 and J17: a resolve function that Rust still holds is seen in the object count after
/// the drop of its context. A runtime that is kept (never dropped) does not abort.
#[test]
fn a_leftover_resolve_function_is_seen_in_obj_count_and_a_kept_runtime_does_not_abort() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let held = Held::default();
        clean_call(&runtime, &held).await;
        let left = collected(&runtime).await.obj_count;
        std::mem::forget(held);
        std::mem::forget(runtime);
        assert!(left > 0, "the held resolve function is not counted: {left}");
    });
}

/// Facts file, section 13.5: two runtimes on one thread with a limit of 16 MiB each. A fills its heap inside a
/// `try`/`catch`: the evaluation fails (the error is not caught), the thrown value is out of memory, and A is not past
/// its limit. B's heap does not change, and B can still allocate.
#[test]
fn the_memory_limit_of_one_runtime_does_not_touch_another_runtime_of_the_thread() {
    const LIMIT: usize = 16 * 1024 * 1024;
    let fill = "let r = 'not caught'; try { const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) } catch (e) { r = 'caught' } r";
    on_one_thread(async {
        let a = AsyncRuntime::new().unwrap();
        a.set_memory_limit(LIMIT).await;
        let b = AsyncRuntime::new().unwrap();
        b.set_memory_limit(LIMIT).await;
        let a_context = AsyncContext::full(&a).await.unwrap();
        let b_context = AsyncContext::full(&b).await.unwrap();
        b_context.with(|ctx| ctx.eval::<(), _>("globalThis.held = 'b'.repeat(8 << 20)").unwrap()).await;
        let b_before = b.memory_usage().await.malloc_size;
        let thrown = a_context
            .with(|ctx| match ctx.eval::<String, _>(fill) {
                Ok(value) => Err(value),
                Err(error) => {
                    assert!(matches!(error, rquickjs::Error::Exception), "{error}");
                    let (name, message, _) = caught(&ctx);
                    Ok((name, message))
                }
            })
            .await;
        let Ok((name, message)) = thrown else { panic!("the evaluation of A did not fail: {thrown:?}") };
        println!("the thrown value at the memory limit of A: name {name:?}, message {message:?}");
        let out_of_memory =
            matches!((name.as_deref(), message.as_deref()), (None, Some("null")) | (Some("InternalError"), Some("out of memory")));
        assert!(out_of_memory, "{name:?} {message:?}");
        let a_size = a.memory_usage().await.malloc_size;
        assert!(a_size <= i64::try_from(LIMIT).unwrap(), "{a_size}");
        assert_eq!(b.memory_usage().await.malloc_size, b_before, "the heap of B changed");
        let allocated: i32 = b_context.with(|ctx| ctx.eval("'c'.repeat(4 << 20).length").unwrap()).await;
        assert_eq!(allocated, 4 << 20);
    });
}

/// Facts file, section 13.5 (corrected 2026-12-09): the memory limit throws one of two values. QuickJS throws
/// `InternalError: out of memory`, which JS cannot catch, when it has memory left to make the error object; when it has
/// none, it throws `null` (`JS_ThrowOutOfMemory`), an ordinary value that a `catch` catches. Which form comes depends on
/// the heap at the failure. Each fill below runs in a new runtime of 16 MiB with the module `ferrobase:server` loaded,
/// as a call runtime: no fill gives a caught `InternalError` or another value, and at least one gives a caught `null`.
#[test]
fn the_null_form_of_the_memory_limit_can_be_caught() {
    const FILLS: [(&str, &str); 5] = [
        ("strings of 64 KiB", "const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length)"),
        ("small objects", "const a = []; for (;;) a.push({ i: a.length })"),
        ("small strings", "const a = []; for (;;) a.push('s' + a.length)"),
        ("strings of 1 KiB", "const a = []; for (;;) a.push('y'.repeat(1024) + a.length)"),
        ("one growing array", "const a = []; for (let i = 0; ; i++) a[i] = i + 0.5"),
    ];
    on_one_thread(async {
        let mut caught_null = Vec::new();
        for (name, fill) in FILLS {
            let runtime = AsyncRuntime::new().unwrap();
            runtime.set_memory_limit(16 * 1024 * 1024).await;
            let context = AsyncContext::full(&runtime).await.unwrap();
            assert_eq!(load_server_module(&context, &Rc::new(RefCell::new(Vec::new()))).await, Ok(()));
            let source = format!("(() => {{ try {{ {fill} }} catch (e) {{ return e === null ? 'null' : 'other: ' + String(e) }} }})()");
            let outcome = context
                .with(|ctx| match ctx.eval::<String, _>(source.as_str()) {
                    Ok(caught) => format!("caught {caught}"),
                    Err(_) => {
                        let (name, message, _) = caught(&ctx);
                        format!("not caught: {name:?} {message:?}")
                    }
                })
                .await;
            println!("{name}: {outcome}");
            let uncatchable = outcome == "not caught: Some(\"InternalError\") Some(\"out of memory\")";
            assert!(uncatchable || outcome == "caught null", "{name}: {outcome}");
            if outcome == "caught null" {
                caught_null.push(name);
            }
            drop(context);
            drop(runtime);
        }
        assert!(!caught_null.is_empty(), "no fill gave the catchable null form");
    });
}

/// G121-(2), ruling R22: a native function that parses a text with `ctx.json_parse` can take the memory failure of that
/// parse with `ctx.catch()`, with no `unsafe`. The uncatchable mark of QuickJS-ng is on the error object, so the error
/// goes with the object: the context holds no exception after the catch, the partial tree is freed, and the call's
/// JS goes on and catches its own errors. Text: `[` + `{}` × 1,000,000 joined by `,` + `]`, in a runtime of 16 MiB
/// with `ferrobase:server` loaded.
#[test]
fn a_native_parse_that_runs_out_of_memory_can_be_taken_in_rust() {
    const LIMIT: usize = 16 * 1024 * 1024;
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        runtime.set_memory_limit(LIMIT).await;
        let context = AsyncContext::full(&runtime).await.unwrap();
        assert_eq!(load_server_module(&context, &Rc::new(RefCell::new(Vec::new()))).await, Ok(()));
        let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let parsed: String = context
            .with(|ctx| {
                let record = seen.clone();
                let parse = Function::new(ctx.clone(), move |ctx: Ctx<'_>, text: String| -> rquickjs::Result<String> {
                    let result = ctx.json_parse(text);
                    let is_exception = matches!(result, Err(rquickjs::Error::Exception));
                    record.borrow_mut().push(format!("exception {is_exception}"));
                    drop(result);
                    let (name, message, _) = caught(&ctx);
                    record.borrow_mut().push(format!("thrown {name:?} {message:?}"));
                    record.borrow_mut().push(format!("has_exception {}", ctx.has_exception()));
                    Ok("taken".to_string())
                })
                .unwrap();
                ctx.globals().set("parseIt", parse).unwrap();
                ctx.eval("parseIt('[' + '{},'.repeat(999999) + '{}]')").unwrap()
            })
            .await;
        let seen = seen.borrow().clone();
        println!("the native parse: {seen:?}");
        assert_eq!(parsed, "taken");
        assert_eq!(seen[0], "exception true");
        let out_of_memory = seen[1] == "thrown None Some(\"null\")" || seen[1] == "thrown Some(\"InternalError\") Some(\"out of memory\")";
        assert!(out_of_memory, "{}", seen[1]);
        assert_eq!(seen[2], "has_exception false");
        let size = runtime.memory_usage().await.malloc_size;
        println!("malloc_size after the native returned: {size}");
        assert!(size <= i64::try_from(LIMIT / 2).unwrap(), "{size}");
        let after: String =
            context.with(|ctx| ctx.eval("(() => { try { throw new Error('x') } catch (e) { return 'caught' } })()").unwrap()).await;
        assert_eq!(after, "caught");
    });
}

/// Facts file, section 13.3 and section 12, fact 1b: two runtimes on one thread, with one `AsyncContext::full` each.
/// Each context is the first of its runtime, so each has `DOMException`, and `ferrobase:server` loads in each with
/// its own table.
#[test]
fn the_first_context_of_each_runtime_has_dom_exception_and_loads_the_server_module() {
    on_one_thread(async {
        let first_runtime = AsyncRuntime::new().unwrap();
        let second_runtime = AsyncRuntime::new().unwrap();
        let first = AsyncContext::full(&first_runtime).await.unwrap();
        let second = AsyncContext::full(&second_runtime).await.unwrap();
        let mut tables = Vec::new();
        for context in [&first, &second] {
            let kind: String = context.with(|ctx| ctx.eval("typeof DOMException").unwrap()).await;
            assert_eq!(kind, "function");
            let table = Rc::new(RefCell::new(Vec::new()));
            assert_eq!(load_server_module(context, &table).await, Ok(()));
            tables.push(table);
        }
        let tables: Vec<Vec<String>> = tables.iter().map(|table| table.borrow().clone()).collect();
        assert_eq!(tables, [["notes/notes"], ["notes/notes"]]);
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

/// A resolver of the facts: it records each `(base, name)` that it sees and refuses `forbidden`.
struct Recording(Arc<Mutex<Vec<(String, String)>>>);

impl rquickjs::loader::Resolver for Recording {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<rquickjs::loader::ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        self.0.lock().unwrap().push((base.to_string(), name.to_string()));
        if name == "forbidden" {
            return Err(rquickjs::Error::new_resolving_message(base, name, "import_refused: forbidden"));
        }
        Ok(name.to_string())
    }
}

/// A loader that refuses each name: the modules of the facts are declared before the first evaluation.
struct Refusing;

impl rquickjs::loader::Loader for Refusing {
    fn load<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<rquickjs::loader::ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, rquickjs::module::Declared>> {
        Err(rquickjs::Error::new_loading_message(name, "nothing loads by name"))
    }
}

/// B8, Q1 (plan 4a-2): `AsyncRuntime::set_loader(resolver, loader)` with `rquickjs::loader::{Resolver, Loader}` (feature
/// `loader`). The resolver sees `(base, name)` of each static import at the `Module::declare` of the importer (not at its
/// evaluation), and of each `import()` when it runs; the loader is asked only for a name that no declared module has, so a
/// module is declared after the modules that it imports; an `Err` of the resolver fails the declare or the `import()`,
/// and the message of the error is the message of the failure.
#[test]
fn a_resolver_sees_each_import() {
    on_one_thread(async {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let runtime = AsyncRuntime::new().unwrap();
        runtime.set_loader(Recording(seen.clone()), Refusing).await;
        let context = AsyncContext::full(&runtime).await.unwrap();
        let pair = |seen: &Arc<Mutex<Vec<(String, String)>>>| seen.lock().unwrap().clone();
        let (value, after_declare, loaded, after_dynamic, refused, (forbidden_static, unloaded)) = context
            .async_with(async |ctx| {
                Module::declare(ctx.clone(), "b", "export const value = 'b'").unwrap();
                let a = Module::declare(ctx.clone(), "a", "import { value } from 'b'; export const seen = value").unwrap();
                // The static imports are resolved at the declare, so the record has the import before the evaluation.
                let after_declare = pair(&seen);
                let (a, promise) = a.eval().unwrap();
                promise.finish::<()>().unwrap();
                let value: String = a.get("seen").unwrap();
                let dynamic = Module::declare(
                    ctx.clone(),
                    "dynamic",
                    "export const loaded = import('b').then((namespace) => namespace.value)
                     export const refused = import('forbidden').then(() => 'passed', (error) => error.message)",
                )
                .unwrap();
                let (dynamic, promise) = dynamic.eval().unwrap();
                promise.finish::<()>().unwrap();
                let loaded = dynamic.get::<_, Promise>("loaded").unwrap().into_future::<String>().await.unwrap();
                let refused = dynamic.get::<_, Promise>("refused").unwrap().into_future::<String>().await.unwrap();
                let after_dynamic = pair(&seen);
                // A static import of the refused name fails at the declare of the importer, with the message of the resolver.
                let declared = Module::declare(ctx.clone(), "c", "import 'forbidden'");
                let forbidden_static =
                    declared.is_err() && caught(&ctx).1.is_some_and(|message| message.contains("import_refused: forbidden"));
                // A name that no declared module has goes to the loader, which refuses it, at the declare.
                let declared = Module::declare(ctx.clone(), "d", "import 'missing'");
                let unloaded = declared.is_err() && caught(&ctx).1.is_some_and(|message| message.contains("nothing loads by name"));
                (value, after_declare, loaded, after_dynamic, refused, (forbidden_static, unloaded))
            })
            .await
            .unwrap();
        assert_eq!(value, "b");
        assert_eq!(after_declare, [("a".to_string(), "b".to_string())]);
        assert!(unloaded);
        assert_eq!(loaded, "b");
        assert!(after_dynamic.contains(&("dynamic".to_string(), "b".to_string())), "{after_dynamic:?}");
        assert!(after_dynamic.contains(&("dynamic".to_string(), "forbidden".to_string())), "{after_dynamic:?}");
        assert!(refused.contains("import_refused: forbidden"), "{refused}");
        assert!(forbidden_static);
    });
}

/// Lane js-utc: a test runs QuickJS in its own process, with no exec to `TZ=UTC`. `.cargo/config.toml` sets `TZ=UTC`
/// (with `force`) for each process that cargo starts, so local time in JS is UTC here whatever the zone of the machine or
/// of the shell. Without it, a `TZ` of the shell reaches QuickJS: under Auckland the first value is
/// `2027-09-25T11:00:00.000Z` (`set_date_fields` reads the offset at the wrong instant).
#[test]
fn in_process_local_time_is_utc() {
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let values: String = context
        .with(|ctx| {
            ctx.eval(
                "JSON.stringify([new Date(2027, 8, 26, 0, 0).toISOString(), new Date('2027-09-26T00:00:00').toISOString(), \
                 new Date(2027, 0, 15).getTimezoneOffset()])",
            )
        })
        .unwrap();
    assert_eq!(values, r#"["2027-09-26T00:00:00.000Z","2027-09-26T00:00:00.000Z",0]"#);
}
