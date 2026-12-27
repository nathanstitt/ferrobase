//! The call service of the sync socket (plan 2d-1, Tasks 5 and 8; spec 2d section 8): a `call` frame runs a function of the
//! live generation on the pool, as a route runs, with the caller of the connection. A function of a Rust package runs
//! as a task of the runtime of the binary, with the same scope, recheck and commit sequence; it has no CPU meter, so its
//! limit is the wall backstop of the call limit.
//!
//! The pool comes from a source, as for the route service (`RouteService::pool`): `serve` gives the pool of the live
//! generation, which holds the live value weakly (the hub is held by the start, and the live value holds the pool, which
//! holds the database whose commits reach the hub).
use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use ferrobase_data::{Clock, NoServerCode, PackageName, ServerCode, SystemClock};
use ferrobase_js::rpc::{FunctionFound, FunctionScope as JsScope, RpcFailure, RpcRequest, thrown_failure};
use ferrobase_js::{CallError, Pool, RouteIdentity, RouteLimits, RouteResponse, RouteScopes, answer_of};
use ferrobase_packages::package_rpc::{CallRecord, RustCall, RustFunction};
use ferrobase_packages::rust_package::PackageContext;
use ferrobase_sync::auth::Authenticator;
use ferrobase_sync::calls::{CallAnswer, CallFuture, CallRequest, Calls, FunctionScope};
use ferrobase_sync::protocol::ErrorBody;

use crate::routes_http::{RouteSettings, binding_recheck_of, client_of, session_of, within_wall_limit};

/// Where the service reads the pool of now: the pool of the live generation; `None` when the server stops.
pub type PoolSource = Arc<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>;

/// One function of an active Rust package, with the context of its package.
#[derive(Clone)]
struct RustEntry {
    function: RustFunction,
    cx: Arc<PackageContext>,
}

/// The functions of the active Rust packages, by full name (`<package>.<name>`). The start of the Rust packages fills it
/// ([`RustFunctions::install`]) and the stop of a package empties its part ([`RustFunctions::remove`]); the call service
/// reads it. A clone shares the table: it is a field of the backend, not a state of the process.
#[derive(Clone, Default)]
pub struct RustFunctions {
    table: Arc<RwLock<BTreeMap<String, RustEntry>>>,
}

impl RustFunctions {
    /// Adds the functions of the active package `package`. The names were checked
    /// ([`ferrobase_packages::package_rpc::check_functions`]).
    pub fn install(&self, package: &PackageName, cx: &Arc<PackageContext>, functions: Vec<RustFunction>) {
        let mut table = self.table.write().unwrap_or_else(PoisonError::into_inner);
        for function in functions {
            let name = format!("{package}.{}", function.name);
            table.insert(name, RustEntry { function, cx: cx.clone() });
        }
    }

    /// Takes away the functions of the package `package`: a package that stopped has no function.
    pub fn remove(&self, package: &str) {
        let prefix = format!("{package}.");
        self.table.write().unwrap_or_else(PoisonError::into_inner).retain(|name, _| !name.starts_with(&prefix));
    }

    /// The scope of the function `name` (`<package>.<name>`); `None` when no active package has it.
    #[must_use]
    pub fn scope(&self, name: &str) -> Option<JsScope> {
        self.find(name).map(|entry| entry.function.scope)
    }

    fn find(&self, name: &str) -> Option<RustEntry> {
        self.table.read().unwrap_or_else(PoisonError::into_inner).get(name).cloned()
    }
}

/// `Calls` over the pool of the live generation, with the limits of a route call and the route caller check.
pub struct LiveCalls {
    pool: PoolSource,
    authenticator: Arc<dyn Authenticator>,
    limits: RouteLimits,
    rust: RustFunctions,
    code: Arc<dyn ServerCode>,
    /// The clock of the wall limit of a Rust function.
    clock: Arc<dyn Clock>,
}

impl LiveCalls {
    /// The service over `pool`. `authenticator` rechecks the caller before each write of a call, as the recheck of a route;
    /// `settings` gives the call limit and the wait for a place (a function is a route call: spec 8.2 steps 4 and 5).
    #[must_use]
    pub fn new(pool: PoolSource, authenticator: Arc<dyn Authenticator>, settings: &RouteSettings) -> LiveCalls {
        LiveCalls {
            pool,
            authenticator,
            limits: settings.limits,
            rust: RustFunctions::default(),
            code: Arc::new(NoServerCode),
            clock: Arc::new(SystemClock),
        }
    }

    /// The service whose Rust functions read their wall limit on `clock`. The default is the clock of the system; a test
    /// gives a `TestClock`, so that the limit comes only when the test moves the clock.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> LiveCalls {
        self.clock = clock;
        self
    }

    /// The service with the functions of the Rust packages in `rust`: it reads the JS table first, then this one.
    #[must_use]
    pub fn with_rust(mut self, rust: RustFunctions) -> LiveCalls {
        self.rust = rust;
        self
    }

    /// The service with the server code `code` (the one that the hub runs for a client write): a write of the caller of a
    /// Rust function runs its guards and `before` hooks, as a client write does.
    #[must_use]
    pub fn with_code(mut self, code: Arc<dyn ServerCode>) -> LiveCalls {
        self.code = code;
        self
    }
}

fn scope_of(scope: JsScope) -> FunctionScope {
    match scope {
        JsScope::Read => FunctionScope::Read,
        JsScope::Write => FunctionScope::Write,
    }
}

fn refusal(code: &str, message: &str) -> CallAnswer {
    CallAnswer::of(Err(ErrorBody::new(code, message.to_string())), None)
}

/// The text of the answer of a call that ran out of its limit.
const TIMEOUT_MESSAGE: &str = "the function did not end in time";

/// The error of a failed call, as the client sees it: the code map of a route (`answer_of`) without the status. The
/// message is a fixed text for each code that the map does not keep, so no text of the server code leaves here.
fn error_of(failure: &RpcFailure) -> ErrorBody {
    match &*failure.error {
        CallError::Timeout(_) => ErrorBody::new("timeout", TIMEOUT_MESSAGE.to_string()),
        other => match answer_of(other) {
            RouteResponse::Error { code, message, field, reason, .. } => ErrorBody { code, message, field, reason, seq: None },
            RouteResponse::Head { .. } => ErrorBody::new("server_error", "the server could not answer this request".to_string()),
        },
    }
}

/// A task that ends when its guard drops: a call whose connection went away stops at its next `.await`.
pub(crate) struct Aborting<T>(pub(crate) tokio::task::JoinHandle<T>);

impl<T> Drop for Aborting<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Abandons the unsettled writes of a call when the future of the call is dropped.
pub(crate) struct AbandonOnDrop(pub(crate) Arc<CallRecord>);

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        self.0.abandon();
    }
}

/// Runs the function of `entry` as a task under the wall limit `limit` on `clock` (spec 2d, ruling 15): the limit drops
/// the handler at an `.await` (each write that committed before stays), a panic of the task is `server_error` with a log
/// line, and the commit sequence is the largest one that the call recorded.
async fn call_rust(
    entry: RustEntry,
    request: CallRequest,
    (authenticator, code): (Arc<dyn Authenticator>, Arc<dyn ServerCode>),
    (clock, limit): (Arc<dyn Clock>, Duration),
) -> CallAnswer {
    let CallRequest { args, call_id, request_id, user, scopes, mark, binding, client, commits, .. } = request;
    // Arguments that do not fit the type of the function are the client's mistake: the answer is `invalid_request`, and the
    // handler does not run. It is no throw of server code, so it does not go through the whitelist of a route.
    if !(entry.function.args_fit)(&args) {
        return refusal("invalid_request", "the arguments do not fit this function");
    }
    let scopes = scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
    let session = session_of(&binding);
    let identity = RouteIdentity { user, scopes, mark, session, recheck: Some(binding_recheck_of(authenticator, binding)) };
    let record = CallRecord::recording(commits);
    let call = RustCall::new(identity, client.map(client_of), call_id, request_id, args, entry.cx, (record.clone(), code));
    // A call whose connection went away drops this future: a write that the writer has not begun then does not run, and a
    // begun one rolls back at its commit step (spec 8.9).
    let _abandon = AbandonOnDrop(record.clone());
    let handler = entry.function.handler.clone();
    let mut task = Aborting(ferrobase_log::spawn(within_wall_limit(clock, limit, async move { handler(call).await })));
    let ended = (&mut task.0).await;
    // The call is over (it answered, or its limit dropped the handler): no write commits after this point, and a write that
    // the writer has begun is waited for, so `seq` covers each commit of the call (spec 8.9).
    record.end().await;
    let seq = record.seq();
    // A caller that a recheck found gone ends the call whatever the handler returned: a handler that swallowed the refusal
    // cannot keep the socket open (the hub closes it for the mark of the answer).
    if record.caller_gone() {
        return gone_answer(seq);
    }
    let failure = match ended {
        Ok(Ok(Ok(value))) => return CallAnswer::of(Ok(value), seq),
        Ok(Ok(Err(error))) => thrown_failure(&error.code, &error.message, error.field, error.reason, seq),
        Ok(Err(_)) => return CallAnswer::of(Err(ErrorBody::new("timeout", TIMEOUT_MESSAGE.to_string())), seq),
        Err(error) => {
            tracing::error!(%error, "rpc_failed: the task of a function of a Rust package did not end");
            thrown_failure("server_error", "the task of the function did not end", None, None, seq)
        }
    };
    CallAnswer::of(Err(error_of(&failure)), seq)
}

/// The answer of a call whose caller a recheck found gone: `session_ended`, with the mark that closes the connection, and
/// the sequence of the commits that the call made before.
fn gone_answer(seq: Option<u64>) -> CallAnswer {
    let failure = thrown_failure("session_ended", "the session of this call has ended", None, None, seq);
    CallAnswer { outcome: Err(error_of(&failure)), seq, session_ended: true }
}

/// Runs the function `found` of a JS package on `pool`.
async fn call_js(
    pool: Arc<Pool>,
    found: FunctionFound,
    request: CallRequest,
    authenticator: Arc<dyn Authenticator>,
    limits: RouteLimits,
) -> CallAnswer {
    let CallRequest { args, call_id, request_id, user, scopes, mark, binding, client, commits, .. } = request;
    let scopes = scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
    let session = session_of(&binding);
    let identity = RouteIdentity { user, scopes, mark, session, recheck: Some(binding_recheck_of(authenticator, binding)) };
    let client = client.map(client_of);
    match pool.rpc_recording(found, RpcRequest { args, call_id, request_id, identity, client }, limits, commits).await {
        // A caller that a recheck found gone ends the call whatever the function returned or threw, as for a Rust function.
        Ok(answer) if answer.session_ended => gone_answer(answer.seq),
        Err(failure) if failure.session_ended => gone_answer(failure.seq),
        Ok(answer) => CallAnswer::of(Ok(answer.value), answer.seq),
        // The hub puts the sequence of a failed call into the error body.
        Err(failure) => CallAnswer::of(Err(error_of(&failure)), failure.seq),
    }
}

impl Calls for LiveCalls {
    fn function(&self, name: &str) -> Option<FunctionScope> {
        // The JS table first, then the table of the Rust packages (a name belongs to one package, and a package is one kind).
        // The hold on the generation ends with the `FunctionFound`: `call` finds the function again, and a swap in between
        // is `unknown_function` there (plan ruling 3).
        let js = (self.pool)().and_then(|pool| pool.find_function(name)).map(|found| found.entry.scope);
        js.or_else(|| self.rust.scope(name)).map(scope_of)
    }

    fn call(&self, request: CallRequest) -> CallFuture {
        let (authenticator, limits) = (self.authenticator.clone(), self.limits);
        let pool = (self.pool)();
        let js = pool.clone().and_then(|pool| {
            let found = pool.find_function(&request.name)?;
            Some((pool, found))
        });
        if let Some((pool, found)) = js {
            return Box::pin(call_js(pool, found, request, authenticator, limits));
        }
        if let Some(entry) = self.rust.find(&request.name) {
            // A Rust function has no CPU meter: it ends at the wall backstop of the call limit (ruling 15 of g88).
            return Box::pin(call_rust(entry, request, (authenticator, self.code.clone()), (self.clock.clone(), limits.call_wall)));
        }
        // A pool that is gone is a server that stops; a pool with no such function is a swap that took it away.
        let stopping = pool.is_none();
        Box::pin(async move {
            if stopping {
                refusal("server_busy", "the server is stopping")
            } else {
                refusal("unknown_function", "this server has no function with that name")
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// G125: the `callResult` of a function that ran out of memory has its own code and a fixed message, and keeps no
    /// text of the server.
    #[test]
    fn a_call_out_of_memory_answers_out_of_memory() {
        let failure = RpcFailure { error: Box::new(CallError::OutOfMemory), seq: None, session_ended: false };
        assert_eq!(error_of(&failure), ErrorBody::new("out_of_memory", "the call ran out of memory".to_string()));
    }
}
