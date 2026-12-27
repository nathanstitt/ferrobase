//! Route calls on the shared threads (plan 3b, Task 12): the types of a route request and its answer, the `respond`
//! side request, and `Pool::route`.
//!
//! A route call is a top-level call of the class `Route`. The HTTP side gives `Pool::route` the request; the call runs
//! on a task that holds its place; the first `respond` of the call fills a `oneshot` with the head of the answer, and
//! `Pool::route` returns it. A body that is a stream goes on after that, on the same task.
use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use ferrobase_data::{CommitMark, Origin, User};
use ipnet::IpNet;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::package_sessions::{ProofSlot, RouteSessionSlot};
use crate::pool::Pool;
use crate::rpc::CallSeq;
use crate::shared::{CallError, Class, Place, PlaceWait, TopCall, TopTarget};
use crate::side::{Incoming, OUTGOING_CHUNKS, Permits, StreamError, StreamTable, unavailable_here};
use crate::trace::{Outcome, record_end, route_span};
use crate::{RouteMatch, TraceContext};

/// The `session` of the input of a route or rpc call: `ctx.session` of the JS side (the package-sessions design, R4).
/// The kind, and the package and the reason of a session of kind `package` (null for each other kind).
pub(crate) fn session_input(user: &User) -> Value {
    json!({ "kind": user.session.kind.as_str(), "package": user.session.package, "reason": user.session.reason })
}

/// The caller of a route, from the authenticator of 1c.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteIdentity {
    /// The caller with its session values (fact F33): never `User::server`.
    pub user: User,
    /// The `read` and `write` scopes of an API token (`Identity::scopes`); `None` for a session.
    pub scopes: Option<RouteScopes>,
    /// The impersonation mark of the caller's session (fact F38); `None` else. Each write of the call carries it.
    pub mark: Option<CommitMark>,
    /// The id of the caller's session row; `None` for an API token and a caller of a test. A self-delete of server code
    /// checks the step-up proof of this session (plan offboard, ruling C6).
    pub session: Option<String>,
    /// Reads the caller again: before each write, each begin and each commit of the call. `None` for a caller that cannot
    /// change (a test).
    pub recheck: Option<Recheck>,
}

/// Why the caller of a call may not go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerGone {
    /// The caller is gone: its session ended, its user is disabled, its token is not valid, or the actor of an
    /// impersonation may no longer act. The write fails with `session_ended`.
    Ended,
    /// The check could not read the session (a storage fault or a stop round): the caller may still be there. The write is
    /// refused with `server_busy`, and no connection closes.
    Fault,
}

/// Who the caller is now (the check of 1c's `check_actor`, with the role and the scopes of now). It reads the database:
/// the call runs it on a blocking thread.
pub trait CallerCheck: Send + Sync {
    /// The caller as it is now.
    ///
    /// # Errors
    ///
    /// [`CallerGone`] when the caller may not go on.
    fn check(&self) -> Result<RouteIdentity, CallerGone>;
}

/// A [`CallerCheck`] that a [`RouteIdentity`] holds.
#[derive(Clone)]
pub struct Recheck(pub Arc<dyn CallerCheck>);

impl std::fmt::Debug for Recheck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Recheck")
    }
}

impl PartialEq for Recheck {
    fn eq(&self, other: &Recheck) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The scopes of an API token that the call needs (ruling 28; pre-flight B2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteScopes {
    /// The token may read.
    pub read: bool,
    /// The token may write.
    pub write: bool,
}

/// What an entry point needs of an API token (fix H): an answer that carries data needs `read`. A closed set, so that no
/// entry point can need nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeNeed {
    /// An answer with data and no write.
    Read,
    /// A write whose answer is a receipt only, with no data.
    Write,
    /// A write whose answer carries data.
    ReadWrite,
}

impl ScopeNeed {
    /// True when the need has `read`.
    #[must_use]
    pub fn reads(self) -> bool {
        matches!(self, ScopeNeed::Read | ScopeNeed::ReadWrite)
    }

    /// True when the need has `write`.
    #[must_use]
    pub fn writes(self) -> bool {
        matches!(self, ScopeNeed::Write | ScopeNeed::ReadWrite)
    }
}

impl RouteScopes {
    /// The first scope of `needed` that `scopes` does not have, `read` before `write`. `None` scopes are a session,
    /// which has each scope: the answer is `None`.
    #[must_use]
    pub fn lacking(scopes: Option<RouteScopes>, needed: ScopeNeed) -> Option<&'static str> {
        let scopes = scopes?;
        if needed.reads() && !scopes.read {
            Some("read")
        } else if needed.writes() && !scopes.write {
            Some("write")
        } else {
            None
        }
    }
}

/// The body of a route request, which the HTTP side fills. The HTTP side ends it with a `BodyEnd` when it did not read
/// the whole body: a sender that is dropped with no `BodyEnd` is a body that ended clean.
pub struct RouteBody {
    /// The chunks of the body; an `Err` ends it early.
    pub chunks: mpsc::Receiver<Result<Bytes, BodyEnd>>,
    /// The most bytes that the body may have.
    pub limit: u64,
}

/// How a body that the HTTP side read ended early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyEnd {
    /// The body is larger than its limit.
    TooLarge,
    /// The client went away.
    Cut,
}

/// The request headers that can carry a client address (lower case). An untrusted peer can write each of them, so a
/// JavaScript route never sees one; it reads `ctx.client`, which the server computes by its rule.
pub const ADDRESS_HEADERS: [&str; 5] = ["x-forwarded-for", "forwarded", "x-real-ip", "true-client-ip", "cf-connecting-ip"];

/// The client address of a request, as the server computes it: `client_address` with the trusted proxies, one time for
/// each request. A JavaScript route reads it as `ctx.client`. A Rust package route reads it as an extension of its
/// request (`request.extensions().get::<ClientAddress>()`), which the server inserts before the route gets the request;
/// a Rust package does not compute an address of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddress {
    /// The address, in canonical form (an IPv4 address in IPv6 form is the IPv4 address).
    pub address: IpAddr,
    /// The network of the address for a limit: the address itself (`/32`) for IPv4, its `/64` for IPv6.
    pub network: IpNet,
}

/// One route request.
pub struct RouteRequest {
    /// The route that the request matched, its parameters, and the generation whose table gave the match (`Pool::find_route`):
    /// the call runs on that generation, or the answer is 503 `server_busy`. It never runs on another table (ruling 31).
    pub matched: RouteMatch,
    /// The method.
    pub method: String,
    /// The URL of the request as the JS sees it: the origin of the server and the path and query of the request.
    pub url: String,
    /// The request headers, in order, with their names in lower case; `authorization`, `cookie` and each name of
    /// [`ADDRESS_HEADERS`] are removed.
    pub headers: Vec<(String, String)>,
    /// The caller; `None` for a public route with no caller.
    pub caller: Option<RouteIdentity>,
    /// The client address of the request (`client_address` with the trusted proxies); `None` for a call with no socket peer.
    pub client: Option<ClientAddress>,
    /// `None` for `GET` and `HEAD` and for a request with no body.
    pub body: Option<RouteBody>,
    /// The id of the request.
    pub request_id: String,
    /// The session slot of the request, with its client (`RouteSessionSlot::new`): the HTTP side makes one for each
    /// route request. `None` (a test) leaves `codes.issue` with a proof and `ctx.auth` unavailable.
    pub session_slot: Option<Arc<RouteSessionSlot>>,
}

/// The limits of a route call.
#[derive(Debug, Clone, Copy)]
pub struct RouteLimits {
    /// The CPU limit of a route call, of a call of a function and of a run of a function rule of a channel
    /// (`--call-limit-ms`).
    pub call: Duration,
    /// The wall backstop of those calls (`--call-wall-limit-ms`, ruling 16 of g88). A Rust function and a Rust rule
    /// have no CPU meter: they end at this limit (ruling 15).
    pub call_wall: Duration,
    /// The limit of a route call of a route with `stream`.
    pub stream_call: Duration,
    /// The longest wait for a place.
    pub wait: Duration,
}

/// The answer of a route call.
pub enum RouteResponse {
    /// The head of the `Response` of the route.
    Head {
        /// The status.
        status: u16,
        /// The headers, in order.
        headers: Vec<(String, String)>,
        /// The body.
        body: RouteResponseBody,
        /// The sequence of the last commit that the call recorded when the server took the head. Each commit that the
        /// route awaited before its head is in it; a commit after the head (a stream, work after `respond`) may not be.
        /// `None` for no commit, and for a call with no signed-in caller (owner ruling Q1 of Task 5).
        seq: Option<u64>,
    },
    /// An answer of ruling 13. `message` is the text for the client: fixed for `server_error`.
    Error {
        /// The status.
        status: u16,
        /// The code.
        code: String,
        /// The message.
        message: String,
        /// The field of the error.
        field: Option<String>,
        /// The reason of the error.
        reason: Option<String>,
        /// The seconds after which the client may send the request again: a 503 and a 429 have it (ruling 13).
        retry_after: Option<u64>,
        /// The sequence of the last commit of a route call that failed after it wrote; `None` for a call with no
        /// commit, and for a call with no signed-in caller (owner ruling Q1). The rule of the RPC error body
        /// (`ErrorBody::seq`): the client can see that a write stayed.
        seq: Option<u64>,
    },
}

/// The body of a route answer.
pub enum RouteResponseBody {
    /// No body.
    Empty,
    /// A body in memory.
    Bytes(Bytes),
    /// A body that the route writes while the client reads. An `Err` chunk is a body that was cut: the client must see
    /// a cut answer, not a clean end.
    Stream(mpsc::Receiver<Result<Bytes, io::Error>>),
}

/// The caller of a route call, as the primitives of the call see it.
#[derive(Debug, Clone)]
pub(crate) struct RouteScope {
    pub(crate) caller: Option<RouteIdentity>,
    /// True when the call may use the view `admin` (full authority): a route and a function of `rpc.define`. A function
    /// rule of a channel acts only for its user (ruling 12 of plan 2d-2), so its call has false.
    pub(crate) admin: bool,
    /// The email proof of this attempt of the call (R7): one for each attempt, made in `Place::attempt`.
    pub(crate) proof: Arc<ProofSlot>,
    /// The session slot of the route request: `Some` only in a route call (`RouteChannels::new`).
    pub(crate) http: Option<Arc<RouteSessionSlot>>,
}

/// The head of a route answer, from the `respond` request.
struct RouteHead {
    status: u16,
    headers: Vec<(String, String)>,
    body: RouteResponseBody,
}

/// The state of the head of the answer of one attempt of a call.
#[derive(Default)]
enum HeadState {
    /// Not a route call (or the attempt did not start): `respond` is refused.
    #[default]
    NotRoute,
    /// The call may answer.
    Open(oneshot::Sender<RouteHead>),
    /// The call answered: a second `respond` is refused.
    Sent,
}

/// Where the `respond` of an attempt puts the head.
#[derive(Default)]
pub(crate) struct HeadSlot(Mutex<HeadState>);

impl HeadSlot {
    fn state(&self) -> std::sync::MutexGuard<'_, HeadState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self, sender: oneshot::Sender<RouteHead>) {
        *self.state() = HeadState::Open(sender);
    }

    /// The sender of the head, once; the refusal text when the call is not a route call or answered already.
    fn take(&self) -> Result<oneshot::Sender<RouteHead>, String> {
        let mut state = self.state();
        match std::mem::replace(&mut *state, HeadState::Sent) {
            HeadState::Open(sender) => Ok(sender),
            HeadState::Sent => Err(unavailable_here("a route answers one time: respond ran already".to_string())),
            HeadState::NotRoute => {
                *state = HeadState::NotRoute;
                Err(unavailable_here("respond works only in a route call".to_string()))
            }
        }
    }

    /// True while the call may still answer.
    pub(crate) fn is_open(&self) -> bool {
        matches!(*self.state(), HeadState::Open(_))
    }
}

/// What `Pool::route` gives the attempt that starts the call: the caller, the body, and the head sender.
pub struct RouteChannels {
    caller: Option<RouteIdentity>,
    admin: bool,
    /// The session slot of a route request; `None` for each other call.
    http: Option<Arc<RouteSessionSlot>>,
    parts: Mutex<Option<(Option<RouteBody>, oneshot::Sender<RouteHead>)>>,
}

impl std::fmt::Debug for RouteChannels {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RouteChannels").field("caller", &self.caller).finish_non_exhaustive()
    }
}

impl RouteChannels {
    fn new(
        caller: Option<RouteIdentity>,
        body: Option<RouteBody>,
        head: oneshot::Sender<RouteHead>,
        http: Option<Arc<RouteSessionSlot>>,
    ) -> RouteChannels {
        RouteChannels { caller, admin: true, http, parts: Mutex::new(Some((body, head))) }
    }

    /// The channels of a call of `rpc.define`: it has a caller and no body and no head. Its `respond` stays refused
    /// (`HeadState::NotRoute`), because `start` finds no head sender.
    pub(crate) fn for_caller(caller: RouteIdentity) -> RouteChannels {
        RouteChannels { caller: Some(caller), admin: true, http: None, parts: Mutex::new(None) }
    }

    /// The channels of a run of a function rule of a channel: as [`RouteChannels::for_caller`], with no view `admin`, so
    /// the rule reads and writes only with the rights of its user.
    pub(crate) fn for_rule(caller: RouteIdentity) -> RouteChannels {
        RouteChannels { caller: Some(caller), admin: false, http: None, parts: Mutex::new(None) }
    }

    /// The channels of a listener call (plan 3c-2): the identity of the connection at the start of the call, or none, and
    /// no body and no head. `ctx.db` acts for the identity, `ctx.admin.db` has full authority, and the global `db` is
    /// refused, as in a route.
    pub(crate) fn for_listener(caller: Option<RouteIdentity>) -> RouteChannels {
        RouteChannels { caller, admin: true, http: None, parts: Mutex::new(None) }
    }

    /// The caller, for the primitives of the call, with the email proof `proof` of the attempt.
    pub(crate) fn scope(&self, proof: Arc<ProofSlot>) -> RouteScope {
        RouteScope { caller: self.caller.clone(), admin: self.admin, proof, http: self.http.clone() }
    }

    /// The first attempt that starts takes the body (it becomes the incoming stream 1 of the attempt) and the head
    /// sender. A later attempt finds nothing: its `respond` is refused.
    pub(crate) fn start(&self, streams: &StreamTable, head: &HeadSlot) {
        let Some((body, sender)) = self.parts.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        if let Some(body) = body {
            let id = streams.add_incoming(pumped(body));
            debug_assert_eq!(id, 1, "the body of a route is the first stream of its attempt");
        }
        head.open(sender);
    }
}

/// The body of a route request as an `Incoming` stream: a task maps the ends of the HTTP side to the errors of a stream.
fn pumped(body: RouteBody) -> Incoming {
    let RouteBody { chunks: mut source, limit } = body;
    let (sender, receiver) = mpsc::channel(OUTGOING_CHUNKS);
    let pump = ferrobase_log::spawn(async move {
        while let Some(item) = source.recv().await {
            let item = item.map_err(|end| match end {
                BodyEnd::TooLarge => StreamError::TooLarge { limit },
                BodyEnd::Cut => StreamError::Cut,
            });
            let ended = item.is_err();
            if sender.send(item).await.is_err() || ended {
                return;
            }
        }
    });
    Incoming::new(receiver, limit).pumped_by(pump.abort_handle(), Permits::new(Vec::new()))
}

/// The headers of the framing of a message (RFC 9110, 9112) that the server sets and an app must not.
const FRAMING_HEADERS: [&str; 8] =
    ["content-length", "transfer-encoding", "connection", "keep-alive", "proxy-connection", "te", "trailer", "upgrade"];

/// True when `name` is a token (RFC 9110, 5.6.2): the only form that a header name can have.
fn is_token(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// The status and the headers of a `respond` request.
fn head_of(json: &Value) -> Result<(u16, Vec<(String, String)>), String> {
    let status = json
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok())
        .filter(|status| (200..=599).contains(status))
        .ok_or("the status of a response is a whole number from 200 to 599")?;
    // The headers are one text of lines `name: value`: the request has no array that a `toJSON` could rewrite. A header
    // value has no line break (`Headers` refuses it), so a line is one header.
    let Some(text) = json.get("headers").and_then(Value::as_str) else {
        return Err("the headers of a response are text, one `name: value` line for each".to_string());
    };
    let mut headers = Vec::new();
    for line in text.split('\n').filter(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(": ") else {
            return Err("each header of a response is a line `name: value`".to_string());
        };
        // A line break in a header would split the answer.
        if !is_token(name) || value.bytes().any(|byte| matches!(byte, 0 | b'\r')) {
            return Err("a header of a response has a name or a value that is not valid".to_string());
        }
        // The server frames the answer itself: a header that the app sets for this would split or stall it.
        if FRAMING_HEADERS.iter().any(|framing| name.eq_ignore_ascii_case(framing)) {
            return Err(format!("the header {name} belongs to the server: a route does not set it"));
        }
        headers.push((name.to_string(), value.to_string()));
    }
    Ok((status, headers))
}

/// The `respond` request `{ op, h, status, headers, body: 'none' | 'bytes' | 'stream' }`: gives the head to
/// `Pool::route`. The answer is `{ "stream": id }` for a stream body (the JS writes it with `body.write`), else
/// `{ "done": true }`.
pub(crate) fn respond(text: &str, bytes: Option<Bytes>, streams: &StreamTable, head: &HeadSlot) -> String {
    let refuse = |why: &str| unavailable_here(format!("respond: {why}"));
    let Ok(json) = ferrobase_json::from_str::<Value>(text) else { return refuse("the request is not JSON") };
    let (status, headers) = match head_of(&json) {
        Ok(parts) => parts,
        Err(why) => return refuse(&why),
    };
    let mode = json.get("body").and_then(Value::as_str);
    if !matches!(mode, Some("none" | "bytes" | "stream")) {
        return refuse("the body is none, bytes or stream");
    }
    if !head.is_open() {
        return match head.take() {
            Ok(_) => refuse("the call cannot answer"),
            Err(answer) => answer,
        };
    }
    let (body, answer) = match mode {
        Some("bytes") => (RouteResponseBody::Bytes(bytes.unwrap_or_default()), r#"{"done":true}"#.to_string()),
        Some("stream") => {
            let Some(stream) = streams.new_outgoing() else {
                return crate::side::error_message(
                    "limit_exceeded",
                    "a call keeps at most 16 streams that a fetch body or an answer writes",
                );
            };
            let Some(source) = streams.take_body(stream) else { return refuse("the stream of the answer is gone") };
            let (sender, receiver) = mpsc::channel(OUTGOING_CHUNKS);
            ferrobase_log::spawn(async move {
                let mut source = source;
                while let Some(item) = source.next().await {
                    let cut = item.is_err();
                    if sender.send(item).await.is_err() || cut {
                        return;
                    }
                }
            });
            (RouteResponseBody::Stream(receiver), json!({ "stream": stream }).to_string())
        }
        _ => (RouteResponseBody::Empty, r#"{"done":true}"#.to_string()),
    };
    match head.take() {
        // The receiver is gone when the client went away before the head: the call is cut by then.
        Ok(sender) => {
            let _ = sender.send(RouteHead { status, headers, body });
            answer
        }
        Err(answer) => answer,
    }
}

/// Cuts the call (its task) when it is dropped while armed: the client went away before the head.
struct AbortOnDrop(Option<tokio::task::AbortHandle>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

const SERVER_ERROR_MESSAGE: &str = "the server could not answer this request";

fn error_response(status: u16, code: &str, message: impl Into<String>, field: Option<String>, reason: Option<String>) -> RouteResponse {
    RouteResponse::Error { status, code: code.to_string(), message: message.into(), field, reason, retry_after: None, seq: None }
}

/// `answer` with the seq of the last commit of its call, when the call made one.
fn with_seq(answer: RouteResponse, commit: Option<u64>) -> RouteResponse {
    match answer {
        RouteResponse::Error { status, code, message, field, reason, retry_after, .. } => {
            RouteResponse::Error { status, code, message, field, reason, retry_after, seq: commit }
        }
        head @ RouteResponse::Head { .. } => head,
    }
}

fn server_error() -> RouteResponse {
    error_response(500, "server_error", SERVER_ERROR_MESSAGE, None, None)
}

/// The answer of ruling 13 for a call that ended with `error` and no head: the one map of the codes that a client may see.
/// The call service of the sync socket reads the same map, and drops the status.
pub fn answer_of(error: &CallError) -> RouteResponse {
    let (code, reason, field, message) = match error {
        CallError::Thrown { code: Some(code), reason, field, message, .. } => (code, reason, field, message),
        // The thread of a call that is pinned to its generation ended before the call started, and a table that does not
        // hold the matched entry: the request is no fault of the app, and the same request can work a moment later.
        CallError::Recreated(_) | CallError::UnknownJob(_) => return busy("server_busy", "the server is busy; send the request again"),
        // The client learns that the memory limit ended the call, with a fixed text: no size and no stack leaves here.
        CallError::OutOfMemory => return error_response(500, "out_of_memory", "the call ran out of memory", None, None),
        _ => return server_error(),
    };
    let app = |status: u16| error_response(status, code, message.clone(), field.clone(), reason.clone());
    match code.as_str() {
        "rejected" | "invalid_row" | "invalid_code" | "row_too_large" | "answer_too_large" => app(400),
        "invalid_token" | "token_expired" | "session_ended" => app(401),
        "rule_denied" => error_response(403, code, "this request is not permitted", field.clone(), None),
        // The refusals of `ctx.auth.users.ensure` and `ctx.auth.sessions.start` keep the status of the auth service.
        "insufficient_scope" | "origin_refused" | "proof_required" | "user_disabled" | "mfa_enrolled" | "mfa_required"
        | "insecure_transport" => app(403),
        "seat_refused" => app(402),
        "not_found" => app(404),
        "invalid_target" | "invalid_email" => app(422),
        // `write_conflict` (plan dav-4, Task 3e): a row that a guard read changed in each attempt of a `ctx.db` write.
        // Nothing was written; the code tells it from `conflict`, so the client can send the request again.
        "conflict" | "write_conflict" => app(409),
        "too_large" | "write_too_large" => app(413),
        "rate_limited" => with_retry_after(429, app(429)),
        "server_busy" => with_retry_after(503, app(503)),
        // No `Retry-After`: the hook limits count CPU time, so the same request passes the same limit again.
        "hook_timeout" => app(503),
        "read_only" => with_wait(503, app(503), READ_ONLY_RETRY_AFTER_SECONDS),
        _ => server_error(),
    }
}

/// How long a client waits before it sends again a request that got a 503 or a 429.
const RETRY_AFTER_SECONDS: u64 = 1;

/// How long a client waits before it sends again a request that got `read_only` (plan 9-1, ruling 14).
pub const READ_ONLY_RETRY_AFTER_SECONDS: u64 = ferrobase_data::READ_ONLY_RETRY_AFTER_SECONDS;

fn with_retry_after(status: u16, answer: RouteResponse) -> RouteResponse {
    with_wait(status, answer, RETRY_AFTER_SECONDS)
}

fn with_wait(status: u16, answer: RouteResponse, seconds: u64) -> RouteResponse {
    match answer {
        RouteResponse::Error { code, message, field, reason, seq, .. } => {
            RouteResponse::Error { status, code, message, field, reason, retry_after: Some(seconds), seq }
        }
        head @ RouteResponse::Head { .. } => head,
    }
}

fn busy(code: &str, message: &str) -> RouteResponse {
    with_retry_after(503, error_response(503, code, message, None, None))
}

/// True when the end of a call is an answer that the client sees as a fixed text, though the cause is on the server: it
/// is logged with its full text.
pub(crate) fn is_server_error(error: &CallError) -> bool {
    matches!(error, CallError::Recreated(_) | CallError::UnknownJob(_))
        || matches!(answer_of(error), RouteResponse::Error { status: 500, .. })
}

/// What kind of call a log line of [`report`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reported {
    /// A route call: the event `route_failed`.
    Route,
    /// A call of a function (`rpc.define`): the event `rpc_failed`.
    Function,
    /// A run of a function rule of a channel (`channels.define`): the event `channel_rule_failed`. The rule is `false`.
    ChannelRule,
    /// A run of a function of `pages.frameAncestors`: the event `frame_ancestors_failed`. No origin can frame the page.
    FrameAncestors,
}

/// The `error` event of a call that ended with a failure that the client does not see. Its span is the one of the call.
pub(crate) fn report(error: &CallError, kind: Reported) {
    let (what, detail, stack) = match error {
        CallError::Thrown { code, message, stack, .. } => {
            ("threw", format!("{}{message}", code.as_deref().map_or(String::new(), |code| format!("{code}: "))), stack.as_str())
        }
        CallError::Timeout(_) => ("ran out of time", String::new(), ""),
        CallError::OutOfMemory => ("ran out of memory", String::new(), ""),
        CallError::NeverEnds => ("awaits a promise that nothing resolves", String::new(), ""),
        CallError::LoadFailed(reason) => ("did not load", reason.clone(), ""),
        CallError::Recreated(reason) => ("lost its thread", (*reason).to_string(), ""),
        CallError::Abandoned => ("ran on an abandoned thread", String::new(), ""),
        CallError::UnknownJob(name) => ("is not in the table of its generation", name.clone(), ""),
        CallError::UnknownRegistryEntry { registry, .. } => ("ran a registry target", registry.clone(), ""),
        CallError::Floating => ("ended with work in flight", String::new(), ""),
    };
    match kind {
        Reported::Route => tracing::error!(error = %detail, stack, "route_failed: the route {what}"),
        Reported::Function => tracing::error!(error = %detail, stack, "rpc_failed: the function {what}"),
        Reported::ChannelRule => {
            tracing::warn!(error = %detail, stack, "channel_rule_failed: the function rule {what}, so it refuses");
        }
        Reported::FrameAncestors => {
            tracing::warn!(error = %detail, stack, "frame_ancestors_failed: the frame function {what}, so no origin can frame the page");
        }
    }
}

impl Pool {
    /// Waits for a place of the class `Route` (`StreamRoute` for a route with `stream`): at most `wait`. A held timer holds
    /// the wait (a test).
    /// `memory` is the memory limit of the runtime of the call (`None`: the one of a place): the place holds the places
    /// of that memory.
    pub(crate) async fn route_place(
        self: &Arc<Self>,
        wait: Duration,
        generation: u64,
        stream: bool,
        memory: Option<usize>,
    ) -> Option<Place> {
        let class = if stream { Class::StreamRoute } else { Class::Route };
        let place = async move {
            match self.place_wait_with_memory(class, generation, memory).await {
                PlaceWait::Place(place) => Some(place),
                // A refused `stream` call gets the 503 of a call with no place, at once.
                PlaceWait::Closed | PlaceWait::Gone | PlaceWait::Refused => None,
            }
        };
        if wait.is_zero() {
            return tokio::time::timeout(Duration::ZERO, place).await.ok().flatten();
        }
        if self.timer_is_held() {
            return place.await;
        }
        tokio::time::timeout(wait, place).await.ok().flatten()
    }

    /// Runs one route call: waits at most `limits.wait` for a place of `Class::Route` (else `server_busy` 503), runs
    /// the call with the CPU limit `limits.call` and the wall backstop `limits.call_wall` (or the wall limit
    /// `limits.stream_call` alone for a route with `stream`), and gives the answer
    /// when the head of the `Response` comes or the call ends. A stream body goes on after this returns, on a task
    /// that holds the place. The drop of this future before the head cuts the call.
    pub async fn route(self: &Arc<Self>, request: RouteRequest, limits: RouteLimits) -> RouteResponse {
        self.route_holding(request, limits, ()).await
    }

    /// As [`Pool::route`]; `waiting` is dropped when the call has its place (or when the request is refused): the HTTP side
    /// keeps the bytes of the body that wait for a place in it.
    pub async fn route_holding(self: &Arc<Self>, request: RouteRequest, limits: RouteLimits, waiting: impl Send) -> RouteResponse {
        let RouteRequest { mut matched, method, url, headers, caller, client, body, request_id, session_slot } = request;
        let generation = matched.generation;
        let hold = matched.hold.take();
        let entry = &matched.entry;
        // A route that is not public never runs with no caller, whatever the layer above did (I1).
        if !entry.public && caller.is_none() {
            return error_response(401, "invalid_token", "sign in to use this route", None, None);
        }
        // A pool that an operation retired takes no new call (ruling 30 of plan 4c).
        if self.is_retired() {
            return busy("pool_retired", "this generation of the server code has ended; send the request again");
        }
        // A route request runs on the generation whose table it matched, or not at all (ruling 31, C1). Its runtime has
        // the route memory of its package in that generation (`routeMemoryMb`, ruling 16 of user-sql-read).
        let memory = self.route_memory_of(generation, entry.index);
        let Some(place) = self.route_place(limits.wait, generation, entry.stream, memory).await else {
            return busy("server_busy", "the server is busy; send the request again");
        };
        // The place keeps the thread of the generation from here on.
        drop(hold);
        drop(waiting);
        // Defense in depth: the HTTP layer drops these; app code never sees a bearer, a cookie, or a header that can carry a
        // client address (it reads `ctx.client`).
        let headers: Vec<(String, String)> = headers
            .into_iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("authorization") && !name.eq_ignore_ascii_case("cookie"))
            .filter(|(name, _)| !ADDRESS_HEADERS.iter().any(|address| name.eq_ignore_ascii_case(address)))
            .collect();
        let user = caller.as_ref().map(|identity| identity.user.clone());
        // A write of an impersonation caller has its mark, also one of `ctx.admin.db` in the same call: it acts in the call
        // of that caller. Jobs and `after` runs get the mark through the origin.
        let mark = caller.as_ref().and_then(|identity| identity.mark.clone());
        // The package of the route is the package of its registration, in the table of the generation of the place.
        let Some(package) = place.registrations().package_of(entry.index).cloned() else {
            return busy("server_error", "the route has no package in the table of its generation");
        };
        let span = route_span(&package, &method, entry.pattern.text(), &request_id, user.as_ref().map(|user| user.id.as_str()), &place);
        let input = json!({
            "request": { "method": method, "url": url, "headers": headers, "body": body.as_ref().map(|_| 1) },
            "params": matched.params,
            "route": entry.pattern.text(),
            "user": user.as_ref().map(|user| json!({ "id": user.id.as_str(), "role": user.role })),
            "session": user.as_ref().map(session_input),
            "client": client.map(|client| json!({ "address": client.address.to_string(), "network": client.network.to_string() })),
        });
        let (sender, head) = oneshot::channel();
        // The commits of the call: each answer names the last one (owner decision D5, ruling (4)). A call with no
        // signed-in caller names none: an anonymous client must not learn the commit rate of the server (ruling Q1).
        let commits = Arc::new(CallSeq::new());
        let signed_in = caller.is_some();
        let named = || commits.get().filter(|_| signed_in);
        let call = TopCall {
            target: TopTarget::Route { entry: entry.clone() },
            input: input.to_string(),
            origin: Origin { mark, ..Origin::new(request_id, user) },
            limit: if entry.stream { limits.stream_call } else { limits.call },
            // A `stream` route counts no CPU time: its limit is wall time alone (ruling 15 of g88).
            wall_limit: if entry.stream { limits.stream_call } else { limits.call_wall },
            job: None,
            route: Some(Arc::new(RouteChannels::new(caller, body, sender, session_slot))),
            seq: Some(commits.clone()),
            listener: None,
        };
        let trace = span.in_scope(TraceContext::capture);
        let started = Instant::now();
        let task_span = span.clone();
        let mut task = ferrobase_log::spawn(async move {
            trace
                .instrument(async {
                    let result = place.run(call).await;
                    if let Err(error) = &result
                        && is_server_error(error)
                    {
                        report(error, Reported::Route);
                    }
                    record_end(&task_span, started, Outcome::of_result(&result));
                    result
                })
                .await
        });
        let mut guard = AbortOnDrop(Some(task.abort_handle()));
        let mut head = head;
        let (head, ended) = tokio::select! {
            head = &mut head => (head.ok(), None),
            // The call ended: its head, when it sent one, is in the channel.
            ended = &mut task => (head.try_recv().ok(), Some(ended)),
        };
        guard.0 = None;
        if let Some(head) = head {
            span.record("status", head.status);
            // A write records its commit before its reply reaches JS, so each commit that the route awaited before its
            // head is in the record now (owner ruling (4) of Task 5).
            return RouteResponse::Head { status: head.status, headers: head.headers, body: head.body, seq: named() };
        }
        // No head: the call ended with no `respond`, or is about to end (its sender went away).
        let ended = match ended {
            Some(ended) => ended,
            None => task.await,
        };
        // The call has ended (or its task is gone), so no commit comes after this read.
        let answer = match ended {
            Ok(Err(error)) => answer_of(&error),
            // The call ended with no head and no error, or its task failed: nothing was answered.
            Ok(Ok(_)) | Err(_) => server_error(),
        };
        if let RouteResponse::Error { status, .. } = &answer {
            span.record("status", *status);
        }
        with_seq(answer, named())
    }
}

#[cfg(test)]
mod tests {
    use super::{CallError, RouteResponse, answer_of};

    fn thrown(code: &str) -> CallError {
        CallError::Thrown { code: Some(code.to_string()), reason: None, field: None, message: "m".to_string(), stack: String::new() }
    }

    fn answer(error: &CallError) -> (u16, String, Option<u64>) {
        match answer_of(error) {
            RouteResponse::Error { status, code, retry_after, .. } => (status, code, retry_after),
            RouteResponse::Head { .. } => panic!("a head"),
        }
    }

    /// N2: a pinned call whose thread ended before it started is `server_busy` 503, with `Retry-After`; so is a match
    /// that the table of its generation does not have (N3).
    #[test]
    fn a_call_that_lost_its_thread_or_its_table_is_503_server_busy() {
        let errors = [
            CallError::Recreated("thread_ended"),
            CallError::Recreated("thread_abandoned"),
            CallError::UnknownJob("route GET /a".to_string()),
        ];
        for error in errors {
            assert_eq!(answer(&error), (503, "server_busy".to_string(), Some(1)), "{error:?}");
        }
    }

    /// Minor 6 and ruling 13: a 503 and a 429 carry `retryAfter`; the other answers do not. A 503 of `hook_timeout` does
    /// not either: a repeat passes the same CPU limit again.
    #[test]
    fn a_503_and_a_429_have_retry_after_and_the_others_have_none() {
        assert_eq!(answer(&thrown("server_busy")), (503, "server_busy".to_string(), Some(1)));
        assert_eq!(answer(&thrown("hook_timeout")), (503, "hook_timeout".to_string(), None));
        assert_eq!(answer(&thrown("rate_limited")), (429, "rate_limited".to_string(), Some(1)));
        assert_eq!(answer(&thrown("not_found")), (404, "not_found".to_string(), None));
        assert_eq!(answer(&CallError::OutOfMemory), (500, "out_of_memory".to_string(), None));
    }

    /// A refusal of `ctx.auth.users.ensure` or `ctx.auth.sessions.start` that the route does not catch answers with the
    /// status of the code that the auth service gives it, not 500.
    #[test]
    fn an_uncaught_session_refusal_keeps_its_status() {
        let cases = [
            ("proof_required", 403),
            ("invalid_target", 422),
            ("user_disabled", 403),
            ("mfa_enrolled", 403),
            ("mfa_required", 403),
            ("invalid_email", 422),
            ("insecure_transport", 403),
            ("origin_refused", 403),
            ("seat_refused", 402),
            ("write_too_large", 413),
        ];
        for (code, status) in cases {
            assert_eq!(answer(&thrown(code)), (status, code.to_string(), None), "{code}");
        }
        assert_eq!(answer(&thrown("no_such_code")), (500, "server_error".to_string(), None), "the twin");
    }
}
