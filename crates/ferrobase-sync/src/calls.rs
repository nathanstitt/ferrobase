//! The bridge from the hub to the server code that runs a function (spec 8). The hub finds the function and its scope,
//! counts the call in flight, and hands the call to a [`Calls`]; the binary implements it over the live pool, so this
//! crate needs no JS runtime outside its test support.
use std::{future::Future, pin::Pin};

use ferrobase_data::{CommitMark, User};
use zeroize::Zeroizing;

use crate::{auth::Scopes, protocol::ErrorBody};

/// The scope that a function needs (spec 8.1 `options.scope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionScope {
    /// The function only reads: a read-only API token may call it.
    Read,
    /// The function can write: an API token with no `write` scope cannot call it.
    Write,
}

/// One call of a function, for the call service.
///
/// `Debug` leaves out `token` and `args`: the token is a secret and the arguments are the user's data.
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
    /// The `hello` token of the connection, for the recheck of the caller before each write.
    pub token: Zeroizing<String>,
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
            CallAnswer { outcome: Err(ErrorBody::new("unknown_function", "this server has no function with that name".into())), seq: None }
        })
    }
}
