//! The call service of the sync socket (plan 2d-1, Task 5; spec 2d section 8): a `call` frame runs a function of the
//! live generation on the pool, as a route runs, with the caller of the connection.
//!
//! The pool comes from a source, as for the route service (`RouteService::pool`): `serve` gives the pool of the live
//! generation, which holds the live value weakly (the hub is held by the start, and the live value holds the pool, which
//! holds the database whose commits reach the hub).
use std::sync::Arc;

use ferrobase_js::rpc::{FunctionScope as JsScope, RpcFailure, RpcRequest};
use ferrobase_js::{CallError, Pool, RouteIdentity, RouteLimits, RouteResponse, RouteScopes, answer_of};
use ferrobase_sync::auth::Authenticator;
use ferrobase_sync::calls::{CallAnswer, CallFuture, CallRequest, Calls, FunctionScope};
use ferrobase_sync::protocol::ErrorBody;

use crate::routes_http::{RouteSettings, recheck_of};

/// Where the service reads the pool of now: the pool of the live generation; `None` when the server stops.
pub type PoolSource = Arc<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>;

/// `Calls` over the pool of the live generation, with the limits of a route call and the route caller check.
pub struct LiveCalls {
    pool: PoolSource,
    authenticator: Arc<dyn Authenticator>,
    limits: RouteLimits,
}

impl LiveCalls {
    /// The service over `pool`. `authenticator` rechecks the caller before each write of a call, as the recheck of a route;
    /// `settings` gives the call limit and the wait for a place (a function is a route call: spec 8.2 steps 4 and 5).
    #[must_use]
    pub fn new(pool: PoolSource, authenticator: Arc<dyn Authenticator>, settings: &RouteSettings) -> LiveCalls {
        LiveCalls { pool, authenticator, limits: settings.limits }
    }
}

fn scope_of(scope: JsScope) -> FunctionScope {
    match scope {
        JsScope::Read => FunctionScope::Read,
        JsScope::Write => FunctionScope::Write,
    }
}

fn refusal(code: &str, message: &str) -> CallAnswer {
    CallAnswer { outcome: Err(ErrorBody::new(code, message.to_string())), seq: None }
}

/// The error of a failed call, as the client sees it: the code map of a route (`answer_of`) without the status. The
/// message is a fixed text for each code that the map does not keep, so no text of the server code leaves here.
fn error_of(failure: &RpcFailure) -> ErrorBody {
    match &*failure.error {
        CallError::Timeout(_) => ErrorBody::new("timeout", "the function did not end in time".to_string()),
        other => match answer_of(other) {
            RouteResponse::Error { code, message, field, reason, .. } => ErrorBody { code, message, field, reason, seq: None },
            RouteResponse::Head { .. } => ErrorBody::new("server_error", "the server could not answer this request".to_string()),
        },
    }
}

impl Calls for LiveCalls {
    fn function(&self, name: &str) -> Option<FunctionScope> {
        // The hold on the generation ends with the `FunctionFound`: `call` finds the function again, and a swap in between
        // is `unknown_function` there (plan ruling 3).
        let found = (self.pool)()?.find_function(name)?;
        Some(scope_of(found.entry.scope))
    }

    fn call(&self, request: CallRequest) -> CallFuture {
        let Some(pool) = (self.pool)() else { return Box::pin(async { refusal("server_busy", "the server is stopping") }) };
        let (authenticator, limits) = (self.authenticator.clone(), self.limits);
        Box::pin(async move {
            let CallRequest { name, args, call_id, request_id, user, scopes, mark, token } = request;
            let Some(found) = pool.find_function(&name) else {
                return refusal("unknown_function", "this server has no function with that name");
            };
            let scopes = scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
            let identity = RouteIdentity { user, scopes, mark, recheck: Some(recheck_of(authenticator, token)) };
            match pool.rpc(found, RpcRequest { args, call_id, request_id, identity }, limits).await {
                Ok(answer) => CallAnswer { outcome: Ok(answer.value), seq: answer.seq },
                // The hub puts the sequence of a failed call into the error body.
                Err(failure) => CallAnswer { outcome: Err(error_of(&failure)), seq: failure.seq },
            }
        })
    }
}
