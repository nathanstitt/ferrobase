//! Functions of Rust packages that a client calls over the sync socket (plan 2d-1, Task 8; spec 2d section 8; rulings 10,
//! 15, 16, 17). A Rust package gives its functions with [`crate::rust_package::RustPackage::functions`]; the binary keeps
//! them in a table beside the table of the JS functions, and a `call` frame runs a function of either kind with the same
//! rules: the scope of the function, the wall backstop of the call limit, the recheck of the caller before each write, and
//! the commit sequence of the call.
//!
//! A write of a function goes through one of two doors. [`RustCall::db`] acts for the caller: the rules of the caller hold
//! for each op, and a token that may not write has no write. [`RustCall::admin`] is the database of the package, with full
//! authority in its scope. Each write of both doors first reads the caller again ([`CallRecord`] keeps what it found), and
//! records its commit sequence into the call.
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::{CollectionName, Op, Origin, QueryError, Row, RowId, ServerCode, User, WriteClaim, WriteError, condition_from_str};
use ferrobase_js::rpc::{CallSeq, FunctionScope, function_name_ok};
use ferrobase_js::{CallerGone, ClientAddress, RouteIdentity, RouteScopes, ScopeNeed};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::rust_package::{PackageContext, PackageError, PackageFuture};

/// A refusal of a function: as the JS `reject(code, message, { field, reason })`, or the code of a refused write. The client
/// sees it through the whitelist of codes of a route: a code that the whitelist does not know is `server_error` with a fixed
/// text, and the detail goes to the log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct RustRpcError {
    /// The code.
    pub code: String,
    /// The text for the client (for a code that the whitelist does not keep, only the log has it).
    pub message: String,
    /// The field at fault, when one is.
    pub field: Option<String>,
    /// The code of the app, for `rejected`.
    pub reason: Option<String>,
}

impl RustRpcError {
    /// A refusal with `code` and `message`.
    #[must_use]
    pub fn new(code: &str, message: &str) -> RustRpcError {
        RustRpcError { code: code.to_string(), message: message.to_string(), field: None, reason: None }
    }

    /// The refusal `rejected` with the app's `reason` (as `reject('rejected', ...)` in a JS function).
    #[must_use]
    pub fn rejected(reason: &str, message: &str) -> RustRpcError {
        RustRpcError { code: "rejected".to_string(), message: message.to_string(), field: None, reason: Some(reason.to_string()) }
    }

    /// This refusal with the field at fault.
    #[must_use]
    pub fn with_field(mut self, field: &str) -> RustRpcError {
        self.field = Some(field.to_string());
        self
    }
}

impl From<WriteError> for RustRpcError {
    fn from(error: WriteError) -> RustRpcError {
        let reason = match &error {
            WriteError::Rejected { reason, .. } => Some(reason.clone()),
            _ => None,
        };
        RustRpcError { code: error.code().to_string(), message: error.to_string(), field: error.field().map(str::to_string), reason }
    }
}

impl From<QueryError> for RustRpcError {
    fn from(error: QueryError) -> RustRpcError {
        RustRpcError { code: error.code().to_string(), message: error.to_string(), field: None, reason: None }
    }
}

fn join_failure(error: &tokio::task::JoinError) -> RustRpcError {
    RustRpcError::new("server_error", &format!("a blocking task of a function did not end: {error}"))
}

/// A write of a call that the call end must settle: its claim, and the end of the blocking thread that makes it.
#[derive(Debug)]
struct Pending {
    claim: Arc<WriteClaim>,
    /// Resolves (with an error) when the blocking closure of the write ends, whatever way it ends.
    done: tokio::sync::oneshot::Receiver<()>,
}

/// What a call keeps for the service: the largest commit sequence of its writes, whether a recheck found the caller gone,
/// and the writes that are not settled. The service holds one `Arc` of it (a per-call record, no state of the process).
/// A write records its sequence on the blocking thread that made it, before the thread ends.
///
/// No write commits after the call ended (spec 8.9): the service calls [`CallRecord::end`] when the handler ends or the
/// limit drops it. A write that the writer has not begun then does not run, and a write that it has begun is waited for, so
/// that [`CallRecord::seq`] after `end` covers each commit of the call.
#[derive(Debug)]
pub struct CallRecord {
    /// The commit sequence of the call, and the mark of a caller that a recheck found gone.
    seq: Arc<CallSeq>,
    pending: Mutex<Pendings>,
    /// True once the call is over ([`CallRecord::end`] or [`CallRecord::abandon`] ran); [`RustCall::over`] waits on it.
    over: tokio::sync::watch::Sender<bool>,
}

/// The writes that are not settled, and whether the call is over: one lock holds both, so a write that opens after the end
/// sees the end.
#[derive(Debug, Default)]
struct Pendings {
    writes: Vec<Pending>,
    over: bool,
}

impl CallRecord {
    /// A record with no commit.
    #[must_use]
    pub fn new() -> Arc<CallRecord> {
        CallRecord::recording(Arc::default())
    }

    /// A record whose commit sequence goes into `seq`, which the caller of the call holds too.
    #[must_use]
    pub fn recording(seq: Arc<CallSeq>) -> Arc<CallRecord> {
        Arc::new(CallRecord { seq, pending: Mutex::new(Pendings::default()), over: tokio::sync::watch::channel(false).0 })
    }

    /// Opens the claim of one write. The write keeps the sender until its blocking closure ends.
    fn open(&self) -> (Arc<WriteClaim>, tokio::sync::oneshot::Sender<()>) {
        let claim = WriteClaim::new();
        let (done_tx, done) = tokio::sync::oneshot::channel();
        let mut state = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if state.over {
            // The call is over, so nothing gives this claim up later: it starts given up, and the write does not run.
            claim.give_up();
        } else {
            state.writes.push(Pending { claim: claim.clone(), done });
        }
        (claim, done_tx)
    }

    /// The end of the call (the handler ended or the limit dropped it): a write that the writer has not begun is given up
    /// and does not run; a write that it has begun is waited for (the hook limits bound the wait). A write that opens
    /// after this (work that a handler detached) is given up at once.
    pub async fn end(&self) {
        let pending = {
            let mut state = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            state.over = true;
            std::mem::take(&mut state.writes)
        };
        self.over.send_replace(true);
        for write in pending {
            if !write.claim.give_up() {
                let _ = write.done.await;
            }
        }
    }

    /// The end of a call that cannot wait (its future was dropped): a write that the writer has not begun does not run, and
    /// a begun one rolls back at its commit step. A write that opens after this is given up at once.
    pub fn abandon(&self) {
        {
            let mut state = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            state.over = true;
            for write in &state.writes {
                write.claim.abandon();
            }
        }
        self.over.send_replace(true);
    }

    /// The largest sequence of the commits of the call; `None` when it made none.
    #[must_use]
    pub fn seq(&self) -> Option<u64> {
        self.seq.get()
    }

    /// True when a recheck of the caller found it gone. The service then answers `session_ended` whatever the handler
    /// returned, and marks the answer, so that a handler that swallows the refusal cannot keep the socket open.
    #[must_use]
    pub fn caller_gone(&self) -> bool {
        self.seq.caller_gone()
    }
}

struct CallInner {
    identity: RouteIdentity,
    /// The client address of the call, which the server computed by its rule; `None` for a call with no socket peer.
    client: Option<ClientAddress>,
    call_id: String,
    request_id: String,
    args: Value,
    cx: Arc<PackageContext>,
    record: Arc<CallRecord>,
    /// The guards and `before` hooks of the server code, which a write of the caller runs as a client write does.
    code: Arc<dyn ServerCode>,
}

impl CallInner {
    /// The caller as it is now, read for each write: a caller that is gone (its session ended, its user is disabled, its
    /// token ended) gets `session_ended`; a read that failed gets `server_busy` (it says nothing about the caller).
    async fn fresh(&self) -> Result<RouteIdentity, RustRpcError> {
        let Some(recheck) = self.identity.recheck.clone() else { return Ok(self.identity.clone()) };
        match ferrobase_spawn::spawn_blocking(move || recheck.0.check()).await {
            Ok(Ok(identity)) => Ok(identity),
            Ok(Err(CallerGone::Ended)) => {
                self.record.seq.mark_caller_gone();
                Err(RustRpcError::new("session_ended", "the session of this call has ended"))
            }
            Ok(Err(CallerGone::Fault)) => {
                Err(RustRpcError::new("server_busy", "the session of this call could not be read; send it again"))
            }
            Err(error) => Err(join_failure(&error)),
        }
    }

    fn collection(&self, address: &str) -> Result<CollectionName, RustRpcError> {
        let name = CollectionName::parse(address)
            .map_err(|_| RustRpcError::new("unknown_collection", "the address of a collection is `<package>/<collection>`"))?;
        self.reachable(&name)?;
        Ok(name)
    }

    /// A package reaches the collections of itself, of its peers and of core: the same rule as a hook of the table.
    fn reachable(&self, name: &CollectionName) -> Result<(), RustRpcError> {
        if self.cx.db().refuses_collection(name) {
            return Err(RustRpcError::new(
                "collection_not_a_peer",
                &format!("the package {} cannot name the collection {name}: its package is not a peer", self.cx.package()),
            ));
        }
        Ok(())
    }
}

/// What a handler gets: the caller, the arguments, the id of the call, the context of its package and its two databases.
#[derive(Clone)]
pub struct RustCall {
    inner: Arc<CallInner>,
}

impl RustCall {
    /// A call of the caller `identity` (with its recheck) from the client address `client`, with the arguments `args`.
    /// `record` is the record that the service reads after the call; `code` is the server code whose guards and hooks the
    /// writes of the caller run.
    #[must_use]
    pub fn new(
        identity: RouteIdentity,
        client: Option<ClientAddress>,
        call_id: String,
        request_id: String,
        args: Value,
        cx: Arc<PackageContext>,
        (record, code): (Arc<CallRecord>, Arc<dyn ServerCode>),
    ) -> RustCall {
        RustCall { inner: Arc::new(CallInner { identity, client, call_id, request_id, args, cx, record, code }) }
    }

    /// The client address of the call (`ctx.client` of a JS function), which the server computed with its trusted proxies;
    /// `None` for a socket or a request with no peer address (mostly a test).
    #[must_use]
    pub fn client(&self) -> Option<&ClientAddress> {
        self.inner.client.as_ref()
    }

    /// The caller, with its session values.
    #[must_use]
    pub fn user(&self) -> &User {
        &self.inner.identity.user
    }

    /// The id of the call (`ctx.call.id` of a JS function).
    #[must_use]
    pub fn call_id(&self) -> &str {
        &self.inner.call_id
    }

    /// The arguments, as the client sent them.
    #[must_use]
    pub fn args(&self) -> &Value {
        &self.inner.args
    }

    /// Resolves when the call is over: its handler ended or the limit dropped it, or its connection went away. Work that a
    /// handler detached (`tokio::spawn` of a clone of this call) waits on it to stop; a write that it starts after this is
    /// refused, as a write must not commit after its call ended.
    pub async fn over(&self) {
        let mut over = self.inner.record.over.subscribe();
        let _ = over.wait_for(|over| *over).await;
    }

    /// A setting of the package. A function has no handle of the whole `PackageContext`: its `db()` writes have no recheck of
    /// the caller and no commit sequence, so a write goes through [`RustCall::db`] or [`RustCall::admin`] only.
    #[must_use]
    pub fn setting(&self, key: &str) -> Option<&Value> {
        self.inner.cx.setting(key)
    }

    /// A secret of the package.
    ///
    /// # Errors
    /// `PackageSecretError` when the read of the secret fails.
    pub fn secret(&self, key: &str) -> Result<Option<zeroize::Zeroizing<String>>, ferrobase_js::PackageSecretError> {
        self.inner.cx.secret(key)
    }

    /// The database as the caller sees it: the rules of the caller hold (ruling 16).
    #[must_use]
    pub fn db(&self) -> CallerDb {
        CallerDb { call: self.inner.clone() }
    }

    /// The database of the package, with full authority in its scope: no row rule holds. Each write reads the caller first,
    /// so a caller that is gone cannot write through it either.
    #[must_use]
    pub fn admin(&self) -> AdminDb {
        AdminDb { call: self.inner.clone() }
    }
}

/// The database with the rules of the caller of a call (`RustCall::db`).
#[derive(Clone)]
pub struct CallerDb {
    call: Arc<CallInner>,
}

impl CallerDb {
    /// A read answers data, so a token with no `read` scope gets `insufficient_scope` (fix H ruling R9).
    fn may_read(&self) -> Result<(), RustRpcError> {
        match RouteScopes::lacking(self.call.identity.scopes, ScopeNeed::Read) {
            None => Ok(()),
            Some(_) => Err(RustRpcError::new("insufficient_scope", "the token of this call has no scope read")),
        }
    }

    /// The row `id` of `collection` if the caller may read it.
    ///
    /// # Errors
    /// `RustRpcError` with the code of the read (`insufficient_scope`, `unknown_collection`, `collection_not_a_peer`,
    /// `storage`, ...).
    pub async fn get(&self, collection: &str, id: &str) -> Result<Option<Row>, RustRpcError> {
        self.may_read()?;
        let collection = self.call.collection(collection)?;
        let (db, user, id) = (self.call.cx.db().clone(), self.call.identity.user.clone(), RowId::from(id));
        let read = ferrobase_spawn::spawn_blocking(move || db.get_for_user(&user, &collection, &id)).await;
        read.map_err(|error| join_failure(&error))?.map_err(RustRpcError::from)
    }

    /// The rows of `collection` that match `filter` (the JSON form of a filter; `null` and `{}` match each row) and that the
    /// caller may read.
    ///
    /// # Errors
    /// `RustRpcError` with the code of the read (`insufficient_scope` for a token with no `read`); `invalid_expression` for a
    /// filter that does not parse.
    pub async fn find(&self, collection: &str, filter: Value) -> Result<Vec<Row>, RustRpcError> {
        self.may_read()?;
        let collection = self.call.collection(collection)?;
        let filter = match filter {
            Value::Null => None,
            // A Rust package can build the filter from any data, not only from checked JSON: the check refuses a token
            // key before the text is parsed again.
            other => {
                let invalid = || RustRpcError::new("invalid_expression", "the filter is not a valid condition");
                ferrobase_json::check_value(&other).map_err(|_| invalid())?;
                Some(condition_from_str(&other.to_string()).map_err(|_| invalid())?)
            }
        };
        let (db, user) = (self.call.cx.db().clone(), self.call.identity.user.clone());
        let read = ferrobase_spawn::spawn_blocking(move || db.find_for_user(&user, &collection, filter.as_ref())).await;
        read.map_err(|error| join_failure(&error))?.map_err(RustRpcError::from)
    }

    /// Writes `ops` in one commit with the rules of the caller as it is now: the caller is read again first (`session_ended`
    /// when it is gone, `server_busy` when the read failed), and a token that may not write gets `insufficient_scope`. Gives
    /// the commit sequence, which the call records.
    ///
    /// # Errors
    /// `RustRpcError`: the refusals above, or the code of the write (`rule_denied`, `invalid_row`, `rejected`, ...).
    pub async fn write(&self, ops: Vec<Op>) -> Result<u64, RustRpcError> {
        let fresh = self.call.fresh().await?;
        if fresh.scopes.is_some_and(|scopes| !scopes.write) {
            return Err(RustRpcError::new("insufficient_scope", "the token of this call may not write"));
        }
        for op in &ops {
            let (Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. }) = op;
            self.call.reachable(collection)?;
        }
        let origin = Origin { mark: fresh.mark.clone(), ..Origin::new(self.call.request_id.clone(), Some(fresh.user.clone())) };
        let (db, record, code) = (self.call.cx.db().clone(), self.call.record.clone(), self.call.code.clone());
        let (claim, done) = record.open();
        let written = ferrobase_spawn::spawn_blocking(move || {
            // The sender drops when this closure ends, so the end of the call knows the write is settled.
            let _done = done;
            let written = db.write_for_user(&fresh.user, (origin, fresh.mark), ops, (code.as_ref(), claim))?;
            record.seq.record(written.seq);
            Ok::<u64, WriteError>(written.seq)
        })
        .await;
        written.map_err(|error| join_failure(&error))?.map_err(RustRpcError::from)
    }
}

/// The database of the package with full authority in its scope (`RustCall::admin`).
#[derive(Clone)]
pub struct AdminDb {
    call: Arc<CallInner>,
}

impl AdminDb {
    /// Runs `work` in one transaction of the writer, in the scope of the package, as [`ferrobase_data::package_scope::PackageDb`]
    /// does. The caller is read again first (`session_ended`, `server_busy`), and the commit sequence goes into the record
    /// of the call.
    ///
    /// # Errors
    /// `RustRpcError`: the refusals above, or the code of the write.
    pub async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<T, RustRpcError> {
        self.call.fresh().await?;
        let (db, record) = (self.call.cx.db().clone(), self.call.record.clone());
        let (claim, done) = record.open();
        let written = ferrobase_spawn::spawn_blocking(move || {
            let _done = done;
            let (seq, value) = db.write_claimed(claim, work)?;
            if let Some(seq) = seq {
                record.seq.record(seq);
            }
            Ok::<T, WriteError>(value)
        })
        .await;
        written.map_err(|error| join_failure(&error))?.map_err(RustRpcError::from)
    }

    /// Runs `work` on a reader, in the scope of the package.
    ///
    /// # Errors
    /// `RustRpcError` with the code of the read.
    pub async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, RustRpcError> {
        let db = self.call.cx.db().clone();
        let read = ferrobase_spawn::spawn_blocking(move || db.read(work)).await;
        read.map_err(|error| join_failure(&error))?.map_err(RustRpcError::from)
    }
}

/// The handler of a function: it gets the call and gives the value of the answer as JSON.
pub type RustHandler = Arc<dyn Fn(RustCall) -> PackageFuture<'static, Result<Value, RustRpcError>> + Send + Sync>;

/// One function of a Rust package (rulings 10, 15, 16). Use `spawn_blocking` for blocking work: the wall backstop of the
/// call limit drops the future at an `.await`, and cannot stop a thread that never yields.
#[derive(Clone)]
pub struct RustFunction {
    /// The short name: `^[a-z][a-zA-Z0-9]{0,63}$`; the full name is `<package>.<name>`.
    pub name: &'static str,
    /// What a token needs to call the function: `Read` needs `read`; `Write` needs `read` and `write` (an answer carries
    /// data, fix H ruling R3).
    pub scope: FunctionScope,
    /// A TypeScript type text of the arguments, for `ferrobase types`.
    pub args_ts: &'static str,
    /// A TypeScript type text of the result.
    pub result_ts: &'static str,
    /// True when the arguments fit the type of the function. The call service answers `invalid_request` when they do not,
    /// before the handler runs.
    pub args_fit: Arc<dyn Fn(&Value) -> bool + Send + Sync>,
    /// The handler.
    pub handler: RustHandler,
}

impl std::fmt::Debug for RustFunction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RustFunction").field("name", &self.name).field("scope", &self.scope).finish_non_exhaustive()
    }
}

impl RustFunction {
    /// A function whose handler takes typed arguments (a serde parse; a value that does not fit is `invalid_request`, which the
    /// call service answers before the handler runs) and gives a typed result (a result that does not serialize is
    /// `server_error`).
    pub fn typed<A, R, F, Fut>(
        name: &'static str,
        scope: FunctionScope,
        args_ts: &'static str,
        result_ts: &'static str,
        handler: F,
    ) -> RustFunction
    where
        A: DeserializeOwned + Send + 'static,
        R: Serialize + 'static,
        F: Fn(RustCall, A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, RustRpcError>> + Send + 'static,
    {
        let handler: RustHandler = Arc::new(move |call: RustCall| -> PackageFuture<'static, Result<Value, RustRpcError>> {
            match ferrobase_json::from_value::<A>(call.args().clone()) {
                // The service has refused such arguments already (`args_fit`).
                Err(_) => Box::pin(async { Err(RustRpcError::new("server_error", "the arguments do not fit this function")) }),
                Ok(args) => {
                    let work = handler(call, args);
                    Box::pin(async move {
                        let value = work.await?;
                        serde_json::to_value(value)
                            .map_err(|error| RustRpcError::new("server_error", &format!("the result of a function is not JSON: {error}")))
                    })
                }
            }
        });
        let args_fit: Arc<dyn Fn(&Value) -> bool + Send + Sync> = Arc::new(|args| ferrobase_json::from_value::<A>(args.clone()).is_ok());
        RustFunction { name, scope, args_ts, result_ts, args_fit, handler }
    }
}

/// Checks the names of the functions of the package `package` (ruling 17): each name is a short name, a name that starts with
/// another package is `rpc_name_package`, and two functions with one name are `rpc_name_taken`. A name of a Rust package
/// cannot meet a name of a JS package: each package is one kind, and the full name starts with the package.
///
/// # Errors
/// `PackageError` with the code `rpc_name_package`, `rpc_name_invalid` or `rpc_name_taken`.
pub fn check_functions(package: &str, functions: &[RustFunction]) -> Result<(), PackageError> {
    let mut seen = BTreeSet::new();
    for function in functions {
        if let Some((owner, _)) = function.name.split_once('.')
            && owner != package
        {
            return Err(PackageError {
                code: "rpc_name_package",
                message: format!(
                    "the function `{}` of the package {package} must not start with `{owner}.`: the full name is `{package}.<name>`",
                    function.name
                ),
            });
        }
        if !function_name_ok(function.name) {
            return Err(PackageError {
                code: "rpc_name_invalid",
                message: format!(
                    "the function `{}` of the package {package} has no valid name: 1 to {} characters of `[a-z][a-zA-Z0-9]*`, with no package part",
                    function.name,
                    ferrobase_js::rpc::MAX_FUNCTION_NAME_CHARS
                ),
            });
        }
        if !seen.insert(function.name) {
            return Err(PackageError {
                code: "rpc_name_taken",
                message: format!("the package {package} defines the function `{package}.{}` twice", function.name),
            });
        }
    }
    Ok(())
}
