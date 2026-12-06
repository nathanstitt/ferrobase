//! The QuickJS sandbox for build code: one script that a package ships for the build (uniwind's own
//! build code, see `crate::uniwind`), run with a time limit for the whole run and a memory limit, and
//! with no host object except the functions that the caller grants. A run may have a second sandbox
//! (uniwind's `Function`, `crate::uniwind::function`): it shares the run's deadline
//! ([`Sandbox::until`]) and has its own memory limit, so a run holds at most 2 × 64 MiB.
//!
//! The context has QuickJS's base objects (`Object`, `Array`, `JSON`, `Map`, `Set`, `Proxy`, `Promise`,
//! `RegExp`); no `fetch`, `require`, timers, `process`, `crypto`, typed arrays or `WebAssembly`. As in
//! `ferrobase_js::evaluate_pure`, the clock (`Date`), the random source (`Math.random`) and run-time
//! compilation (`eval`, the `Function` constructors) throw or are absent, so that the same inputs
//! always give the same bytes. A caller grants file reads, CSS parsing and the like as functions on
//! `globalThis`; every grant is a Rust function with its own checks.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use rquickjs::{
    Context, Ctx, Runtime,
    context::intrinsic::{Eval, Json, MapSet, Promise, Proxy, RegExp, RegExpCompiler},
};

/// The memory limit of a build script's runtime: 64 MiB, as for package server code.
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// Why a build script failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScriptError {
    /// QuickJS itself failed: making the runtime or the context, or a value of the wrong type.
    #[error("the QuickJS engine failed")]
    Engine(#[from] rquickjs::Error),
    /// The script threw; the text of the thrown value.
    #[error("the script threw: {0}")]
    Thrown(String),
    /// The script ran past its time limit, which is given.
    #[error("the script ran past its time limit of {} ms", .0.as_millis())]
    Timeout(Duration),
    /// The script ran past the memory limit (QuickJS throws its `out of memory` error, or `null` when it
    /// has no memory left even for that).
    #[error("the script ran out of memory: the limit is 64 MiB")]
    OutOfMemory,
}

/// Runs before the script: the clock, the random source and run-time compilation are taken away (see
/// the module text). `console` and other host objects are the caller's to grant.
const SETUP: &str = r"
(() => {
    const impure = (name, why) => {
        const message = name + ' is not available to build code (' + why + ')'
        return function () { throw new Error(message) }
    }
    Object.defineProperty(globalThis, 'Date', { get: impure('Date', 'the build does not read the clock'), configurable: false, enumerable: false })
    Object.defineProperty(Math, 'random', { value: impure('Math.random', 'the build has no random source'), writable: false, configurable: false })
    const compile = impure('The Function constructor', 'it cannot compile code at run time')
    for (const fn of [function () {}, function* () {}, async function () {}, async function* () {}]) {
        Object.defineProperty(Object.getPrototypeOf(fn), 'constructor', { value: compile, writable: false, configurable: false })
    }
    Object.defineProperty(globalThis, 'Function', { value: compile, writable: false, configurable: false, enumerable: false })
    delete globalThis.eval
})()
";

/// A QuickJS runtime and context with the limits. The time limit counts from `new` to the end of the
/// last call: it bounds the whole run, not each call.
pub(crate) struct Sandbox {
    // The runtime must outlive the context and owns the interrupt handler.
    _runtime: Runtime,
    context: Context,
    limit: Duration,
    deadline: Instant,
    interrupted: Arc<AtomicBool>,
}

impl Sandbox {
    /// A fresh runtime with the memory limit and a deadline `limit` from now, and a context with the
    /// setup above.
    ///
    /// # Errors
    ///
    /// QuickJS cannot make the runtime or the context, or the setup fails.
    pub(crate) fn new(limit: Duration) -> Result<Self, ScriptError> {
        Self::until(Instant::now() + limit, limit)
    }

    /// As [`Sandbox::new`], with the deadline `deadline`, which another sandbox of the same run may share (one
    /// deadline for the run); `limit` is the time limit that the error names.
    ///
    /// # Errors
    ///
    /// As [`Sandbox::new`]; a deadline that has passed stops the setup (`ScriptError::Timeout`).
    pub(crate) fn until(deadline: Instant, limit: Duration) -> Result<Self, ScriptError> {
        let runtime = Runtime::new()?;
        runtime.set_memory_limit(MEMORY_LIMIT);
        let interrupted = Arc::new(AtomicBool::new(false));
        {
            let interrupted = interrupted.clone();
            runtime.set_interrupt_handler(Some(Box::new(move || {
                let past = Instant::now() >= deadline;
                if past {
                    interrupted.store(true, Ordering::SeqCst);
                }
                past
            })));
        }
        let context = Context::custom::<(Eval, Json, Proxy, MapSet, Promise, RegExp, RegExpCompiler)>(&runtime)?;
        let sandbox = Self { _runtime: runtime, context, limit, deadline, interrupted };
        sandbox.with(|ctx| ctx.eval::<(), _>(SETUP))?;
        Ok(sandbox)
    }

    /// The deadline of the sandbox.
    pub(crate) const fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Runs `f` in the context. A thrown value, the time limit and the memory limit become a
    /// [`ScriptError`].
    ///
    /// # Errors
    ///
    /// The script threw, ran out of time or memory, or QuickJS failed.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&Ctx<'_>) -> rquickjs::Result<R>) -> Result<R, ScriptError> {
        self.context.with(|ctx| match f(&ctx) {
            Ok(value) => Ok(value),
            Err(error) => Err(self.failure(&ctx, error)),
        })
    }

    fn failure(&self, ctx: &Ctx<'_>, error: rquickjs::Error) -> ScriptError {
        if self.interrupted.load(Ordering::SeqCst) {
            return ScriptError::Timeout(self.limit);
        }
        if !matches!(error, rquickjs::Error::Exception) {
            return ScriptError::Engine(error);
        }
        let thrown = ctx.catch();
        if thrown.is_null() {
            return ScriptError::OutOfMemory;
        }
        if let Some(exception) = thrown.as_exception() {
            let message = exception.message().unwrap_or_default();
            // QuickJS's own error when an allocation fails past the limit.
            if message == "out of memory" {
                return ScriptError::OutOfMemory;
            }
            let stack = exception.stack().unwrap_or_default();
            let first_frame = stack.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            return ScriptError::Thrown(if first_frame.is_empty() { message } else { format!("{message} ({first_frame})") });
        }
        let text: Option<String> = thrown.as_string().and_then(|s| s.to_string().ok());
        ScriptError::Thrown(text.unwrap_or_else(|| format!("a value of type {}", thrown.type_name())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_the_random_source_and_eval_are_not_there() {
        let sandbox = Sandbox::new(Duration::from_secs(5)).unwrap();
        for script in ["Date.now()", "new Date(0)", "Math.random()", "new Function('return 1')()", "eval('1')"] {
            let error = sandbox.with(|ctx| ctx.eval::<(), _>(script)).unwrap_err();
            assert!(matches!(error, ScriptError::Thrown(_)), "{script}: {error}");
        }
        for global in ["process", "require", "fetch", "setTimeout", "console", "WebAssembly", "Uint8Array"] {
            let kind: String = sandbox.with(|ctx| ctx.eval(format!("typeof globalThis.{global}"))).unwrap();
            assert_eq!(kind, "undefined", "{global}");
        }
    }

    #[test]
    fn a_script_that_runs_too_long_or_takes_too_much_memory_stops() {
        let sandbox = Sandbox::new(Duration::from_millis(200)).unwrap();
        let error = sandbox.with(|ctx| ctx.eval::<(), _>("for (;;) {}")).unwrap_err();
        assert!(matches!(error, ScriptError::Timeout(_)), "{error}");
        let sandbox = Sandbox::new(Duration::from_secs(10)).unwrap();
        let error = sandbox.with(|ctx| ctx.eval::<(), _>("const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length)")).unwrap_err();
        assert!(matches!(error, ScriptError::OutOfMemory), "{error}");
    }
}
