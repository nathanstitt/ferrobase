//! Sessions from the route of a package (the package-sessions design, R7 to R18): the email proof of a route call, the
//! slot of the session that a route call starts, and the service of the binary that checks, mails and starts.
//!
//! An email proof is a server record, not the word of the package. `codes.issue({ proof: 'email', mail })` makes the code
//! in Rust, stores the normal form of the email with the code, and mails the code through the service: server code never
//! sees it. A redeem of such a code in a route call puts `(package, email)` in the `ProofSlot` of that attempt of the
//! call. The slot dies with the attempt: another request, an `after()` run, a job, a hook and a retry attempt each have
//! their own empty slot, and only a route call has one that a redeem fills.
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::PackageName;
use ferrobase_data::grants::SessionsGrant;
use zeroize::Zeroizing;

use crate::side::{SideContext, Taken, error_message, unavailable_here};

/// The client of a route request, as the HTTP side read it (Rust, never the text of a request).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteClient {
    /// The client address: the peer, or the address that a trusted proxy gives (`client_address`).
    pub ip: IpAddr,
    /// The user agent, cut as the auth routes cut it.
    pub user_agent: String,
    /// True when the request has an `Origin`, a `Sec-Fetch-Site` or a `Sec-Fetch-Mode` header (a browser).
    pub browser: bool,
    /// True when the method of the request is POST, PUT, PATCH or DELETE: a session starts only in such a request.
    pub start_method: bool,
    /// True when the request has one `Origin`, the server allows it (the rule of the auth guard), and its
    /// `Sec-Fetch-Site` is absent, `same-origin` or `none`. A browser start needs it (checklist 7).
    pub origin_allowed: bool,
}

/// A session that a route call started: its id, and the refresh token of the cookie that Rust appends to the answer of a
/// browser.
pub struct StartedSession {
    /// The id of the session row.
    pub id: String,
    /// The refresh token of the cookie, for a browser start; `None` for another client (the token is in the body).
    pub cookie: Option<Zeroizing<String>>,
    /// `auth.sessionIdleDays` at the start: the `Max-Age` of the cookie.
    pub idle_days: u32,
}

impl std::fmt::Debug for StartedSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The cookie holds a refresh token: it is never printed.
        f.debug_struct("StartedSession").field("id", &self.id).finish_non_exhaustive()
    }
}

/// The state of the session slot of one route request.
enum SlotState {
    /// No start yet.
    Empty,
    /// A start is in flight.
    Starting,
    /// A start wrote its session.
    Started(StartedSession),
    /// The answer of the route went out: no start can come now.
    Closed,
}

/// The session slot of one route request (R15): at most one start for each request, and the HTTP side takes the started
/// session when the answer goes out. The HTTP side makes one for each route request; a call that is not a route call has
/// none.
pub struct RouteSessionSlot {
    client: RouteClient,
    state: Mutex<SlotState>,
}

impl std::fmt::Debug for RouteSessionSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteSessionSlot").field("client", &self.client).finish_non_exhaustive()
    }
}

impl RouteSessionSlot {
    /// An empty slot for a request of `client`.
    #[must_use]
    pub fn new(client: RouteClient) -> Arc<RouteSessionSlot> {
        Arc::new(RouteSessionSlot { client, state: Mutex::new(SlotState::Empty) })
    }

    /// The client of the request.
    #[must_use]
    pub fn client(&self) -> &RouteClient {
        &self.client
    }

    fn state(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes the slot (the answer goes out) and gives the session that the call started, if any. A start that is still in
    /// flight then finds the slot closed, and gets its session back to end it.
    pub fn close(&self) -> Option<StartedSession> {
        match std::mem::replace(&mut *self.state(), SlotState::Closed) {
            SlotState::Started(started) => Some(started),
            SlotState::Empty | SlotState::Starting | SlotState::Closed => None,
        }
    }

    /// Marks a start in flight. `conflict` when the call started (or starts) a session already; `unavailable_here` when
    /// the answer went out.
    pub(crate) fn begin(&self) -> Result<(), &'static str> {
        let mut state = self.state();
        match *state {
            SlotState::Empty => {
                *state = SlotState::Starting;
                Ok(())
            }
            SlotState::Starting | SlotState::Started(_) => Err("conflict"),
            SlotState::Closed => Err("unavailable_here"),
        }
    }

    /// Gives the slot back after a start in flight that wrote no session row, so that the call may start again. A slot
    /// that is not in flight stays as it is.
    pub(crate) fn abort(&self) {
        let mut state = self.state();
        if matches!(*state, SlotState::Starting) {
            *state = SlotState::Empty;
        }
    }

    /// Keeps the session of the start in flight. When the slot was closed first, the session comes back, for its end.
    /// The sessions service calls it in the same work as the write of the session, so that a call that dropped the start
    /// (a route that did not wait for it) leaves no session that nothing ends.
    ///
    /// # Errors
    ///
    /// The session, when the answer of the route went out first: the caller ends it.
    pub fn finish(&self, started: StartedSession) -> Result<(), StartedSession> {
        let mut state = self.state();
        match *state {
            SlotState::Closed => Err(started),
            SlotState::Empty | SlotState::Starting | SlotState::Started(_) => {
                *state = SlotState::Started(started);
                Ok(())
            }
        }
    }
}

/// An email that a code of the package proved in this route call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailProof {
    /// The package whose code it was.
    pub package: PackageName,
    /// The normal form of the email (`ferrobase_auth::names::email`), as the code stored it.
    pub email: String,
}

/// The email proof of one attempt of a call (R7): empty at the start of the attempt; a redeem of an email-proof code in
/// a route call fills it. It is made in `Place::attempt`, once for each attempt, and no other call can reach it.
#[derive(Debug, Default)]
pub(crate) struct ProofSlot(Mutex<Option<EmailProof>>);

impl ProofSlot {
    /// Records `proof`; a later redeem replaces an earlier one.
    pub(crate) fn set(&self, proof: EmailProof) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(proof);
    }

    /// The proof of the attempt, if any.
    pub(crate) fn get(&self) -> Option<EmailProof> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// A refusal of the service, as server code sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionsRefusal {
    /// The error code (`invalid_email`, `rate_limited`, `mail_failed`, `unavailable_here`, ...).
    pub code: &'static str,
    /// The HTTP status of the code.
    pub status: u16,
    /// The message that server code sees. It holds no code and no token.
    pub message: String,
}

/// The work of one request of the service: its JSON answer, or a refusal.
pub type SessionsFuture = Pin<Box<dyn Future<Output = Result<serde_json::Value, SessionsRefusal>> + Send + 'static>>;

/// The mail of an email-proof code, as the package wrote it: plain text only, and `text` holds `{code}` one time, as a
/// token of its own. An HTML part could put the code in a URL that a remote image load or a link scanner opens.
#[derive(Clone, PartialEq, Eq)]
pub struct CodeMail {
    /// The subject: one line of 1 to 512 bytes.
    pub subject: String,
    /// The text, with `{code}` one time, as a token of its own.
    pub text: String,
}

impl std::fmt::Debug for CodeMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodeMail")
    }
}

/// The mail of one email-proof code. It has no `Debug` that prints the code.
pub struct MailCodeRequest {
    /// The package of the code.
    pub package: PackageName,
    /// The normal form of the email: the one address that gets the mail.
    pub email: String,
    /// The code.
    pub code: Zeroizing<String>,
    /// The texts of the package, with `{code}`.
    pub mail: CodeMail,
}

impl std::fmt::Debug for MailCodeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailCodeRequest").field("package", &self.package).finish_non_exhaustive()
    }
}

/// `ctx.auth.users.ensure` (Task 7).
#[derive(Debug, Clone)]
pub struct EnsureRequest {
    /// The package of the call.
    pub package: PackageName,
    /// The client of the route request.
    pub client: RouteClient,
    /// The grant `sessions` of the package, from the generation of the call.
    pub grant: Option<SessionsGrant>,
    /// The email proof of the call.
    pub proof: Option<EmailProof>,
    /// The email of the user.
    pub email: String,
    /// The name of a new user.
    pub name: Option<String>,
}

/// `ctx.auth.sessions.start` (Task 8).
#[derive(Debug, Clone)]
pub struct StartRequest {
    /// The package of the call.
    pub package: PackageName,
    /// The client of the route request.
    pub client: RouteClient,
    /// The grant `sessions` of the package, from the generation of the call.
    pub grant: Option<SessionsGrant>,
    /// The email proof of the call.
    pub proof: Option<EmailProof>,
    /// The id of the user.
    pub user: String,
    /// The reason of the session.
    pub reason: String,
    /// The lifetime of the session, in milliseconds.
    pub ttl_ms: Option<i64>,
    /// The session slot of the route request: the service keeps the started session in it ([`RouteSessionSlot::finish`]).
    pub slot: Arc<RouteSessionSlot>,
}

/// The sessions service of server code; the binary gives it (`PackageSessionsService`).
pub trait AppSessions: Send + Sync {
    /// The checks of an email-proof code before it is made: the normal form of `email` (`invalid_email`), then class K by
    /// the client address `ip` and by that email (`rate_limited`). The normal form.
    ///
    /// # Errors
    ///
    /// The refusal of a check.
    fn code_check(&self, package: &PackageName, ip: IpAddr, email: &str) -> Result<String, SessionsRefusal>;

    /// Mails the code of `request` (the code takes the place of `{code}`), with the limits of the app mail.
    fn send_code(&self, request: MailCodeRequest) -> SessionsFuture;

    /// `ctx.auth.users.ensure`.
    fn ensure(&self, request: EnsureRequest) -> SessionsFuture;

    /// The checks of the options of `ctx.auth.sessions.start` that need no write: the reason and the ttl
    /// (`invalid_request`). The host runs them before it takes the session slot of the call.
    ///
    /// # Errors
    ///
    /// The refusal of a check.
    fn start_check(&self, reason: &str, ttl_ms: Option<i64>) -> Result<(), SessionsRefusal>;

    /// `ctx.auth.sessions.start`: the session answer as JSON. A browser answer has no refresh token: it goes in the cookie
    /// of the [`StartedSession`]. The work starts at this call, not at the first poll of the future, and it does not stop
    /// when the future is dropped: after the write it gives the session to `request.slot` ([`RouteSessionSlot::finish`]),
    /// and ends it (reason `route_failed`, answer `server_error`) when the slot is closed. A refusal wrote no session
    /// row, except a `server_error`, after which the host takes no other start in the call.
    fn start(&self, request: StartRequest) -> SessionsFuture;

    /// Ends the session `session` that a route call started and that no answer carries (reason `route_failed`). The end
    /// goes on when the future is dropped after its first poll.
    fn end_started(&self, session: String) -> Pin<Box<dyn Future<Output = ()> + Send>>;

    /// Counts a failed redeem of an email-proof code of the client address `ip` in class T.
    fn failed_proof(&self, ip: IpAddr);

    /// Class T of the client address `ip`, before a redeem in a route call (decision D9).
    ///
    /// # Errors
    ///
    /// `rate_limited`.
    fn proof_check(&self, ip: IpAddr) -> Result<(), SessionsRefusal>;
}

/// The place of the code in the texts of a code mail.
pub const CODE_PLACE: &str = "{code}";

/// The longest subject of a code mail, in bytes.
pub const MAX_MAIL_SUBJECT_BYTES: usize = 512;

/// The longest text or HTML part of a code mail, in bytes (as `mail.send`).
pub const MAX_MAIL_BODY_BYTES: usize = 1024 * 1024;

/// The longest ttl of an email-proof code: 15 minutes.
pub const MAX_PROOF_CODE_TTL_MS: i64 = 900_000;

/// True for a character that may stand next to [`CODE_PLACE`]: a space, a tab, a line feed or a carriage return. The
/// JS half has the same four (`codeSpace`).
fn code_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// True when `text` holds [`CODE_PLACE`] exactly one time, as a token of its own: the character before it and the one
/// after it are each a space, a tab or a line end (`code_space`), or the start or the end of the text. So no URL, tag or word holds the code.
#[must_use]
pub fn one_code_place(text: &str) -> bool {
    let mut places = text.match_indices(CODE_PLACE);
    let (Some((at, _)), None) = (places.next(), places.next()) else { return false };
    let before = text[..at].chars().next_back();
    let after = text[at + CODE_PLACE.len()..].chars().next();
    before.is_none_or(code_space) && after.is_none_or(code_space)
}

/// The checks of a code mail of the JS half, again: the subject is one line of 1 to 512 bytes; the text is at most
/// 1 MiB and holds `{code}` one time, as a token of its own. The message of the first check that fails.
pub(crate) fn mail_problem(mail: &CodeMail) -> Option<&'static str> {
    let subject = &mail.subject;
    if subject.is_empty() || subject.len() > MAX_MAIL_SUBJECT_BYTES || subject.contains(['\r', '\n']) {
        return Some("the subject of the mail is not one line of 1 to 512 bytes");
    }
    if mail.text.len() > MAX_MAIL_BODY_BYTES || !one_code_place(&mail.text) {
        return Some("the text of the mail must hold {code} one time, as a word of its own, in at most 1 MiB");
    }
    None
}

/// The work that answers a side request of the service: the answer text.
pub(crate) type SideWork = Pin<Box<dyn Future<Output = String> + Send>>;

/// The names that a request of `auth.users.ensure` may have.
const ENSURE_NAMES: [&str; 4] = ["op", "h", "email", "name"];

/// The text field `field` of an ensure request: `None` when absent or null.
fn ensure_text(json: &serde_json::Map<String, serde_json::Value>, field: &str) -> Result<Option<String>, String> {
    match json.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(error_message("invalid_request", &format!("ctx.auth.users.ensure: {field} must be a string"))),
    }
}

/// The checks of `ctx.auth.users.ensure` (side kind `auth.users.ensure`) that need no service, in order: a route call
/// that is not a listener call or a seed (`unavailable_here`; the side requests refuse a transaction and a hook before
/// this), a sessions service (`unavailable_here`), the grant `sessions` of the package of the call
/// (`capability_missing`), and the names and types of the request (`invalid_request`). The package, the client, the grant
/// and the email proof come from the call, never from the text of the request. The service checks the rest.
pub(crate) fn prepare_ensure(text: &str, context: &SideContext, taken: Taken) -> Result<SideWork, String> {
    let name = "ctx.auth.users.ensure";
    let route = context.route.as_ref().filter(|_| context.listener.is_none() && context.seed.is_none());
    let Some((route, http)) = route.and_then(|route| route.http.as_ref().map(|http| (route, http))) else {
        return Err(unavailable_here(format!("{name} works only in a route call")));
    };
    let Some(service) = context.sessions.clone() else {
        return Err(unavailable_here(format!("{name} needs a server")));
    };
    let Some(package) = context.fetch.package.clone() else {
        return Err(unavailable_here(format!("{name} works only in the call of a package")));
    };
    let Some(grant) = context.fetch.grants.sessions.clone() else {
        return Err(error_message("capability_missing", &format!("{name} needs the capability sessions of the package {package}")));
    };
    let Some(serde_json::Value::Object(json)) = serde_json::from_str::<serde_json::Value>(text).ok() else {
        return Err(error_message("invalid_request", &format!("a request of {name} is a JSON object")));
    };
    if let Some(field) = json.keys().find(|field| !ENSURE_NAMES.contains(&field.as_str())) {
        let cut: String = field.chars().take(64).collect();
        return Err(error_message("invalid_request", &format!("{cut} is not an option of {name}")));
    }
    let Some(email) = ensure_text(&json, "email")? else {
        return Err(error_message("invalid_request", &format!("{name}: email must be a string")));
    };
    let user_name = ensure_text(&json, "name")?;
    let permit = taken.ok_or_else(|| {
        error_message("limit_exceeded", &format!("a call has too many requests in flight: wait for one to end before {name}"))
    })?;
    let request =
        EnsureRequest { package, client: http.client().clone(), grant: Some(grant), proof: route.proof.get(), email, name: user_name };
    let work = service.ensure(request);
    Ok(Box::pin(async move {
        let _held = permit;
        match work.await {
            Ok(answer) => answer.to_string(),
            Err(refusal) => error_message(refusal.code, &refusal.message),
        }
    }))
}

/// The message of a start in a request whose method is not one that writes.
pub const START_METHODS: &str = "a session starts only in a POST, PUT, PATCH or DELETE route";

/// The names that a request of `auth.sessions.start` may have.
const START_NAMES: [&str; 5] = ["op", "h", "user", "reason", "ttlMs"];

/// The checks of `ctx.auth.sessions.start` (side kind `auth.sessions.start`, R13) in the host, in order:
/// `unavailable_here` (not a route call, a listener call or a seed, no session slot, the head of the answer went out
/// already, or no sessions service; the side requests refuse a transaction and a hook before this), the grant
/// `sessions` of the package of the call (`capability_missing`), a request whose method is not POST, PUT, PATCH or
/// DELETE (`invalid_request`, [`START_METHODS`]), the names and types of the request and the checks of
/// [`AppSessions::start_check`] (`invalid_request`), a browser request of an origin that the server does not allow
/// (`origin_refused`), then the session slot of the call (`conflict` for a second start).
/// The package, the client, the grant and the email proof come from the call, never from the text of the request.
pub(crate) fn prepare_start(text: &str, context: &SideContext, taken: Taken) -> Result<SideWork, String> {
    let name = "ctx.auth.sessions.start";
    let route = context.route.as_ref().filter(|_| context.listener.is_none() && context.seed.is_none());
    let Some((route, http)) = route.and_then(|route| route.http.as_ref().map(|http| (route, http))) else {
        return Err(unavailable_here(format!("{name} works only in a route call")));
    };
    if !context.head.is_open() {
        return Err(unavailable_here(format!("{name} works only before the route answers")));
    }
    let Some(service) = context.sessions.clone() else {
        return Err(unavailable_here(format!("{name} needs a server")));
    };
    let Some(package) = context.fetch.package.clone() else {
        return Err(unavailable_here(format!("{name} works only in the call of a package")));
    };
    let Some(grant) = context.fetch.grants.sessions.clone() else {
        return Err(error_message("capability_missing", &format!("{name} needs the capability sessions of the package {package}")));
    };
    let invalid = |message: &str| error_message("invalid_request", &format!("{name}: {message}"));
    // A GET or a HEAD is safe to send from another site (a link, an image), so it never starts a session.
    if !http.client().start_method {
        return Err(invalid(START_METHODS));
    }
    let Some(serde_json::Value::Object(json)) = serde_json::from_str::<serde_json::Value>(text).ok() else {
        return Err(invalid("a request is a JSON object"));
    };
    if let Some(field) = json.keys().find(|field| !START_NAMES.contains(&field.as_str())) {
        let cut: String = field.chars().take(64).collect();
        return Err(error_message("invalid_request", &format!("{cut} is not an option of {name}")));
    }
    let Some(serde_json::Value::String(user)) = json.get("user") else { return Err(invalid("userId must be a string")) };
    let Some(serde_json::Value::String(reason)) = json.get("reason") else { return Err(invalid("reason must be a string")) };
    let ttl_ms = match json.get("ttlMs") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.as_i64().ok_or_else(|| invalid("ttlMs must be a whole number of milliseconds"))?),
    };
    service.start_check(reason, ttl_ms).map_err(|refusal| error_message(refusal.code, &refusal.message))?;
    // A browser gets the refresh cookie, so only a request of the app's own origin may start one (checklist 7).
    if http.client().browser && !http.client().origin_allowed {
        return Err(error_message("origin_refused", &format!("{name}: the origin of the request is not allowed")));
    }
    let permit = taken.ok_or_else(|| {
        error_message("limit_exceeded", &format!("a call has too many requests in flight: wait for one to end before {name}"))
    })?;
    // One start for each route call (R15): a second is `conflict`, also while the first is in flight.
    http.begin().map_err(|code| error_message(code, &format!("{name} starts one session for each route call")))?;
    let request = StartRequest {
        package,
        client: http.client().clone(),
        grant: Some(grant),
        proof: route.proof.get(),
        user: user.clone(),
        reason: reason.clone(),
        ttl_ms,
        slot: http.clone(),
    };
    // The service keeps the session in the slot (or ends it) in its own work, which goes on when the call drops this
    // future: a route that does not wait for its start answers, and the session that commits after it ends.
    let work = service.start(request);
    let slot = http.clone();
    Ok(Box::pin(async move {
        let _held = permit;
        match work.await {
            Ok(answer) => answer.to_string(),
            Err(refusal) => {
                // A refusal wrote no row, so the call may start again; after a fault it is not known, so it may not.
                if refusal.code != "server_error" {
                    slot.abort();
                }
                error_message(refusal.code, &refusal.message)
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> RouteClient {
        RouteClient {
            ip: IpAddr::from([127, 0, 0, 1]),
            user_agent: String::new(),
            browser: false,
            start_method: true,
            origin_allowed: false,
        }
    }

    fn started(id: &str) -> StartedSession {
        StartedSession { id: id.to_string(), cookie: None, idle_days: 30 }
    }

    #[test]
    fn a_slot_takes_one_start_and_gives_it_at_the_close() {
        let slot = RouteSessionSlot::new(client());
        assert_eq!(slot.begin(), Ok(()));
        assert_eq!(slot.begin(), Err("conflict"), "a second start while the first is in flight");
        assert!(slot.finish(started("s1")).is_ok());
        assert_eq!(slot.begin(), Err("conflict"), "a second start after the first");
        assert_eq!(slot.close().map(|session| session.id), Some("s1".to_string()));
        assert_eq!(slot.begin(), Err("unavailable_here"), "the answer went out");
        assert!(slot.close().is_none());
    }

    /// A start that wrote no row gives the slot back; an abort of a slot that is not in flight changes nothing.
    #[test]
    fn an_abort_gives_the_slot_back_only_in_flight() {
        let slot = RouteSessionSlot::new(client());
        assert_eq!(slot.begin(), Ok(()));
        slot.abort();
        assert_eq!(slot.begin(), Ok(()), "the call may start again");
        assert!(slot.finish(started("s3")).is_ok());
        slot.abort();
        assert_eq!(slot.begin(), Err("conflict"), "a started session stays");
        assert_eq!(slot.close().map(|session| session.id), Some("s3".to_string()));
    }

    #[test]
    fn a_start_that_ends_after_the_close_gets_its_session_back() {
        let slot = RouteSessionSlot::new(client());
        assert_eq!(slot.begin(), Ok(()));
        assert!(slot.close().is_none(), "the start is still in flight");
        let back = slot.finish(started("s2")).expect_err("the slot is closed");
        assert_eq!(back.id, "s2");
    }

    #[test]
    fn a_proof_slot_keeps_the_last_proof() {
        let slot = ProofSlot::default();
        assert_eq!(slot.get(), None);
        let proof = |email: &str| EmailProof { package: PackageName::parse("demo").unwrap(), email: email.to_string() };
        slot.set(proof("a@x.example"));
        slot.set(proof("b@x.example"));
        assert_eq!(slot.get(), Some(proof("b@x.example")));
    }

    #[test]
    fn the_code_place_is_counted() {
        assert!(one_code_place("Code: {code}"));
        assert!(one_code_place("{code}"));
        assert!(one_code_place("Code:\n{code}\r\nBye"));
        assert!(one_code_place("Code:\t{code}\t."));
        assert!(!one_code_place("Code"));
        assert!(!one_code_place("{code} and {code}"));
        // A code in a word, a URL or a tag goes out through a link scanner or an image load.
        assert!(!one_code_place("x{code}"));
        assert!(!one_code_place("{code}x"));
        assert!(!one_code_place("Code: {code}."));
        assert!(!one_code_place("https://evil.example/?c={code}"));
        assert!(!one_code_place("https://evil.example/{code} now"));
        assert!(!one_code_place("Code:\u{a0}{code}"));
        let mail = |subject: &str, text: &str| CodeMail { subject: subject.to_string(), text: text.to_string() };
        assert_eq!(mail_problem(&mail("Your code", "Code: {code}")), None);
        assert_eq!(mail_problem(&mail("Your code", "{code}")), None);
        assert!(mail_problem(&mail("", "{code}")).is_some());
        assert!(mail_problem(&mail("a\nb", "{code}")).is_some());
        assert!(mail_problem(&mail(&"s".repeat(513), "{code}")).is_some());
        assert!(mail_problem(&mail("s", "none")).is_some());
        assert!(mail_problem(&mail("s", "https://evil.example/?c={code}")).is_some());
    }
}
