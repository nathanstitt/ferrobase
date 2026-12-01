//! Runs package server code (one bundled script) in QuickJS and exposes it as
//! `ferrobase_data::Hooks`. A row crosses the boundary as JSON text only, so no
//! value is ever part of script text.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrobase_data::{CollectionName, HookError, Hooks, Row, Value as RowValue};
use rquickjs::{Context, Ctx, Function, Runtime};
use serde_json::Value;

/// The time that loading the bundle may take. Loading runs once, at start; a short limit would make
/// the start fail on a loaded machine, so this is separate from (and larger than) the limit for a hook call.
const LOAD_LIMIT: Duration = Duration::from_secs(5);
const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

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

/// Turns every argument into text in JS so the native function takes one string and cannot throw.
const CONSOLE: &str = r#"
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

/// Why `HookRuntime::new` or `with_limits` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoadError {
    /// QuickJS itself failed: making the runtime, the context or the console.
    #[error("the QuickJS engine failed")]
    Engine(#[from] rquickjs::Error),
    /// The bundle threw, or ran past the load limit. The message is the thrown value's text.
    #[error("hook bundle failed to load: {0}")]
    Bundle(String),
    /// The fixed glue script failed to load: a bug in this crate, or a bundle that broke a global it needs.
    #[error("hook glue failed to load: {0}")]
    Glue(String),
    /// A thread panicked while it held the deadline lock.
    #[error("the deadline lock is poisoned")]
    Poisoned,
}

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
        let runtime = Runtime::new()?;
        runtime.set_memory_limit(MEMORY_LIMIT);
        let deadline: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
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
        let context = Context::full(&runtime)?;
        *deadline.lock().map_err(|_| LoadError::Poisoned)? = Some(Instant::now() + load_limit);
        context.with(|ctx| -> Result<(), LoadError> {
            let native = Function::new(ctx.clone(), |line: String| tracing::info!(target: "ferrobase::hook", "{line}"))?;
            let make_console: Function = ctx.eval(CONSOLE)?;
            let console: rquickjs::Value = make_console.call((native,))?;
            ctx.globals().set("console", console)?;
            ctx.eval::<(), _>(bundle).map_err(|e| LoadError::Bundle(describe(&ctx, e)))?;
            let glue: Function = ctx.eval(GLUE).map_err(|e| LoadError::Glue(describe(&ctx, e)))?;
            ctx.globals().set("__ferrobaseCall", glue)?;
            Ok(())
        })?;
        *deadline.lock().map_err(|_| LoadError::Poisoned)? = None;
        Ok(HookRuntime { _runtime: runtime, context, limit, deadline, interrupted })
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
            call.call::<_, String>((collection, hook, row_json, old_json)).map_err(|e| describe(&ctx, e))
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

/// A package's `server.ts` names its hooks by the short name of the collection, as the bundle's
/// `__ferrobaseHooks` table keeps them.
impl Hooks for HookRuntime {
    fn before_create(&mut self, collection: &CollectionName, row: Row) -> Result<Row, HookError> {
        self.call(collection.short(), "beforeCreate", &row, None)
    }

    fn before_update(&mut self, collection: &CollectionName, new: Row, old: &Row) -> Result<Row, HookError> {
        self.call(collection.short(), "beforeUpdate", &new, Some(old))
    }
}

/// Converts by hand instead of deserializing `Row`: serde's untagged enums cannot read
/// numbers when any crate in the build turns on serde_json's `arbitrary_precision`.
fn parse_row(json: &str) -> Result<Row, String> {
    let Value::Object(fields) = serde_json::from_str(json).map_err(|e| e.to_string())? else {
        return Err("the hook result is not an object".into());
    };
    fields
        .into_iter()
        .map(|(name, value)| {
            let value = match value {
                Value::Null => RowValue::Null,
                Value::Bool(b) => RowValue::Bool(b),
                Value::String(text) => RowValue::Text(text),
                Value::Number(n) => match n.as_i64() {
                    Some(int) => RowValue::Int(int),
                    None => RowValue::Real(n.as_f64().ok_or_else(|| format!("{name} is not a usable number"))?),
                },
                Value::Array(_) | Value::Object(_) => return Err(format!("{name} must be a string, number, boolean or null")),
            };
            Ok((name, value))
        })
        .collect()
}

fn to_json(row: &Row) -> Result<String, HookError> {
    serde_json::to_string(row).map_err(|e| HookError::Rejected(format!("row cannot be sent to a hook: {e}")))
}

fn poisoned<T>(_: T) -> HookError {
    HookError::Rejected("hook runtime state is poisoned".into())
}

/// The message of a thrown JS value, or the Rust-side error text when nothing was thrown.
fn describe(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if !matches!(error, rquickjs::Error::Exception) {
        return error.to_string();
    }
    let thrown = ctx.catch();
    if let Some(message) = thrown.as_exception().and_then(rquickjs::Exception::message) {
        return message;
    }
    thrown.into_string().and_then(|s| s.to_string().ok()).unwrap_or_else(|| "hook threw a non-error value".into())
}
