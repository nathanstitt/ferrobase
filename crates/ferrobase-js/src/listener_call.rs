//! The call of a JS listener (docs/specs/2026-12-14-js-3c-registries-listeners-design.md, sections 7 and 8.5 to 8.8;
//! plan 3c-2, Task 5).
//!
//! A listener call is a top-level call of the class `Class::Listener` on a shared thread: `onConnect` when a connection
//! opens, then `onFrame` for each frame. The binary owns the sockets and the bytes (`ferrobase-listen`); this crate
//! knows a connection only through a [`ListenerSlot`]: its output ([`ListenerOutput`]), its identity ([`ConnIdentity`])
//! and the check of a bearer ([`ListenerAuth`]).
//!
//! The rules that keep a call inside the rights of its connection:
//! - The state is JSON that Rust keeps for the caller and gives to the next call; Rust never reads it. The identity is
//!   never in the state: it is in the slot, in Rust (plan 3c-2, ruling 14).
//! - Before each call, Rust reads the kept identity again (`Recheck`); a caller that is gone is dropped, and the call
//!   starts with `ctx.user` null (ruling 15). Each write, `begin` and commit of `ctx.db` reads it again too.
//! - `ctx.write` and `ctx.authenticate` reach the connection of the call only: the side requests take it from the call,
//!   never from the text of a request (ruling 16). Both are refused in the writer scope.
//!
//! The frame crosses to the JS half as the bytes of one answer (`listener.frame`). The caller gives it as a [`Bytes`];
//! when the caller holds the frame in a byte budget, it makes the `Bytes` own that reservation (`Bytes::from_owner`):
//! the engine drops the `Bytes` when it copied the bytes into the JS heap, before the handler runs, so a call that
//! writes does not wait for the budget that its own frame holds.
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use ferrobase_data::{CommitMark, DbError, Origin, PackageName, User};
use serde_json::{Value, json};
use tracing::Instrument;
use zeroize::Zeroizing;

use crate::after::{detail, stack_of};
use crate::primitives::error_text;
use crate::route_call::{CallerGone, Recheck, RouteChannels, RouteIdentity, RouteScopes, ScopeNeed};
use crate::rpc::CallSeq;
use crate::shared::PlaceWait;
use crate::side::{SideContext, SideKind, unavailable_here};
use crate::trace::{Outcome, record_end};
use crate::{CallError, Class, ListenerEntry, Place, Pool, RouteHold, TopCall, TopTarget, TraceContext};

/// The longest JSON text of the state of a connection, in bytes (spec 8.10).
pub const MAX_STATE_BYTES: usize = 64 * 1024;

/// The longest terminator of a `next` of the form `until`, in bytes (spec 8.4).
pub const MAX_UNTIL_BYTES: usize = 64;

/// A write of more bytes than this is split by the JS half into pieces of [`crate::CHUNK_BYTES`] (spec 8.7).
pub const SPLIT_WRITE_BYTES: usize = 1024 * 1024;

/// The longest token that `ctx.authenticate` sends to the [`ListenerAuth`], in bytes. A longer one is `invalid_token`.
pub const MAX_TOKEN_BYTES: usize = 4096;

/// The longest name of a member of a wrong result, in bytes: the name can be a key of app code.
const MAX_MEMBER_BYTES: usize = 64;

/// The identity of a connection (ruling 14): kept in Rust, never in the state.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnIdentity {
    /// The user, with the values of its session.
    pub user: User,
    /// The scopes of an API token; `None` for a session with no scopes.
    pub scopes: Option<RouteScopes>,
    /// Reads the identity again: before each call, and before each write, `begin` and commit of the call.
    pub recheck: Recheck,
    /// The impersonation mark of the session of the token (as `RouteIdentity::mark`); `None` else. Each write of each call
    /// of the connection carries it, also after a recheck.
    pub mark: Option<CommitMark>,
}

/// Why [`ListenerAuth::authenticate`] gives no identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ListenerAuthError {
    /// The token is not valid: `ctx.authenticate` throws `invalid_token`.
    #[error("the token is not valid")]
    Invalid,
    /// The check could not run now (a storage fault): `ctx.authenticate` throws `server_busy`.
    #[error("the token could not be checked now")]
    Unavailable,
}

/// The future of [`ListenerAuth::authenticate`].
pub type AuthFuture = Pin<Box<dyn Future<Output = Result<ConnIdentity, ListenerAuthError>> + Send>>;

/// Checks a bearer for `ctx.authenticate` (the binary gives it; ruling 14). A failure counts in the throttle of the
/// binary for `peer`.
pub trait ListenerAuth: Send + Sync {
    /// The identity of `token`, from the address `peer`. A failure counts one in throttle class T for `peer` (spec 8.8).
    fn authenticate(&self, token: Zeroizing<String>, peer: IpAddr) -> AuthFuture;

    /// Counts one failure in throttle class T for `peer` for a token that Rust refused before the check (empty, or longer
    /// than [`MAX_TOKEN_BYTES`]): each failure of `ctx.authenticate` counts (spec 8.8).
    fn refused(&self, peer: IpAddr);
}

/// The connection of a slot is gone: no byte goes to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the connection is gone")]
pub struct OutputGone;

/// The future of [`ListenerOutput::write`].
pub type WriteFuture<'a> = Pin<Box<dyn Future<Output = Result<(), OutputGone>> + Send + 'a>>;

/// The output buffer of one connection, for `ctx.write`. The binary gives it over the `Writer` of `ferrobase-listen`
/// (this crate cannot depend on that crate: `ferrobase-sync` depends on this crate, and `ferrobase-listen` on it).
pub trait ListenerOutput: Send + Sync {
    /// Ends when `bytes` are in the output buffer: it waits while the buffer or the byte budget is full (spec 8.7).
    fn write<'a>(&'a self, bytes: &'a [u8]) -> WriteFuture<'a>;
}

/// The per-connection slot that a call reaches through its side requests (ruling 16).
pub struct ListenerSlot {
    /// The output of the connection.
    pub writer: Arc<dyn ListenerOutput>,
    /// The identity of the connection: `None` before a good `ctx.authenticate`, and after a recheck that found it gone.
    pub identity: Mutex<Option<ConnIdentity>>,
    /// The check of a bearer.
    pub auth: Arc<dyn ListenerAuth>,
}

impl std::fmt::Debug for ListenerSlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ListenerSlot").field("identity", &self.identity().map(|identity| identity.user.id)).finish_non_exhaustive()
    }
}

impl ListenerSlot {
    /// A slot with no identity.
    #[must_use]
    pub fn new(writer: Arc<dyn ListenerOutput>, auth: Arc<dyn ListenerAuth>) -> ListenerSlot {
        ListenerSlot { writer, identity: Mutex::new(None), auth }
    }

    fn kept(&self) -> MutexGuard<'_, Option<ConnIdentity>> {
        self.identity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of the identity of the connection now.
    #[must_use]
    pub fn identity(&self) -> Option<ConnIdentity> {
        self.kept().clone()
    }

    fn set(&self, identity: Option<ConnIdentity>) {
        *self.kept() = identity;
    }
}

/// One listener call.
#[derive(Debug, Clone)]
pub struct ListenerCallInput {
    /// The full name of the listener.
    pub listener: String,
    /// The id of the connection (not secret).
    pub connection: String,
    /// The address of the peer, as text (`127.0.0.1:5000` or `127.0.0.1`).
    pub peer: String,
    /// The state that the last call gave, as JSON text; `None` before the first state.
    pub state: Option<String>,
    /// The frame of an `onFrame` call; `None` for the `onConnect` call.
    pub frame: Option<Bytes>,
}

/// The form of the next frame (spec 8.4), as a valid result gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextFrame {
    /// The bytes up to the next LF.
    Line,
    /// Exactly this count of bytes: 1 to `maxFrame`.
    Bytes(usize),
    /// The lines up to a line equal to this text: 1 to 64 bytes of ASCII, with no CR and no LF.
    Until(Vec<u8>),
}

/// A valid result: the new state (`None`: keep), the next frame, the close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerAnswer {
    /// The JSON text of the new state; `None` when the result has no `state`.
    pub state: Option<String>,
    /// The form of the next frame.
    pub next: NextFrame,
    /// True: the server sends what the call wrote, then closes the connection.
    pub close: bool,
}

/// Why a listener call gives no answer. Each closes the connection with the close reply.
#[derive(Debug, Clone, PartialEq)]
pub enum ListenerCallFailure {
    /// No place came in the wait (`listener_busy`).
    Busy,
    /// The result is wrong; the text is the member at fault (`$` for the whole result) (`listener_result_invalid`).
    Invalid(String),
    /// A throw, a limit, out of memory, the end of the thread, or work in flight at the end (`CallError::Floating`).
    Failed(CallError),
    /// A recheck in the call found the caller gone (`session_ended`): the identity of the connection is dropped.
    SessionEnded,
}

impl ListenerCallFailure {
    /// The stable code: `listener_busy`, `listener_result_invalid`, `listener_call_failed` or `session_ended`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            ListenerCallFailure::Busy => "listener_busy",
            ListenerCallFailure::Invalid(_) => "listener_result_invalid",
            ListenerCallFailure::Failed(_) => "listener_call_failed",
            ListenerCallFailure::SessionEnded => "session_ended",
        }
    }
}

/// What the side requests of one listener call use: the slot of its connection, the peer address, and the frame.
pub struct ListenerCallSide {
    slot: Arc<ListenerSlot>,
    peer: Option<IpAddr>,
    frame: Mutex<Option<Bytes>>,
}

impl std::fmt::Debug for ListenerCallSide {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ListenerCallSide").field("slot", &self.slot).finish_non_exhaustive()
    }
}

/// How a listener side request is served.
pub(crate) enum Prepared {
    /// The answer now, with its bytes.
    Now(String, Option<Bytes>),
    /// The answer when the work ends.
    Later(Pin<Box<dyn Future<Output = String> + Send>>),
}

const DONE: &str = r#"{"done":true}"#;

fn refusal(code: &'static str, message: String) -> String {
    error_text(&DbError { code, message, field: None, reason: None })
}

/// Serves `listener.write`, `listener.authenticate` and `listener.frame` for the connection of the call (`context`). A
/// call that is not a listener call has no connection: each is `unavailable_here`.
pub(crate) fn prepare(kind: SideKind, text: &str, bytes: Option<Bytes>, context: &SideContext) -> Prepared {
    let Some(side) = context.listener.clone() else {
        return Prepared::Now(unavailable_here(format!("{} works only in a listener call", kind.name())), None);
    };
    match kind {
        SideKind::ListenerFrame => match side.frame.lock().unwrap_or_else(PoisonError::into_inner).take() {
            Some(frame) => Prepared::Now(DONE.to_string(), Some(frame)),
            None => Prepared::Now(unavailable_here("listener.frame: the call has no frame, or took it already".to_string()), None),
        },
        SideKind::ListenerWrite => {
            let bytes = bytes.unwrap_or_default();
            Prepared::Later(Box::pin(async move {
                match side.slot.writer.write(&bytes).await {
                    Ok(()) => DONE.to_string(),
                    Err(OutputGone) => unavailable_here("ctx.write: the connection is closed".to_string()),
                }
            }))
        }
        SideKind::ListenerAuthenticate => authenticate(side, text),
        _ => Prepared::Now(unavailable_here(format!("{} is not a request of a listener", kind.name())), None),
    }
}

/// `{ op: 'listener.authenticate', h, token }`: the [`ListenerAuth`] of the slot checks the token; on success the slot
/// keeps the identity and the answer is `{ user: { id, role } }`. A valid token with no `read` scope is
/// `insufficient_scope`, and the slot keeps the identity it had.
fn authenticate(side: Arc<ListenerCallSide>, text: &str) -> Prepared {
    let invalid = || Prepared::Now(refusal("invalid_token", "ctx.authenticate: the token is not valid".to_string()), None);
    // The token is borrowed from the request text: the one copy of it that Rust makes is the `Zeroizing` one. A token with
    // a JSON escape cannot be borrowed; no bearer of the server has one, so it is not valid.
    let Ok(request) = ferrobase_json::from_str::<AuthRequest<'_>>(text) else { return invalid() };
    // A peer address that does not parse has no key of the throttle, so it is not counted.
    let Some(peer) = side.peer else { return invalid() };
    if request.token.is_empty() || request.token.len() > MAX_TOKEN_BYTES {
        side.slot.auth.refused(peer);
        return invalid();
    }
    let token = Zeroizing::new(request.token.to_string());
    Prepared::Later(Box::pin(async move {
        match side.slot.auth.authenticate(token, peer).await {
            // A connection signs in to read with `ctx.db`, so a token with no `read` is refused (fix H ruling R8). The
            // token is valid: it is no throttle failure, and the identity that the connection had stays.
            Ok(identity) if RouteScopes::lacking(identity.scopes, ScopeNeed::Read).is_some() => {
                refusal("insufficient_scope", "ctx.authenticate: the token has no scope read".to_string())
            }
            Ok(identity) => {
                let answer = json!({ "user": { "id": identity.user.id.as_str(), "role": identity.user.role } }).to_string();
                // A later authenticate on the same connection replaces the identity (spec 8.8).
                side.slot.set(Some(identity));
                answer
            }
            Err(ListenerAuthError::Invalid) => refusal("invalid_token", "ctx.authenticate: the token is not valid".to_string()),
            Err(ListenerAuthError::Unavailable) => {
                refusal("server_busy", "ctx.authenticate: the token could not be checked now; send it again".to_string())
            }
        }
    }))
}

/// The token of a `listener.authenticate` request, borrowed from its text.
#[derive(serde::Deserialize)]
struct AuthRequest<'a> {
    token: &'a str,
}

/// The IP address of the peer text: `address:port`, or an address alone.
fn peer_ip(peer: &str) -> Option<IpAddr> {
    peer.parse::<SocketAddr>().map(|address| address.ip()).ok().or_else(|| peer.parse::<IpAddr>().ok())
}

impl Pool {
    /// A hold on the current generation and its listener `name`; `None` when the generation does not define it. Each call
    /// of the connection runs on the generation of the hold (spec 8.9).
    #[must_use]
    pub fn hold_listener(&self, name: &str) -> Option<(RouteHold, ListenerEntry)> {
        let hold = self.hold_current();
        let entry = hold.registrations().listeners.get(name).cloned()?;
        Some((hold, entry))
    }

    /// Runs one listener call (spec 8.5): `onConnect` when `input.frame` is `None`, else `onFrame` with the frame. It waits
    /// at most `wait` for a place of `Class::Listener` on the generation of `hold` (with a held timer of a test, with no
    /// bound), reads the kept identity of `slot` again, and runs the call with the limit `limit`.
    ///
    /// The identity of a call is fixed at its start: a `ctx.authenticate` in the call changes `ctx.user` and `ctx.db` from
    /// the next call on, and the rest of the current call acts for the identity that it started with (fail closed).
    ///
    /// # Errors
    ///
    /// [`ListenerCallFailure`]: no place in time, a wrong result, a failed call, or a caller that a recheck found gone.
    pub async fn listener_call(
        self: &Arc<Self>,
        hold: &RouteHold,
        entry: &ListenerEntry,
        input: ListenerCallInput,
        slot: Arc<ListenerSlot>,
        limit: Duration,
        wait: Duration,
    ) -> Result<ListenerAnswer, ListenerCallFailure> {
        let call = if input.frame.is_some() { "frame" } else { "connect" };
        let span = listener_span(&entry.package, &entry.name, &input.connection, call);
        let started = Instant::now();
        let result = self.run_listener(hold, entry, input, slot, (limit, wait)).instrument(span.clone()).await;
        record_end(&span, started, span_outcome(&result));
        if let Err(failure) = &result {
            span.in_scope(|| report(&entry.name, failure));
        }
        result
    }

    async fn run_listener(
        self: &Arc<Self>,
        hold: &RouteHold,
        entry: &ListenerEntry,
        input: ListenerCallInput,
        slot: Arc<ListenerSlot>,
        (limit, wait): (Duration, Duration),
    ) -> Result<ListenerAnswer, ListenerCallFailure> {
        let place = self.listener_place(hold.generation(), wait).await?;
        let span = tracing::Span::current();
        span.record("build_id", place.build_id());
        // The identity of the connection as it is now (ruling 15): a caller that is gone starts the call with no user.
        let identity = recheck(&slot).await;
        let user = identity.as_ref().map(|identity| identity.user.clone());
        if let Some(user) = &user {
            span.record("user.id", user.id.as_str());
        }
        let ListenerCallInput { listener, connection, peer, state, frame } = input;
        let context = json!({
            "listener": listener,
            "connection": connection,
            "peer": peer,
            "state": state,
            "user": user.as_ref().map(|user| json!({ "id": user.id.as_str(), "role": user.role })),
            "call": if frame.is_some() { "frame" } else { "connect" },
        });
        let seq = Arc::new(CallSeq::new());
        let side = Arc::new(ListenerCallSide { slot: slot.clone(), peer: peer_ip(&peer), frame: Mutex::new(frame) });
        // A write of an impersonation identity carries its mark, as a write of a route does (spec 8.8).
        let mark = identity.as_ref().and_then(|identity| identity.mark.clone());
        let caller = identity.map(|identity| RouteIdentity {
            user: identity.user,
            scopes: identity.scopes,
            mark: identity.mark,
            // The recheck gives the session: a self-delete reads the identity again first.
            session: None,
            recheck: Some(identity.recheck),
        });
        let top = TopCall {
            target: TopTarget::Listener { name: entry.name.clone(), index: entry.index },
            input: context.to_string(),
            origin: Origin { mark, ..Origin::new(connection, user) },
            limit,
            wall_limit: crate::call_backstop(limit),
            job: None,
            route: Some(Arc::new(RouteChannels::for_listener(caller))),
            seq: Some(seq.clone()),
            listener: Some(side),
        };
        let result = place.run(top).await;
        // A recheck in the call found the caller gone: the connection loses its identity and closes, also when the call
        // caught the refusal (as the hub closes the socket of a caller that is gone).
        if seq.caller_gone() {
            slot.set(None);
            return Err(ListenerCallFailure::SessionEnded);
        }
        match result {
            Ok(text) => read_result(&text, entry.options.max_frame).map_err(ListenerCallFailure::Invalid),
            Err(error) => Err(ListenerCallFailure::Failed(error)),
        }
    }

    /// Waits for a place of `Class::Listener` on the generation `generation`: at most `wait`; with a held timer (a test)
    /// with no bound.
    async fn listener_place(self: &Arc<Self>, generation: u64, wait: Duration) -> Result<Place, ListenerCallFailure> {
        let place = self.place_wait_in(Class::Listener, generation);
        let waited = if wait.is_zero() {
            tokio::time::timeout(Duration::ZERO, place).await.ok()
        } else if self.timer_is_held() {
            Some(place.await)
        } else {
            tokio::time::timeout(wait, place).await.ok()
        };
        match waited {
            None => Err(ListenerCallFailure::Busy),
            Some(PlaceWait::Place(place)) => Ok(place),
            // The pool ended, or no thread of the generation of the connection is left (only a `stream` route call is
            // refused).
            Some(PlaceWait::Closed | PlaceWait::Gone | PlaceWait::Refused) => {
                Err(ListenerCallFailure::Failed(CallError::Recreated("thread_ended")))
            }
        }
    }
}

/// The kept identity of `slot` as it is now: the recheck runs on a blocking thread (it reads the database). A caller that
/// is gone is dropped from the slot; a check that could not run gives no user to this call and keeps the identity.
async fn recheck(slot: &ListenerSlot) -> Option<ConnIdentity> {
    let kept = slot.identity()?;
    let check = kept.recheck.clone();
    let context = TraceContext::capture();
    let checked = ferrobase_log::spawn_blocking(move || context.run(|| check.0.check())).await;
    match checked {
        Ok(Ok(fresh)) => {
            // The mark is of the session of the token: a recheck keeps it.
            let identity = ConnIdentity { user: fresh.user, scopes: fresh.scopes, recheck: kept.recheck, mark: kept.mark };
            slot.set(Some(identity.clone()));
            Some(identity)
        }
        Ok(Err(CallerGone::Ended)) => {
            slot.set(None);
            tracing::debug!("session_ended: the identity of the connection is gone; the call starts with no user");
            None
        }
        Ok(Err(CallerGone::Fault)) | Err(_) => {
            tracing::warn!("session_unchecked: the identity of the connection could not be read; this call has no user");
            None
        }
    }
}

/// The answer of the result text of a call: the wrapper of the JS half (`{ empty: true }` for `undefined`, `{ value }`,
/// or `{ fault: { path, why } }`), read as untrusted JSON. `Err` names the member at fault.
fn read_result(text: &str, max_frame: usize) -> Result<ListenerAnswer, String> {
    let whole = || "$".to_string();
    let wrapper: Value = ferrobase_json::from_str(text).map_err(|_| whole())?;
    let Some(wrapper) = wrapper.as_object().filter(|object| object.len() == 1) else { return Err(whole()) };
    if wrapper.get("empty") == Some(&Value::Bool(true)) {
        return Ok(ListenerAnswer { state: None, next: NextFrame::Line, close: false });
    }
    if let Some(fault) = wrapper.get("fault") {
        return Err(member_of(fault.get("path").and_then(Value::as_str).unwrap_or("$")));
    }
    let Some(result) = wrapper.get("value").and_then(Value::as_object) else { return Err(whole()) };
    if let Some(key) = result.keys().find(|key| !matches!(key.as_str(), "state" | "next" | "close")) {
        return Err(cut(key).to_string());
    }
    let state = match result.get("state") {
        None => None,
        Some(value) => {
            let text = serde_json::to_string(value).map_err(|_| "state".to_string())?;
            if text.len() > MAX_STATE_BYTES {
                return Err("state".to_string());
            }
            Some(text)
        }
    };
    let next = match result.get("next") {
        None => NextFrame::Line,
        Some(value) => next_of(value, max_frame).ok_or_else(|| "next".to_string())?,
    };
    let close = match result.get("close") {
        None => false,
        Some(Value::Bool(close)) => *close,
        Some(_) => return Err("close".to_string()),
    };
    Ok(ListenerAnswer { state, next, close })
}

/// `'line'`, `{ bytes: n }` with `n` from 1 to `max_frame`, or `{ until: text }` with 1 to 64 bytes of ASCII and no CR or
/// LF; `None` for each other value.
fn next_of(value: &Value, max_frame: usize) -> Option<NextFrame> {
    if value.as_str() == Some("line") {
        return Some(NextFrame::Line);
    }
    let object = value.as_object().filter(|object| object.len() == 1)?;
    if let Some(count) = object.get("bytes") {
        let count = count.as_u64().and_then(|count| usize::try_from(count).ok())?;
        return (1..=max_frame).contains(&count).then_some(NextFrame::Bytes(count));
    }
    let text = object.get("until")?.as_str()?;
    let good = (1..=MAX_UNTIL_BYTES).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii() && byte != b'\r' && byte != b'\n');
    good.then(|| NextFrame::Until(text.as_bytes().to_vec()))
}

/// The member of a fault path: `state` for `$.state.a`, `$` for the whole result.
fn member_of(path: &str) -> String {
    let Some(rest) = path.strip_prefix("$.") else { return "$".to_string() };
    let end = rest.find(['.', '[']).unwrap_or(rest.len());
    cut(&rest[..end]).to_string()
}

/// `text` cut to `MAX_MEMBER_BYTES` at a border of a character.
fn cut(text: &str) -> &str {
    let mut end = text.len().min(MAX_MEMBER_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The span of one listener call (spec 8.12): `debug`, as the span of an `after` run or a registry entry.
fn listener_span(package: &PackageName, listener: &str, connection: &str, call: &str) -> tracing::Span {
    tracing::debug_span!(
        "ferrobase.listener",
        package = package.as_str(),
        kind = "listener",
        listener,
        connection,
        call,
        user.id = tracing::field::Empty,
        build_id = tracing::field::Empty,
        duration_us = tracing::field::Empty,
        outcome = tracing::field::Empty,
        reason = tracing::field::Empty,
    )
}

fn span_outcome(result: &Result<ListenerAnswer, ListenerCallFailure>) -> Outcome {
    match result {
        Ok(_) => Outcome::OK,
        Err(ListenerCallFailure::Failed(error)) => Outcome { outcome: error.outcome(), reason: error.reason() },
        Err(ListenerCallFailure::Busy) => Outcome { outcome: "busy", reason: Some("listener_busy") },
        Err(ListenerCallFailure::Invalid(_)) => Outcome { outcome: "invalid", reason: Some("listener_result_invalid") },
        Err(ListenerCallFailure::SessionEnded) => Outcome { outcome: "session_ended", reason: Some("session_ended") },
    }
}

/// The log line of a call that gave no answer. No line holds a frame byte, a written byte, the state or a token; the
/// detail and the stack of a failure are the texts of the call, as in `after_hook_failed`.
fn report(listener: &str, failure: &ListenerCallFailure) {
    match failure {
        ListenerCallFailure::Busy => {
            tracing::warn!(listener, "listener_busy: a listener call found no place in time; the connection closes");
        }
        ListenerCallFailure::Invalid(member) => tracing::warn!(
            listener,
            member = member.as_str(),
            "listener_result_invalid: a listener call gave a result that the server does not accept; the connection closes"
        ),
        ListenerCallFailure::Failed(error) => tracing::error!(
            listener,
            outcome = error.outcome(),
            reason = error.reason().unwrap_or_default(),
            detail = %detail(error),
            stack = stack_of(error),
            "listener_call_failed: a listener call failed; the connection closes"
        ),
        ListenerCallFailure::SessionEnded => {
            tracing::debug!(listener, "session_ended: the caller of the connection is gone; the connection closes");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ListenerAnswer, NextFrame, member_of, next_of, peer_ip, read_result};
    use serde_json::json;

    /// The member of a fault path is its first part, and the whole result is `$`.
    #[test]
    fn the_member_of_a_fault_is_the_first_part_of_its_path() {
        assert_eq!(member_of("$.state.a[2]"), "state");
        assert_eq!(member_of("$.next"), "next");
        assert_eq!(member_of("$[1]"), "$");
        assert_eq!(member_of("$"), "$");
    }

    /// `next` at each limit, and one step past it.
    #[test]
    fn next_takes_its_forms_at_their_limits_only() {
        assert_eq!(next_of(&json!("line"), 10), Some(NextFrame::Line));
        assert_eq!(next_of(&json!({ "bytes": 1 }), 10), Some(NextFrame::Bytes(1)));
        assert_eq!(next_of(&json!({ "bytes": 10 }), 10), Some(NextFrame::Bytes(10)));
        assert_eq!(next_of(&json!({ "until": "a".repeat(64) }), 10), Some(NextFrame::Until(vec![b'a'; 64])));
        for wrong in [
            json!({ "bytes": 0 }),
            json!({ "bytes": 11 }),
            json!({ "bytes": 1.5 }),
            json!({ "until": "" }),
            json!({ "until": "a".repeat(65) }),
            json!({ "until": "a\r" }),
            json!({ "until": "a\nb" }),
            json!({ "until": "é" }),
            json!({ "bytes": 1, "until": "." }),
            json!("lines"),
            json!(null),
        ] {
            assert_eq!(next_of(&wrong, 10), None, "{wrong}");
        }
    }

    /// The wrapper of the JS half: an empty result, a value, a fault, and text that is not a wrapper.
    #[test]
    fn the_result_wrapper_is_read_as_untrusted_json() {
        let empty = ListenerAnswer { state: None, next: NextFrame::Line, close: false };
        assert_eq!(read_result(r#"{"empty":true}"#, 10), Ok(empty));
        assert_eq!(
            read_result(r#"{"value":{"state":{"a":1},"close":true}}"#, 10),
            Ok(ListenerAnswer { state: Some(r#"{"a":1}"#.to_string()), next: NextFrame::Line, close: true })
        );
        assert_eq!(read_result(r#"{"fault":{"path":"$.state.f","why":"is a function"}}"#, 10), Err("state".to_string()));
        assert_eq!(read_result(r#"{"value":null}"#, 10), Err("$".to_string()));
        assert_eq!(read_result(r#"{"value":{"close":1}}"#, 10), Err("close".to_string()));
        assert_eq!(read_result(r#"{"empty":true,"value":{}}"#, 10), Err("$".to_string()));
        assert_eq!(read_result("[", 10), Err("$".to_string()));
    }

    #[test]
    fn the_peer_address_is_an_address_with_or_without_a_port() {
        assert_eq!(peer_ip("127.0.0.1:5000"), "127.0.0.1".parse().ok());
        assert_eq!(peer_ip("[::1]:5000"), "::1".parse().ok());
        assert_eq!(peer_ip("::1"), "::1".parse().ok());
        assert_eq!(peer_ip("localhost"), None);
    }
}
