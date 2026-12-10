//! Runs package server code (one bundled script) in QuickJS and exposes it as
//! `ferrobase_data::Hooks`. A row crosses the boundary as JSON text only, so no
//! value is ever part of script text. A hook sees each value as JavaScript: a `json` field as the
//! object, array or plain value it holds, a `bool` as a boolean and a `date` as a number.
//!
//! `evaluate_pure` runs one script (a package's schema bundle) in a context with no clock, no random
//! source and no I/O, and returns its result as JSON text.
//!
//! `RuntimeThread` runs the server bundle of part 3a (`server/index.js`, an ES module) on its own thread, with the
//! module `ferrobase:server`, and gives its registration table (`Registrations`). The thread runs calls (`CallStart`),
//! one at a time: a write thread (`RuntimeKind::Write`) has one runtime for its calls, and a shared thread
//! (`RuntimeKind::Shared`) gives each call a runtime of its own. `HookRuntime` is the thin slice's runtime; Task 14
//! removes it.
//!
//! `Pool` holds the runtimes of an app's server code and implements `ferrobase_data::ServerCode`: a client batch that
//! can need a hook takes a write runtime (`Lease`) from one queue in arrival order, runs its guards before the
//! transaction, and runs its hooks on that runtime inside the transaction.
//!
//! A known open class: the engine does not poll the interrupt handler in some of its native loops (`join`, `sort`, a
//! spread and others on a sparse array or an array-like with a length of 2^32 or more; `tests/native_loops.rs` lists
//! them). A load that reaches one ends with `LoadError::Timeout` after its limit plus `THREAD_GRACE`, and its thread is
//! abandoned. A bounded native call that runs longer than that is abandoned though it would end; such a thread ends
//! later by itself and frees its runtime. A call in an endless native loop holds one core and its memory until the
//! process ends. Only a patch of the engine or a runtime in a separate process closes the class; the owner decides.

mod call;
mod engine;
mod error;
mod lease;
mod pool;
mod primitives;
mod pure;
mod queue;
mod runtime;
mod shared;
mod table;
mod watchdog;

pub use call::{CallEnd, CallEvent, CallStart, CallTarget, EventSink, RuntimeKind, ThreadGone, TimeoutOf};
pub use error::LoadError;
pub use lease::Lease;
pub use pool::{Pool, PoolCounts, PoolError, PoolSettings, SessionFor, WAIT_GUARD};
pub use pure::{MAX_RESULT_BYTES, evaluate_pure};
pub use runtime::{
    LOG_BUDGET_BYTES, MAX_KEPT_RUNTIMES, MAX_LOG_TEXT_BYTES, RuntimeSettings, RuntimeThread, THREAD_GRACE, abandoned_threads,
    kept_runtimes, kept_runtimes_full,
};
#[cfg(feature = "test-support")]
pub use shared::SharedTestCounts;
pub use shared::{CallError, Class, Place, TopCall};
pub use table::{
    Bundle, MAX_ADDRESS_BYTES, MAX_JOB_ATTEMPTS, MAX_JOB_NAME_BYTES, MAX_OPERATION_BYTES, MAX_POSITION_BYTES, MAX_REGISTRATIONS,
    RawRegistration, Registration, RegistrationKind, Registrations,
};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use error::{Thrown, describe};
use ferrobase_data::{CollectionName, Hooks, Row, Value as RowValue, database::HookError};
use rquickjs::{Context, Function, Runtime};
use runtime::{CONSOLE, limited_runtime};
use serde_json::Value;

/// The time that loading a bundle may take. Loading runs once, at start; a short limit would make
/// the start fail on a loaded machine, so this is separate from (and larger than) the limit for a hook call.
pub const LOAD_LIMIT: Duration = Duration::from_secs(5);

/// A fixed script; the collection, hook name and rows are arguments, never text.
const GLUE: &str = r#"
(collection, hook, rowJson, oldJson) => {
    const fn = globalThis.__ferrobaseHooks?.[collection]?.[hook]
    if (typeof fn !== 'function') return rowJson
    const result = fn(JSON.parse(rowJson), oldJson == null ? undefined : JSON.parse(oldJson))
    if (result !== null && typeof result === 'object' && typeof result.then === 'function') {
        throw new Error(`${collection}.${hook} must not be async: a hook returns the row, not a promise`)
    }
    if (result === null || typeof result !== 'object' || Array.isArray(result)) {
        throw new Error(`${collection}.${hook} must return the row (an object)`)
    }
    return JSON.stringify(result)
}
"#;

/// The keys of the hook table; a missing table has none.
const HOOK_KEYS: &str = "() => Object.keys(globalThis.__ferrobaseHooks ?? {})";

/// A QuickJS runtime with one loaded hook bundle, used as `Hooks` by the database's writer thread.
///
/// It cannot move between threads: make it on the thread that calls the hooks. Each call has a time
/// limit and the runtime a memory limit of 64 MiB. A hook's `console.log` goes to the log at `info`.
pub struct HookRuntime {
    // The runtime must outlive the context and owns the interrupt handler.
    _runtime: Runtime,
    context: Context,
    limit: Duration,
    deadline: Arc<Mutex<Option<Instant>>>,
    interrupted: Arc<AtomicBool>,
}

impl HookRuntime {
    /// Loads `bundle`, with 5 seconds for the load. `limit` is the time limit for each hook call.
    ///
    /// # Errors
    ///
    /// The bundle throws or runs past the load limit (`LoadError::Bundle`), or QuickJS fails.
    pub fn new(bundle: &str, limit: Duration) -> Result<HookRuntime, LoadError> {
        HookRuntime::with_limits(bundle, LOAD_LIMIT, limit)
    }

    /// Like `new`, with the load limit given.
    ///
    /// # Errors
    ///
    /// As for `new`.
    pub fn with_limits(bundle: &str, load_limit: Duration, limit: Duration) -> Result<HookRuntime, LoadError> {
        let (runtime, deadline, interrupted) = limited_runtime()?;
        let context = Context::full(&runtime)?;
        *deadline.lock().map_err(|_| LoadError::Poisoned)? = Some(Instant::now() + load_limit);
        let loaded = context.with(|ctx| -> Result<Result<(), Thrown>, LoadError> {
            let native = Function::new(ctx.clone(), |line: String| tracing::info!(target: "ferrobase::hook", "{line}"))?;
            let make_console: Function = ctx.eval(CONSOLE)?;
            let console: rquickjs::Value = make_console.call((native,))?;
            ctx.globals().set("console", console)?;
            if let Err(error) = ctx.eval::<(), _>(bundle) {
                return Ok(Err(Thrown::of(&ctx, error)));
            }
            let glue: Function = ctx.eval(GLUE).map_err(|e| LoadError::Glue(describe(&ctx, e)))?;
            ctx.globals().set("__ferrobaseCall", glue)?;
            Ok(Ok(()))
        })?;
        *deadline.lock().map_err(|_| LoadError::Poisoned)? = None;
        loaded.map_err(|thrown| thrown.into_load_error(interrupted.load(Ordering::SeqCst), load_limit))?;
        Ok(HookRuntime { _runtime: runtime, context, limit, deadline, interrupted })
    }

    /// The keys of the bundle's hook table, in its order: the address `<package>/<collection>` of
    /// each collection that has hooks. The caller checks them against the schema.
    ///
    /// # Errors
    ///
    /// The bundle replaced the table with a value that is not an object of collection hooks.
    pub fn hooked_collections(&self) -> Result<Vec<String>, LoadError> {
        self.context.with(|ctx| {
            let keys: Function = ctx.eval(HOOK_KEYS).map_err(|e| LoadError::Glue(describe(&ctx, e)))?;
            keys.call::<_, Vec<String>>(()).map_err(|e| LoadError::Glue(describe(&ctx, e)))
        })
    }

    /// Runs one hook in a span with its collection and name; the span records the duration and the outcome, never the row.
    fn call(&mut self, collection: &str, hook: &str, row: &Row, old: Option<&Row>) -> Result<Row, HookError> {
        let span = tracing::debug_span!("hook", collection, hook, duration_us = tracing::field::Empty, outcome = tracing::field::Empty);
        let _entered = span.enter();
        let started = Instant::now();
        let result = self.run(collection, hook, row, old);
        let outcome = match &result {
            Ok(_) => "ok",
            Err(HookError::Timeout) => "timeout",
            Err(_) => "rejected",
        };
        span.record("duration_us", u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
        span.record("outcome", outcome);
        result
    }

    fn run(&mut self, collection: &str, hook: &str, row: &Row, old: Option<&Row>) -> Result<Row, HookError> {
        let row_json = to_json(row)?;
        let old_json = old.map(to_json).transpose()?;
        *self.deadline.lock().map_err(poisoned)? = Some(Instant::now() + self.limit);
        self.interrupted.store(false, Ordering::SeqCst);
        let outcome = self.context.with(|ctx| -> Result<String, String> {
            let call: Function = ctx.globals().get("__ferrobaseCall").map_err(|e| e.to_string())?;
            // The one reading of a thrown value: QuickJS at the memory limit throws `null` or `InternalError: out of
            // memory` (which of the two depends on the allocator of the system); each is out of memory.
            call.call::<_, String>((collection, hook, row_json, old_json)).map_err(|e| match Thrown::of(&ctx, e) {
                Thrown::OutOfMemory => "out of memory".to_string(),
                Thrown::Message(message) => message,
            })
        });
        *self.deadline.lock().map_err(poisoned)? = None;
        match outcome {
            Ok(json) => {
                parse_row(&json).map_err(|e| HookError::Rejected(format!("{collection}.{hook} returned a row that cannot be stored: {e}")))
            }
            Err(_) if self.interrupted.load(Ordering::SeqCst) => Err(HookError::Timeout),
            Err(message) => Err(HookError::Rejected(message)),
        }
    }
}

/// The bundle's `__ferrobaseHooks` table is keyed by the collection's address `<package>/<collection>`,
/// so the hooks of one package never run for a collection of another package with the same short name.
impl Hooks for HookRuntime {
    fn before_create(&mut self, collection: &CollectionName, row: Row) -> Result<Row, HookError> {
        self.call(&collection.to_string(), "beforeCreate", &row, None)
    }

    fn before_update(&mut self, collection: &CollectionName, new: Row, old: &Row) -> Result<Row, HookError> {
        self.call(&collection.to_string(), "beforeUpdate", &new, Some(old))
    }
}

/// Each value as `Value::from_json` reads it: an array or an object stays a JSON value, and the
/// database's type check refuses it for a field that is not `json`, as for a client's row.
fn parse_row(json: &str) -> Result<Row, String> {
    let Value::Object(fields) = serde_json::from_str(json).map_err(|e| e.to_string())? else {
        return Err("the hook result is not an object".into());
    };
    Ok(fields.into_iter().map(|(name, value)| (name, RowValue::from_json(value))).collect())
}

fn to_json(row: &Row) -> Result<String, HookError> {
    serde_json::to_string(row).map_err(|e| HookError::Rejected(format!("row cannot be sent to a hook: {e}")))
}

fn poisoned<T>(_: T) -> HookError {
    HookError::Rejected("hook runtime state is poisoned".into())
}
