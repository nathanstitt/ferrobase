//! The bridge from the hub to the server code that runs a function (spec 8). The hub finds the function and its scope,
//! counts the call in flight, and hands the call to a [`Calls`]; the binary implements it over the live pool, so this
//! crate needs no JS runtime outside its test support.
use std::{future::Future, net::IpAddr, pin::Pin, sync::Arc};

use ferrobase_data::{CallSeq, CommitMark, User};

use crate::{
    auth::{Binding, Scopes},
    protocol::ErrorBody,
};

/// The scope that a function needs (spec 8.1 `options.scope`). The answer of any function carries data, so an API token
/// needs `read` to call one (fix H ruling R3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionScope {
    /// The function only reads: an API token with `read` may call it.
    Read,
    /// The function can write: an API token needs `read` and `write` to call it.
    Write,
}

/// One call of a function, for the call service.
///
/// `Debug` leaves out `args`, `binding` and `client`: the arguments are the user's data, the log does not need the id of
/// a session, and the address of the client is personal data.
pub struct CallRequest {
    /// The full name of the function, such as `notes.add`.
    pub name: String,
    /// The arguments of the call.
    pub args: serde_json::Value,
    /// The id that the client gave the call.
    pub call_id: String,
    /// The request id of the call, for the log.
    pub request_id: String,
    /// The caller.
    pub user: User,
    /// The scopes of the caller's API token; `None` for a session.
    pub scopes: Option<Scopes>,
    /// The mark of the commits of an impersonation session; `None` for another session.
    pub mark: Option<CommitMark>,
    /// What the connection is bound to (the session or the API token of its `hello`): the recheck of the caller before
    /// each write reads the row of the binding, not the `hello` token, which can end before the socket does.
    pub binding: Binding,
    /// The address of the client, which the server computes one time (with its trusted proxies) at the upgrade of the
    /// socket or for the request of the data API; `None` for a socket with no peer address.
    pub client: Option<IpAddr>,
    /// The record of the commits of the call. The call service writes each commit into it, and the caller keeps its own
    /// `Arc`, so the answer of a call whose future panicked still has its `seq`.
    pub commits: Arc<CallSeq>,
}

impl std::fmt::Debug for CallRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallRequest")
            .field("name", &self.name)
            .field("call_id", &self.call_id)
            .field("request_id", &self.request_id)
            .field("user", &self.user.id)
            .field("scopes", &self.scopes)
            .field("mark", &self.mark)
            .finish_non_exhaustive()
    }
}

/// The end of a call: the value (JSON) or the refusal, and the largest commit sequence of the call.
#[derive(Debug, Clone, PartialEq)]
pub struct CallAnswer {
    /// The value of the function, or why it failed.
    pub outcome: Result<serde_json::Value, ErrorBody>,
    /// The largest commit sequence of the call; `None` when it wrote nothing.
    pub seq: Option<u64>,
    /// True when a recheck of the call found its caller gone: the hub closes the connection with 4003 after the answer.
    /// The hub reads this mark, not the error code: a function can catch the refusal and answer a value, and it can throw
    /// the code `session_ended` itself.
    pub session_ended: bool,
}

impl CallAnswer {
    /// The answer of a call whose caller is still there: `outcome` with the sequence `seq`.
    #[must_use]
    pub fn of(outcome: Result<serde_json::Value, ErrorBody>, seq: Option<u64>) -> CallAnswer {
        CallAnswer { outcome, seq, session_ended: false }
    }
}

/// The future of a call.
pub type CallFuture = Pin<Box<dyn Future<Output = CallAnswer> + Send>>;

/// The bridge from the hub to the server code. The binary implements it over the live pool.
pub trait Calls: Send + Sync {
    /// The scope of the function `name` in the current generation; `None` when no function has the name.
    fn function(&self, name: &str) -> Option<FunctionScope>;

    /// Runs the call. A refusal (`unknown_function` after a swap, `server_busy`, `timeout`, ...) is an `Err` outcome.
    fn call(&self, request: CallRequest) -> CallFuture;
}

/// The service of a hub with no server code: no function exists.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCalls;

impl Calls for NoCalls {
    fn function(&self, _name: &str) -> Option<FunctionScope> {
        None
    }

    fn call(&self, _request: CallRequest) -> CallFuture {
        Box::pin(async {
            CallAnswer::of(Err(ErrorBody::new("unknown_function", "this server has no function with that name".into())), None)
        })
    }
}
