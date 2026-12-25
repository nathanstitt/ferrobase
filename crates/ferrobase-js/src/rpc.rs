//! Functions that a client calls by name (`rpc.define`; spec 2d section 8): the entry of the function table, the lookup
//! of a function in the current generation, and `Pool::rpc`, the call itself.
//!
//! A call is a top-level call of the class `Route` (spec 8.2 step 4) on the generation that `Pool::find_function` held
//! (step 9). `ctx.db` acts for the caller and each write, begin and commit of the call runs the caller's recheck, as a
//! route does. The commit sequence of the call (step 7) is the largest sequence of each commit that the call made.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use ferrobase_data::{Origin, PackageName};
use serde_json::{Value, json};

use crate::TraceContext;
use crate::pool::{Pool, RouteHold};
use crate::route_call::{
    ClientAddress, Reported, RouteChannels, RouteIdentity, RouteLimits, RouteResponse, answer_of, is_server_error, report, session_input,
};
use crate::shared::{CallError, TopCall, TopTarget};
use crate::trace::{Outcome, record_end, route_span};

/// The longest short name of a function, in characters. A short name matches `^[a-z][a-zA-Z0-9]{0,63}$`.
pub const MAX_FUNCTION_NAME_CHARS: usize = 64;

/// What a function may do (spec 8.1): a `Read` function can be called with a token that may only read. The answer of any
/// function carries data, so a token with no `read` scope cannot call one (fix H ruling R3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionScope {
    /// The function is open to a token with the `read` scope.
    Read,
    /// The function needs a token with the `read` and `write` scopes. The default.
    Write,
}

/// One function of the table of a generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionEntry {
    /// The package that defined the function.
    pub package: PackageName,
    /// The short name: the part of `<package>.<name>` after the dot.
    pub name: String,
    /// The scope of the function.
    pub scope: FunctionScope,
    /// The index of the registration in the table of the generation.
    pub index: usize,
}

impl FunctionEntry {
    /// The name of the function as a client sends it: `<package>.<name>`.
    #[must_use]
    pub fn full_name(&self) -> String {
        format!("{}.{}", self.package, self.name)
    }
}

/// True when `name` matches `^[a-z][a-zA-Z0-9]{0,63}$`.
#[must_use]
pub fn function_name_ok(name: &str) -> bool {
    let mut characters = name.chars();
    name.len() <= MAX_FUNCTION_NAME_CHARS
        && matches!(characters.next(), Some('a'..='z'))
        && characters.all(|character| character.is_ascii_alphanumeric())
}

/// A function that `Pool::find_function` found, with a hold on its generation: until the call takes a place, a swap does
/// not end the idle threads that the call needs.
#[derive(Debug, Clone)]
pub struct FunctionFound {
    /// The function.
    pub entry: FunctionEntry,
    /// The number of the generation whose table gave the function.
    pub generation: u64,
    /// The hold on that generation.
    pub hold: Option<Arc<RouteHold>>,
}

/// The record of one call: its commit sequence, the largest sequence of each commit that the call made (spec 8.2 step 7),
/// and the mark of a caller that a recheck found gone. The call holds one `Arc` of it, so it is no state of the process.
/// Each sequence that it records is one of a commit that the writer published, so the hub sends the commit frame of it to
/// each connection.
#[derive(Debug, Default)]
pub struct CallSeq {
    seq: AtomicU64,
    caller_gone: AtomicBool,
}

impl CallSeq {
    /// A record with no commit.
    #[must_use]
    pub fn new() -> CallSeq {
        CallSeq::default()
    }

    /// Records the sequence of a commit of the call.
    pub fn record(&self, seq: u64) {
        self.seq.fetch_max(seq, Ordering::SeqCst);
    }

    /// The largest sequence recorded; `None` when the call made no commit. A commit never has the sequence 0.
    #[must_use]
    pub fn get(&self) -> Option<u64> {
        match self.seq.load(Ordering::SeqCst) {
            0 => None,
            seq => Some(seq),
        }
    }

    /// Marks the caller of the call as gone: a recheck before a write found that its session ended.
    pub fn mark_caller_gone(&self) {
        self.caller_gone.store(true, Ordering::SeqCst);
    }

    /// True when a recheck of the call found its caller gone ([`CallSeq::mark_caller_gone`]).
    #[must_use]
    pub fn caller_gone(&self) -> bool {
        self.caller_gone.load(Ordering::SeqCst)
    }
}

/// One call of a function.
pub struct RpcRequest {
    /// The arguments, as the client sent them.
    pub args: Value,
    /// The id of the call (`ctx.call.id`).
    pub call_id: String,
    /// The id of the request, for the origin of each write of the call.
    pub request_id: String,
    /// The caller.
    pub identity: RouteIdentity,
    /// The client address of the call (`ctx.client`), which the server computed by its rule at the upgrade of the socket
    /// or for the request of the data API; `None` for a call with no socket peer.
    pub client: Option<ClientAddress>,
}

/// The client address and the arguments are personal data, so the debug text leaves them out.
impl std::fmt::Debug for RpcRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcRequest")
            .field("call_id", &self.call_id)
            .field("request_id", &self.request_id)
            .field("user", &self.identity.user.id)
            .field("scopes", &self.identity.scopes)
            .field("mark", &self.identity.mark)
            .finish_non_exhaustive()
    }
}

/// The answer of a call that ended with a value.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcAnswer {
    /// The value of the function, as JSON (`null` for `undefined`).
    pub value: Value,
    /// The largest sequence of the commits of the call; `None` when the call made none.
    pub seq: Option<u64>,
    /// True when a recheck of the call found its caller gone: the function caught the refusal and returned a value.
    pub session_ended: bool,
}

/// The answer of a call that failed. `seq` is the largest sequence of the commits that the call made before it failed.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcFailure {
    /// Why the call failed. A throw is normalized with the whitelist of a route (`answer_of`): `rejected`, `invalid_row`,
    /// `invalid_code`, the 401 codes, `insufficient_scope`, `not_found`, `conflict`, `too_large`, `rate_limited`,
    /// `server_busy` and `hook_timeout` keep their message (and `rejected` its reason and field); `rule_denied` has the fixed
    /// message of a route; each other code is `server_error` with a fixed message. A call that got no place is a throw with
    /// the code `server_busy`, and a retired pool `pool_retired`. (Arguments that do not fit the type of a function of a Rust
    /// package are no throw: the call service answers `invalid_request` itself, before the handler runs.)
    ///
    /// Boxed, so that the `Err` of `Pool::rpc` stays small.
    pub error: Box<CallError>,
    /// The largest sequence of the commits of the call.
    pub seq: Option<u64>,
    /// True when a recheck of the call found its caller gone, whatever error the function threw. The error code alone does
    /// not tell it: a function can throw the code `session_ended` itself.
    pub session_ended: bool,
}

fn refusal(code: &str, message: &str) -> RpcFailure {
    RpcFailure {
        error: Box::new(CallError::Thrown {
            code: Some(code.to_string()),
            reason: None,
            field: None,
            message: message.to_string(),
            stack: String::new(),
        }),
        seq: None,
        session_ended: false,
    }
}

/// The error of a call as the client may see it (see [`RpcFailure::error`]). It is the answer of a route (`answer_of`, the one
/// whitelist of codes): each other code, and each failure of the server (a lost thread, a table that has no entry), gives a
/// fixed text, and the detail goes to the log. The ends that carry no text (a time-out, the memory, a promise that never
/// ends, an abandoned thread) stay as they are, for the caller of `Pool::rpc` to name.
fn normalized(error: CallError) -> CallError {
    if matches!(error, CallError::Timeout(_) | CallError::OutOfMemory | CallError::NeverEnds | CallError::Abandoned) {
        // A route logs its memory end (`route_failed`); a function logs it the same way, so the operator sees it
        // (ruling R21). The other ends stay silent, as before.
        if error == CallError::OutOfMemory {
            report(&error, Reported::Function);
        }
        return error;
    }
    if is_server_error(&error) {
        report(&error, Reported::Function);
    }
    match answer_of(&error) {
        RouteResponse::Error { code, message, field, reason, .. } => {
            CallError::Thrown { code: Some(code), reason, field, message, stack: String::new() }
        }
        RouteResponse::Head { .. } => CallError::Thrown {
            code: Some("server_error".to_string()),
            reason: None,
            field: None,
            message: "the server could not answer this request".to_string(),
            stack: String::new(),
        },
    }
}

/// The failure of a call of a function of a Rust package that refused with `code`: the same normal form as a throw of a JS
/// function (the whitelist of a route, a fixed text for each other code, a log line for a failure of the server), so that a
/// client cannot tell the two kinds of package apart. `seq` is the largest sequence of the commits of the call.
#[must_use]
pub fn thrown_failure(code: &str, message: &str, field: Option<String>, reason: Option<String>, seq: Option<u64>) -> RpcFailure {
    let thrown = CallError::Thrown { code: Some(code.to_string()), reason, field, message: message.to_string(), stack: String::new() };
    RpcFailure { error: Box::new(normalized(thrown)), seq, session_ended: false }
}

impl Pool {
    /// The function `name` (`<package>.<name>`) of the current generation, with a hold on that generation (as
    /// `find_route`). `None` when the generation defines no such function.
    #[must_use]
    pub fn find_function(&self, name: &str) -> Option<FunctionFound> {
        let hold = Arc::new(self.hold_current());
        let entry = hold.registrations().functions.get(name)?.clone();
        Some(FunctionFound { generation: hold.generation(), entry, hold: Some(hold) })
    }

    /// Runs the function of `found` on a place of the class `Route` with the limits `limits` (the route limits): it waits
    /// at most `limits.wait` for a place (else `server_busy`), then runs with the CPU limit `limits.call` and the wall
    /// backstop `limits.call_wall` on the generation that `found` held. The drop of this future cuts the call.
    ///
    /// # Errors
    ///
    /// [`RpcFailure`]: the pool is retired (`pool_retired`), no place came in time (`server_busy`), or the call failed
    /// (`error` is normalized; see [`RpcFailure::error`]).
    pub async fn rpc(self: &Arc<Self>, found: FunctionFound, request: RpcRequest, limits: RouteLimits) -> Result<RpcAnswer, RpcFailure> {
        let FunctionFound { entry, generation, hold } = found;
        if self.is_retired() {
            return Err(refusal("pool_retired", "this generation of the server code has ended; send the call again"));
        }
        // A function reads with `ctx.db.read` as a route does, so it has the route memory of its package in the generation
        // that `found` held (`routeMemoryMb`, ruling 16 of user-sql-read).
        let memory = self.route_memory_of(generation, entry.index);
        let Some(place) = self.route_place(limits.wait, generation, false, memory).await else {
            return Err(refusal("server_busy", "the server is busy; send the call again"));
        };
        // The place keeps the thread of the generation from here on.
        drop(hold);
        let RpcRequest { args, call_id, request_id, identity, client } = request;
        let user = identity.user.clone();
        let mark = identity.mark.clone();
        let input = json!({
            "args": args,
            "user": { "id": user.id.as_str(), "role": user.role },
            "session": session_input(&user),
            "call": { "id": call_id },
            "client": client.map(|client| json!({ "address": client.address.to_string(), "network": client.network.to_string() })),
        });
        let name = entry.full_name();
        let span = route_span(&entry.package, "RPC", &name, &request_id, Some(user.id.as_str()), &place);
        let seq = Arc::new(CallSeq::new());
        let call = TopCall {
            target: TopTarget::Rpc { entry },
            input: input.to_string(),
            origin: Origin { mark, ..Origin::new(request_id, Some(user)) },
            limit: limits.call,
            wall_limit: limits.call_wall,
            job: None,
            route: Some(Arc::new(RouteChannels::for_caller(identity))),
            seq: Some(seq.clone()),
            listener: None,
        };
        let trace = span.in_scope(TraceContext::capture);
        let started = Instant::now();
        let result = trace.instrument(place.run(call)).await;
        record_end(&span, started, Outcome::of_result(&result));
        let (session_ended, seq) = (seq.caller_gone(), seq.get());
        match result {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(value) => Ok(RpcAnswer { value, seq, session_ended }),
                Err(cause) => {
                    tracing::error!(error = %cause, "rpc_failed: the result of a function is not JSON");
                    let thrown =
                        CallError::Thrown { code: None, reason: None, field: None, message: cause.to_string(), stack: String::new() };
                    Err(RpcFailure { error: Box::new(normalized(thrown)), seq, session_ended })
                }
            },
            Err(error) => Err(RpcFailure { error: Box::new(normalized(error)), seq, session_ended }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ClientAddress, RouteIdentity, RpcRequest};

    /// The client address and the arguments are personal data: the debug text of a request shows neither.
    #[test]
    fn the_debug_text_of_a_request_hides_the_client_and_the_arguments() {
        let address = "203.0.113.77".parse().unwrap();
        let request = RpcRequest {
            args: serde_json::json!({ "email": "secret-arg@example.com" }),
            call_id: "call-1".to_string(),
            request_id: "request-1".to_string(),
            identity: RouteIdentity {
                user: ferrobase_data::test_user(ferrobase_data::test_id("alice"), "member"),
                scopes: None,
                mark: None,
                session: None,
                recheck: None,
            },
            client: Some(ClientAddress { address, network: ipnet::IpNet::new(address, 32).unwrap() }),
        };
        let text = format!("{request:?}");
        assert!(text.contains("call-1"), "{text}");
        assert!(!text.contains("203.0.113.77"), "{text}");
        assert!(!text.contains("secret-arg"), "{text}");
    }
}
