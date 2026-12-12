//! A pure evaluation: one script in a fresh context with no clock, no random source and no I/O.
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use rquickjs::{
    Context, Function, Value,
    context::intrinsic::{Eval, Json, MapSet, Promise, Proxy, RegExp, RegExpCompiler},
};

use crate::LoadError;
use crate::error::{Thrown, describe};
use crate::runtime::limited_runtime;

/// The largest JSON text that `evaluate_pure` returns: 8 MiB.
pub const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;

/// Runs before the script. QuickJS's base objects (`Object`, `Array`, `Math`, `JSON` and the like)
/// plus the chosen intrinsics have no I/O, no timer and no host object. What stays and is not pure is
/// replaced here: the clock (`Date`, a getter that throws, so that `new Date(0)` fails too), the
/// random source, and run-time compilation (`eval`, the `Function` constructors), which also defeats
/// the static bundle. `queueMicrotask` is removed: a schema has no async work.
const SETUP: &str = r"
(() => {
    const impure = (name, why) => {
        const message = name + ' is not available: a schema must be pure (' + why + ')'
        return function () { throw new Error(message) }
    }
    Object.defineProperty(globalThis, 'Date', { get: impure('Date', 'it cannot read the clock'), configurable: false, enumerable: false })
    Object.defineProperty(Math, 'random', { value: impure('Math.random', 'it has no random source'), writable: false, configurable: false })
    const compile = impure('The Function constructor', 'it cannot compile code at run time')
    for (const fn of [function () {}, function* () {}, async function () {}, async function* () {}]) {
        Object.defineProperty(Object.getPrototypeOf(fn), 'constructor', { value: compile, writable: false, configurable: false })
    }
    Object.defineProperty(globalThis, 'Function', { value: compile, writable: false, configurable: false, enumerable: false })
    delete globalThis.eval
    delete globalThis.queueMicrotask
})()
";

/// Taken before the script runs, so that the script cannot replace `JSON.stringify` for it.
const TO_JSON: &str = r"
(() => {
    const stringify = JSON.stringify
    return (value) => {
        const text = stringify(value)
        if (typeof text !== 'string') {
            throw new Error('the value is ' + (typeof value) + ', not a JSON value')
        }
        return text
    }
})()
";

const ASYNC_WORK: &str = "the script left asynchronous work (a promise callback, an await or an import()): a schema must be synchronous";

/// Runs `bundle` in a fresh QuickJS context with no clock, no random source and no I/O, and returns
/// the value of its last expression (the value of a bundle that is one IIFE) as JSON text.
///
/// The context has `Object`, `Array`, `JSON`, `Proxy`, `Map`, `Set`, `WeakMap`, `WeakSet`, `Promise`,
/// `RegExp` and the other base objects of QuickJS (no typed arrays, `WeakRef` or `Intl`). `Date`, `Math.random` and the `Function` constructors throw
/// an error that says that a schema must be pure. `eval`, `queueMicrotask`, `performance`, `console`,
/// timers and every host object (`fetch`, `require`, `process`, `crypto`, `WebAssembly`) are absent.
/// Object keys keep their insertion order, so the same script gives the same bytes.
///
/// # Errors
///
/// The script throws or does not parse (`LoadError::Bundle`), runs past `limit` (`LoadError::Timeout`)
/// or past the 64 MiB memory limit (`LoadError::OutOfMemory`); its value is a promise, is not a JSON
/// value, or the script left work for a microtask (`LoadError::BadResult`); the JSON is larger than
/// `MAX_RESULT_BYTES` (`LoadError::TooLarge`); or QuickJS fails.
pub fn evaluate_pure(bundle: &str, limit: Duration) -> Result<String, LoadError> {
    let (runtime, deadline, interrupted) = limited_runtime()?;
    let context = Context::custom::<(Eval, Json, Proxy, MapSet, Promise, RegExp, RegExpCompiler)>(&runtime)?;
    let outcome = context.with(|ctx| -> Result<Result<String, Failure>, LoadError> {
        ctx.eval::<(), _>(SETUP).map_err(|e| LoadError::Glue(describe(&ctx, e)))?;
        let to_json: Function = ctx.eval(TO_JSON).map_err(|e| LoadError::Glue(describe(&ctx, e)))?;
        *deadline.lock().map_err(|_| LoadError::Poisoned)? = Some(Instant::now() + limit);
        let value: Value = match ctx.eval(bundle) {
            Ok(value) => value,
            Err(error) => return Ok(Err(Failure::Script(Thrown::of(&ctx, error)))),
        };
        if value.is_promise() {
            return Ok(Err(Failure::Unusable("the value is a promise: a schema must be synchronous".into())));
        }
        Ok(to_json.call::<_, String>((value,)).map_err(|error| Failure::Value(Thrown::of(&ctx, error))))
    })?;
    *deadline.lock().map_err(|_| LoadError::Poisoned)? = None;
    let timed_out = interrupted.load(Ordering::SeqCst);
    let json = match outcome {
        Ok(json) => json,
        Err(Failure::Script(thrown)) => return Err(thrown.into_load_error(timed_out, limit)),
        Err(Failure::Value(thrown)) => {
            return Err(match thrown.into_load_error(timed_out, limit) {
                LoadError::Bundle(message) => LoadError::BadResult(message),
                other => other,
            });
        }
        Err(Failure::Unusable(message)) => return Err(LoadError::BadResult(message)),
    };
    if runtime.is_job_pending() {
        return Err(LoadError::BadResult(ASYNC_WORK.into()));
    }
    if json.len() > MAX_RESULT_BYTES {
        return Err(LoadError::TooLarge { size: json.len(), limit: MAX_RESULT_BYTES });
    }
    Ok(json)
}

/// Why the script gave no JSON, before the interrupt flag is read.
enum Failure {
    /// The script threw.
    Script(Thrown),
    /// The value could not be made into JSON.
    Value(Thrown),
    /// The value is of a kind that is refused.
    Unusable(String),
}
