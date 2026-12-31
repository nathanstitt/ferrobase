//! Sessions (spec 8, 9.4, 14): the start of a session, the refresh with rotation, the grace time and reuse, the limits,
//! the end of sessions and the ended-session set, the bearer check, and the sign-in with a password.
//!
//! [`Auth::end_sessions`], the refresh and the trim are the only code that sets `ended_at`; each ends through
//! `Auth::ended_in` and `Auth::after_end`: the commit, then the ended-session set, then the sockets. The one exception is
//! `ops::reset_secrets` of a stopped server, which sets `ended_at` and deletes the rows of the ended sessions itself.
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use ferrobase_data::{UserId, WriteError};
use ferrobase_sync::auth::{AuthRefusal, Binding, SessionKind, UserTag};
use hmac::{Hmac, Mac as _};
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::sync::{Arc, Mutex, PoisonError};
use subtle::ConstantTimeEq as _;

use zeroize::{Zeroize as _, Zeroizing};

use crate::{
    AuthError, AuthResult,
    events::{EventFields, Source, record_in},
    generations::{self, Anchor, Change, Generations, LateSlot, Step, Windows},
    http::address::{limit_key, stored},
    mfa, names, package_sessions,
    password::{QueueKeys, Verified},
    random,
    secrets::{MacLabel, WrapLabel},
    service::{Actor, Auth, Caller, Request, SessionAnswer, SessionView, SignedIn, UserView},
    settings::SignInWith,
    throttle::{LimitClass, ThrottleKey},
    token::{AccessClaims, kid_of, sign_access, verify_access},
};

/// The prefix of a refresh token (spec 7).
pub const REFRESH_PREFIX: &str = "fb_rt_";

/// The longest refresh token text that the server reads: the prefix, the session id (22 characters), the generation
/// (at most 19 digits), two dots and 43 characters of base64url.
pub const REFRESH_TOKEN_BYTES: usize = 6 + 22 + 1 + 19 + 1 + 43;

/// How a refresh token came to R3. The replay limit of the grace time is per channel (spec 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// The refresh cookie of a browser. Tabs race on the same cookie, so it may replay more than one time.
    Cookie,
    /// A refresh token in the body (a native app or a script).
    Body,
}

impl Channel {
    /// The replays of the previous token that each window allows for this channel. One more makes a new pair, or is
    /// reuse when the cap or the reissue limit permits no new pair (G114).
    #[must_use]
    pub const fn grace_replays(self) -> i64 {
        match self {
            Self::Cookie => 5,
            Self::Body => 1,
        }
    }
}

/// The shortest time between two loads of the keys for one unknown `kid` (spec 10).
const KID_RELOAD_MS: i64 = 10_000;

/// The shortest time between two loads of the keys for any unknown `kid` (review 10, item 8).
const ANY_KID_RELOAD_MS: i64 = 1_000;

/// The `kid`s whose load time [`KidReloads`] keeps; past it, the oldest entries go.
const KID_RELOADS_KEPT: usize = 256;

/// When the keys were last loaded for an unknown `kid`: for each `kid`, and for any.
#[derive(Debug, Default)]
pub(crate) struct KidReloads {
    by_kid: std::collections::HashMap<String, i64>,
    any: Option<i64>,
}

impl KidReloads {
    /// True when a load for `kid` at `now` may run; it is then counted. A time in the future (the clock went back)
    /// starts the wait again.
    fn admit(&mut self, kid: &str, now: i64) -> bool {
        let waits = |at: i64, length: i64| now < at.saturating_add(length);
        if let Some(at) = self.any
            && waits(at, ANY_KID_RELOAD_MS)
        {
            if now < at {
                self.any = Some(now);
            }
            return false;
        }
        if let Some(&at) = self.by_kid.get(kid)
            && waits(at, KID_RELOAD_MS)
        {
            if now < at {
                self.by_kid.insert(kid.to_string(), now);
            }
            return false;
        }
        if self.by_kid.len() >= KID_RELOADS_KEPT {
            self.by_kid.retain(|_, at| waits(*at, KID_RELOAD_MS));
            if self.by_kid.len() >= KID_RELOADS_KEPT {
                return false;
            }
        }
        self.any = Some(now);
        self.by_kid.insert(kid.to_string(), now);
        true
    }
}

/// What a first factor or another grant gives to [`Auth::start_session`] (decision P12). Later tasks add the other
/// grants (impersonation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Grant {
    /// The first factor is correct and no second factor is necessary. Only `mfa.rs` builds it.
    FirstFactorDone,
    /// A pending step ended with a correct second factor (R24) or a complete enrolment (R26). Only `mfa.rs` builds it.
    SecondFactorDone,
    /// `ferrobase auth token` (spec 26.3): the CLI, whose authority is the data directory. Only `ops.rs` builds it.
    Cli,
    /// R33 (spec 21): a superuser with step-up acts as another user. Only `impersonation.rs` builds it. The session has
    /// no refresh token; its one access token lives to the session's end.
    Impersonation,
    /// The route of a package starts a session of the kind `package` for a user with this proof (the package-sessions
    /// design). The session has a refresh token (R3) and no step-up proof (`proved_at` is 0). Only
    /// `package_sessions.rs` builds it (and the test support).
    PackageStart(package_sessions::Proof),
}

impl Grant {
    /// The event that a session of this grant writes at its start (spec 23).
    fn event(self) -> &'static str {
        match self {
            Self::Cli => "token.cli",
            Self::Impersonation => "impersonation.start",
            Self::PackageStart(_) => "session.package_start",
            Self::FirstFactorDone | Self::SecondFactorDone => "sign_in",
        }
    }

    /// The detail of the event of [`Grant::event`] for the new session `id`, with the package and the reason of
    /// [`package_of`].
    fn detail(self, new: &NewSession<'_>, package: Option<&(String, String)>, id: &str) -> Value {
        match self {
            Self::Cli => json!({"session": id}),
            Self::Impersonation => json!({"actor": actor_id(new.actor), "target": new.user.as_str()}),
            Self::PackageStart(proof) => {
                let (package, reason) = package.map(|(package, reason)| (package.as_str(), reason.as_str())).unzip();
                json!({"package": package, "reason": reason, "proof": proof.as_str()})
            }
            Self::FirstFactorDone | Self::SecondFactorDone => json!({"method": new.method, "mfa": new.mfa}),
        }
    }
}

/// The user id of an actor, or null for another actor.
fn actor_id(actor: Option<&Actor>) -> Value {
    match actor {
        Some(Actor::User { id, .. }) => Value::from(id.as_str()),
        _ => Value::Null,
    }
}

/// A session that is ready to be written: its id, its tokens and its row (decision P12). [`Auth::prepare_session`]
/// makes it, [`Prepared::insert`] writes it in a transaction of the caller, and [`Prepared::answer`] gives the answer.
/// The pending step uses it to decide and to start a session in one transaction (spec 19.1).
pub(crate) struct Prepared {
    service: Arc<Auth>,
    id: String,
    user: String,
    kind: SessionKind,
    method: String,
    mfa: bool,
    now: i64,
    /// The time of the step-up proof: `now`, or 0 for a package session, which never proves the user (the
    /// package-sessions design).
    proved_at: i64,
    /// The package and the reason of a package session; `None` for each other kind.
    package: Option<(String, String)>,
    family: Zeroizing<[u8; FAMILY_KEY_BYTES]>,
    refresh: Zeroizing<String>,
    hash: [u8; 32],
    access_token: String,
    expires_at: i64,
    max: i64,
    source: Source,
    event: &'static str,
    detail: Value,
    actor: Option<Actor>,
    /// True for an impersonation session (spec 21): no refresh token and no family key; the row has the actor and the
    /// actor's session.
    impersonation: bool,
}

/// What [`Prepared::insert`] found.
pub(crate) enum Started {
    /// The user is gone.
    Gone,
    /// The user is disabled.
    Disabled,
    /// The session row is written; the user's view.
    Live(UserView),
}

impl Prepared {
    /// The user of the session.
    pub(crate) fn user(&self) -> &str {
        &self.user
    }

    /// The id of the session.
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// Writes the session row and its event in `tx`, when the user exists and is not disabled. The family key is
    /// sealed here, on the writer, where a master key rotation swaps the key (spec 10).
    pub(crate) fn insert(&self, tx: &Transaction<'_>) -> Result<Started, WriteError> {
        let Some((user, disabled)) = user_row(tx, &self.user)? else { return Ok(Started::Gone) };
        if disabled {
            return Ok(Started::Disabled);
        }
        // An impersonation session has no refresh token, so no hash and no family key (spec 21).
        let (sealed_family, hash) = if self.impersonation {
            (None, None)
        } else {
            let sealed = self
                .service
                .master()
                .wrap_key(WrapLabel::RefreshFamily)
                .seal(SESSIONS, self.id.as_bytes(), self.family.as_slice())
                .map_err(|error| WriteError::Storage(error.message))?;
            (Some(sealed), Some(self.hash.as_slice()))
        };
        let (actor, actor_session) = match (&self.actor, self.impersonation) {
            (Some(Actor::User { id, session, .. }), true) => (Some(id.as_str()), Some(session.as_str())),
            _ => (None, None),
        };
        let seq = next_session_seq(tx)?;
        let (package, reason) = match &self.package {
            Some((package, reason)) => (Some(package.as_str()), Some(reason.as_str())),
            None => (None, None),
        };
        tx.execute(
            "INSERT INTO _sessions (id, user, kind, method, created_at, last_used_at, proved_at, mfa_at, refresh_hash, \
             expires_at, user_agent, ip, tokens_until, family_key, seq, actor, actor_session, package, reason) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?16, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?17, ?18)",
            params![
                self.id,
                self.user,
                self.kind.as_str(),
                self.method,
                self.now,
                self.mfa.then_some(self.now),
                hash,
                self.max,
                self.source.user_agent,
                self.source.ip,
                self.expires_at,
                sealed_family,
                seq,
                actor,
                actor_session,
                self.proved_at,
                package,
                reason
            ],
        )?;
        let fields = EventFields {
            at: self.now,
            user: Some(&self.user),
            actor: self.actor.as_ref(),
            session: Some(&self.id),
            api_token: None,
            source: &self.source,
            detail: self.detail.clone(),
        };
        record_in(tx, self.event, fields)?;
        Ok(Started::Live(user))
    }

    /// The session answer, after the commit of [`Prepared::insert`].
    pub(crate) fn answer(self, user: UserView) -> SessionAnswer {
        let (package, reason) = self.package.unzip();
        SessionAnswer {
            access_token: self.access_token,
            expires_at: self.expires_at,
            refresh_token: (!self.impersonation).then(|| self.refresh.to_string()),
            user_tag: user.tag.clone(),
            user,
            session: SessionView { id: self.id, kind: self.kind.as_str(), mfa: self.mfa, proved_at: self.proved_at, package, reason },
        }
    }

    /// The answer of what [`Prepared::insert`] found: the session, or `invalid_credentials` when the user is gone and
    /// `user_disabled`.
    ///
    /// # Errors
    ///
    /// `invalid_credentials`, `user_disabled`.
    pub(crate) fn finish(self, started: Started) -> AuthResult<SessionAnswer> {
        match started {
            Started::Gone => Err(invalid_credentials()),
            Started::Disabled => Err(user_disabled()),
            Started::Live(user) => Ok(self.answer(user)),
        }
    }
}

/// A new session.
#[derive(Debug, Clone, Copy)]
pub struct NewSession<'a> {
    /// The user.
    pub user: &'a UserId,
    /// The kind.
    pub kind: SessionKind,
    /// How the user signed in: `password`, `otp`, a provider id, `invite`, `setup`, `cli`.
    pub method: &'a str,
    /// True when a second factor was used.
    pub mfa: bool,
    /// The request.
    pub request: &'a Request<'a>,
    /// Who started the session, for its event; `None` for the user.
    pub actor: Option<&'a Actor>,
    /// The package start of a session of the kind `package`; `None` for each other kind.
    pub package: Option<PackageStart<'a>>,
}

/// What the route of a package gives for a session of the kind `package`.
#[derive(Debug, Clone, Copy)]
pub struct PackageStart<'a> {
    /// The name of the package.
    pub package: &'a str,
    /// The reason: see [`package_sessions::check_reason`].
    pub reason: &'a str,
    /// The life of the session, in milliseconds; `None` for the normal limits.
    pub ttl_ms: Option<i64>,
}

/// Which sessions [`Auth::end_sessions`] ends. Only sessions that did not end yet.
#[derive(Debug, Clone, Copy)]
pub enum Which<'a> {
    /// One session.
    One(&'a str),
    /// Each session of the user, impersonation sessions on the user included.
    AllOf(&'a UserId),
    /// Each session of the user but one.
    AllOfExcept(&'a UserId, &'a str),
    /// Each session that the session `id` started (impersonation).
    StartedBy(&'a str),
    /// Each impersonation session on the user.
    ImpersonationOn(&'a UserId),
    /// Each impersonation session that the user started (the `actor` of the row).
    ImpersonationBy(&'a UserId),
    /// Each package session of the package (a removal of the package or of its grant).
    PackageSessionsOf(&'a str),
    /// Each package session of the user and the package that started with no proof (`method` `demo`): a clear of the
    /// user's demo marker.
    DemoSessionsOf(&'a UserId, &'a str),
}

/// The event that an end records: one row, when a session ended (or always, with `always`).
#[derive(Debug, Clone)]
pub struct Note {
    /// The event name of spec 23.
    pub event: &'static str,
    /// The user of the row; `None` takes the user of the first session that ended.
    pub user: Option<UserId>,
    /// The session of the row; `None` takes the first session that ended.
    pub session: Option<String>,
    /// The address and the user agent of the request.
    pub source: Source,
    /// The detail.
    pub detail: Value,
    /// True to write the row also when no session ended.
    pub always: bool,
}

/// A session that an end ended: its id, its user, and when it leaves the ended-session set.
#[derive(Debug, Clone)]
pub(crate) struct EndedSession {
    pub(crate) id: String,
    pub(crate) user: String,
    pub(crate) forget_after: i64,
}

/// The sessions that an end ended.
pub(crate) type Ended = Vec<EndedSession>;

pub(crate) fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage(format!("the sessions cannot be read or written: {error}"))
}

fn invalid_refresh() -> AuthError {
    AuthError::new("invalid_refresh", 401, "the refresh token is unknown, reused, or of an ended session")
}

fn refresh_superseded() -> AuthError {
    AuthError::new("refresh_superseded", 409, "a newer refresh token replaced this one: use the stored token")
}

pub(crate) fn invalid_credentials() -> AuthError {
    AuthError::new("invalid_credentials", 401, "the name or the password is wrong")
}

pub(crate) fn user_disabled() -> AuthError {
    AuthError::new("user_disabled", 403, "the user is disabled")
}

/// The error of a refusal of a bearer token.
pub(crate) fn refusal(refusal: &AuthRefusal) -> AuthError {
    match refusal {
        AuthRefusal::InvalidToken => AuthError::new("invalid_token", 401, "the access token does not verify"),
        AuthRefusal::TokenExpired => AuthError::new("token_expired", 401, "the access token expired; refresh it"),
        AuthRefusal::SessionEnded => AuthError::new("session_ended", 401, "the session ended"),
        AuthRefusal::UserDisabled => user_disabled(),
        AuthRefusal::Storage(message) => AuthError::storage(message.clone()),
        // A read that a stop round of the WAL ceiling stopped: the caller tries again.
        AuthRefusal::Busy => {
            let mut error = AuthError::new("busy", 503, "the server is busy; try again");
            error.retry_after = Some(1);
            error
        }
    }
}

/// The row of a user that a session answer shows, and whether the user is disabled.
pub(crate) fn user_row(tx: &rusqlite::Connection, user: &str) -> rusqlite::Result<Option<(UserView, bool)>> {
    let sql = "SELECT u.id, u.name, u.email, u.username, u.role, u.superuser, u.email_verified, u.disabled, g.tag \
               FROM users u LEFT JOIN _user_tags g ON g.user = u.id WHERE u.id = ?1";
    tx.query_row(sql, [user], |row| {
        Ok((
            UserView {
                id: row.get(0)?,
                name: row.get(1)?,
                email: row.get(2)?,
                username: row.get(3)?,
                role: row.get(4)?,
                superuser: row.get(5)?,
                email_verified: row.get(6)?,
                tag: row.get::<_, Option<String>>(8)?.map(UserTag::new),
            },
            row.get(7)?,
        ))
    })
    .optional()
}

/// The next number of the session sequence, raised in the transaction. The number never goes back, also when session
/// rows are deleted, so a stale disable bound by it never ends a session that is made later (the ruling after Task 17;
/// SQLite gives a freed top row number again).
pub(crate) fn next_session_seq(tx: &rusqlite::Connection) -> rusqlite::Result<i64> {
    tx.query_row("UPDATE _session_seq SET last = last + 1 WHERE one = 1 RETURNING last", [], |row| row.get(0))
}

/// The sessions that `which` names among the sessions that did not end, in the transaction: the id, the user, and the
/// latest `exp` of an access token that the session got (`tokens_until`, in milliseconds).
fn select_live(tx: &Transaction<'_>, which: Which<'_>) -> rusqlite::Result<Vec<(String, String, i64)>> {
    let (sql, value_a, value_b): (&str, &str, &str) = match which {
        Which::One(id) => ("SELECT id, user, tokens_until FROM _sessions WHERE id = ?1 AND ?2 = ?2 AND ended_at IS NULL", id, ""),
        Which::AllOf(user) => {
            ("SELECT id, user, tokens_until FROM _sessions WHERE user = ?1 AND ?2 = ?2 AND ended_at IS NULL", user.as_str(), "")
        }
        Which::AllOfExcept(user, keep) => {
            ("SELECT id, user, tokens_until FROM _sessions WHERE user = ?1 AND id <> ?2 AND ended_at IS NULL", user.as_str(), keep)
        }
        Which::StartedBy(actor_session) => {
            ("SELECT id, user, tokens_until FROM _sessions WHERE actor_session = ?1 AND ?2 = ?2 AND ended_at IS NULL", actor_session, "")
        }
        Which::ImpersonationOn(user) => (
            "SELECT id, user, tokens_until FROM _sessions WHERE user = ?1 AND kind = 'impersonation' AND ?2 = ?2 AND ended_at IS NULL",
            user.as_str(),
            "",
        ),
        Which::ImpersonationBy(user) => (
            "SELECT id, user, tokens_until FROM _sessions WHERE actor = ?1 AND kind = 'impersonation' AND ?2 = ?2 AND ended_at IS NULL",
            user.as_str(),
            "",
        ),
        Which::PackageSessionsOf(package) => (
            "SELECT id, user, tokens_until FROM _sessions WHERE package = ?1 AND kind = 'package' AND ?2 = ?2 AND ended_at IS NULL",
            package,
            "",
        ),
        Which::DemoSessionsOf(user, package) => (
            "SELECT id, user, tokens_until FROM _sessions \
             WHERE user = ?1 AND package = ?2 AND kind = 'package' AND method = 'demo' AND ended_at IS NULL",
            user.as_str(),
            package,
        ),
    };
    tx.prepare(sql)?.query_map(params![value_a, value_b], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect()
}

/// The length of the family key of a session.
const FAMILY_KEY_BYTES: usize = 32;

/// The secret part of the refresh token of `generation`: HMAC-SHA-256 with the session's family key over the
/// generation (8 bytes, big endian), in base64url with no padding (43 characters). Only the server holds the family
/// key, so it can verify a token of each generation exactly with no stored hash (the ruling after Task 11).
fn generation_secret(family: &[u8], generation: i64) -> AuthResult<Zeroizing<String>> {
    let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(family)
        .map_err(|_| AuthError::storage("the family key of a session is not a MAC key"))?;
    mac.update(&generation.to_be_bytes());
    Ok(Zeroizing::new(BASE64URL_NOPAD.encode(&mac.finalize().into_bytes())))
}

/// The refresh token of `session` and its `generation`, from the session's family key: the text and its hash. The text
/// is `fb_rt_<session>.<generation>.<the secret of the generation>`.
pub(crate) fn new_refresh(family: &[u8], session: &str, generation: i64) -> AuthResult<(Zeroizing<String>, [u8; 32])> {
    let secret = generation_secret(family, generation)?;
    let mut token = Zeroizing::new(String::with_capacity(REFRESH_TOKEN_BYTES));
    token.push_str(&format!("{REFRESH_PREFIX}{session}.{generation}."));
    token.push_str(&secret);
    let hash = random::sha256(&token);
    Ok((token, hash))
}

/// The session, the generation and the secret that a refresh token names, when its text has the form of
/// [`new_refresh`].
fn named_in(token: &str) -> Option<(&str, i64, &str)> {
    let rest = token.strip_prefix(REFRESH_PREFIX)?;
    let mut parts = rest.split('.');
    let (session, generation, secret) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || session.len() != 22 || secret.len() != 43 {
        return None;
    }
    // One text for each generation (review 11, item 1): decimal digits only, and no leading zero.
    let canonical = !generation.is_empty()
        && generation.bytes().all(|byte| byte.is_ascii_digit())
        && (generation == "0" || !generation.starts_with('0'));
    if !canonical {
        return None;
    }
    let generation: i64 = generation.parse().ok()?;
    Some((session, generation, secret))
}

/// The table of the sessions: the associated data of a sealed grace pair, with the session id.
pub(crate) const SESSIONS: &str = "_sessions";

/// The sealed family key of a live session.
const LIVE_FAMILY_KEY: &str = "SELECT family_key FROM _sessions WHERE id = ?1 AND ended_at IS NULL";

/// The pair of tokens of the latest rotation or reissue of a session, kept sealed for the grace time (review 9,
/// item 2).
#[derive(Serialize, Deserialize)]
struct GracePair {
    #[serde(rename = "r")]
    refresh_token: String,
    #[serde(rename = "a")]
    access_token: String,
    #[serde(rename = "e")]
    expires_at: i64,
}

impl Drop for GracePair {
    fn drop(&mut self) {
        self.refresh_token.zeroize();
        self.access_token.zeroize();
    }
}

/// What a refresh found and did in its transaction.
enum Refreshed {
    /// The session answer.
    Live(Box<SessionAnswer>),
    /// The token is refused; the sessions that the refusal ended.
    Refused { refused: RefreshRefused, ended: Ended },
}

/// A refused refresh, and what the route does with it.
#[derive(Debug)]
pub struct RefreshRefused {
    /// The error of the answer.
    pub error: AuthError,
    /// The route keeps the refresh cookie: it names an ended session, and the jar can hold the cookie of a newer
    /// sign-in (G114 R18).
    pub keep_cookie: bool,
    /// The refusal counts in the throttle class T (G114 M3).
    pub counts: bool,
}

/// A refusal with no special case: the cookie is cleared for `invalid_refresh`, and `invalid_refresh` counts.
impl From<AuthError> for RefreshRefused {
    fn from(error: AuthError) -> Self {
        let counts = error.code == "invalid_refresh";
        Self { error, keep_cookie: false, counts }
    }
}

/// The columns of a session row that a refresh reads.
struct RefreshRow {
    user: String,
    kind: String,
    mfa: bool,
    proved_at: i64,
    last_used_at: i64,
    expires_at: i64,
    ended: bool,
    /// The token is the current one, by its hash.
    current: bool,
    /// The token is the anchor, by its hash.
    previous: bool,
    family_key: Option<Vec<u8>>,
    package: Option<String>,
    reason: Option<String>,
    generations: Generations,
}

fn refresh_row(tx: &Transaction<'_>, id: &str, hash: &[u8; 32]) -> Result<Option<RefreshRow>, WriteError> {
    let sql = "SELECT user, kind, mfa_at IS NOT NULL AS mfa, proved_at, last_used_at, expires_at, ended_at IS NOT NULL AS ended, \
               refresh_hash IS ?2 AS current, prev_hash IS ?2 AS previous, family_key, package, reason, generation, \
               high_generation, anchor_generation, anchor_low, rotated_at, prev_until, grace_pair, grace_replays, reissues, \
               late1_generation, late1_until, late1_seen, late2_generation, late2_until, late2_seen \
               FROM _sessions WHERE id = ?1";
    type Columns = (RefreshRow, Option<i64>, Option<i64>, Option<i64>);
    let found: Option<Columns> = tx
        .query_row(sql, params![id, hash.as_slice()], |row| {
            let late = |generation, until, seen| -> rusqlite::Result<LateSlot> {
                Ok(LateSlot { generation: row.get(generation)?, until: row.get(until)?, seen: row.get(seen)? })
            };
            let generations = Generations {
                current: row.get("generation")?,
                high: row.get("high_generation")?,
                anchor: None,
                prev_until: row.get("prev_until")?,
                grace_pair: row.get("grace_pair")?,
                grace_replays: row.get("grace_replays")?,
                reissues: row.get("reissues")?,
                late: [late("late1_generation", "late1_until", "late1_seen")?, late("late2_generation", "late2_until", "late2_seen")?],
            };
            let found = RefreshRow {
                user: row.get("user")?,
                kind: row.get("kind")?,
                mfa: row.get("mfa")?,
                proved_at: row.get("proved_at")?,
                last_used_at: row.get("last_used_at")?,
                expires_at: row.get("expires_at")?,
                ended: row.get("ended")?,
                current: row.get("current")?,
                previous: row.get("previous")?,
                family_key: row.get("family_key")?,
                package: row.get("package")?,
                reason: row.get("reason")?,
                generations,
            };
            Ok((found, row.get("anchor_generation")?, row.get("anchor_low")?, row.get("rotated_at")?))
        })
        .optional()?;
    let Some((mut found, generation, low, rotated_at)) = found else { return Ok(None) };
    found.generations.anchor = match (generation, low, rotated_at) {
        (None, _, _) => None,
        (Some(generation), Some(low), Some(rotated_at)) => Some(Anchor { generation, low, rotated_at }),
        _ => return Err(WriteError::Storage("the open anchor of a session is not complete".into())),
    };
    Ok(Some(found))
}

/// A new pair of a rotation or a reissue.
struct Minted {
    pair: GracePair,
    hash: [u8; 32],
    /// The pair, sealed for the grace time; none with no grace time.
    sealed: Option<Vec<u8>>,
}

impl Auth {
    /// Ends the sessions of `which` in the transaction `tx` with `reason`, and returns them. Only this function sets
    /// `ended_at`. The caller calls [`Auth::after_end`] after the commit.
    ///
    /// An ended session stays in the ended-session set until each access token that it got has expired
    /// (`tokens_until`), and at least the longest token life after the end. Both are times of the clock, and a token
    /// is checked against the same clock, so a clock that goes back keeps the entry longer, never shorter (the ruling
    /// after Task 9, and review 9 item 4).
    pub(crate) fn ended_in(&self, tx: &Transaction<'_>, which: Which<'_>, reason: &str, now: i64) -> rusqlite::Result<Ended> {
        // An end of each session of a user also ends the user's pending steps (spec 19.1, 29a), whoever calls it.
        if let Which::AllOf(user) = which {
            tx.execute("DELETE FROM _pending WHERE user = ?1", [user.as_str()])?;
        }
        let live = select_live(tx, which)?;
        let mut ended = Vec::with_capacity(live.len());
        for (id, user, tokens_until) in live {
            if !self.end_one_in(tx, &id, &user, reason, now)? {
                continue;
            }
            ended.push(EndedSession { forget_after: self.forget_after(now, tokens_until), id: id.clone(), user });
            // The end of a session ends each impersonation session that it started, for each reason (spec 21, 29a).
            for (started, target, until) in select_live(tx, Which::StartedBy(&id))? {
                if self.end_one_in(tx, &started, &target, reason, now)? {
                    ended.push(EndedSession { forget_after: self.forget_after(now, until), id: started, user: target });
                }
            }
        }
        Ok(ended)
    }

    /// Ends the session `id` of `user` in `tx`, when it did not end yet; for an impersonation session it writes the
    /// event `impersonation.stop` with the actor, the target and the reason (spec 21, 23). True when it ended now.
    fn end_one_in(&self, tx: &Transaction<'_>, id: &str, user: &str, reason: &str, now: i64) -> rusqlite::Result<bool> {
        let changed = tx.execute(
            "UPDATE _sessions SET ended_at = ?1, ended_reason = ?2, grace_pair = NULL, family_key = NULL \
             WHERE id = ?3 AND ended_at IS NULL",
            params![now, reason, id],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        // A push device ends with the session that registered it: a lost phone gets no more pushes.
        tx.execute("DELETE FROM _push_devices WHERE session = ?1", [id])?;
        // An ended session refuses every token, so its dead generations need no rows (G114 spec 4.3).
        tx.execute("DELETE FROM _session_dead_pairs WHERE session = ?1", [id])?;
        // The step-up grants of the session end with it, at the same time (plan G16 PR 2, ruling 9).
        crate::operator_grants::end_session_grants_in(tx, id, reason, now)?;
        let actor: Option<(Option<String>, Option<String>)> = tx
            .query_row("SELECT actor, actor_session FROM _sessions WHERE id = ?1 AND kind = 'impersonation'", [id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        if let Some((Some(actor), actor_session)) = actor {
            let by = Actor::User {
                id: UserId::from(actor.clone()),
                session: actor_session.unwrap_or_default(),
                superuser: false,
                role: String::new(),
                api_token: false,
            };
            let source = Source::default();
            let fields = EventFields {
                at: now,
                user: Some(user),
                actor: Some(&by),
                session: Some(id),
                api_token: None,
                source: &source,
                detail: json!({"actor": actor, "target": user, "reason": reason}),
            };
            crate::events::record(tx, "impersonation.stop", fields)
                .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(std::io::Error::other(error.message))))?;
        }
        Ok(true)
    }

    /// After the commit of an end: the ids go into the ended-session set, then to the sockets (spec 9.4).
    pub(crate) fn after_end(&self, ended: Ended) {
        if ended.is_empty() {
            return;
        }
        let ids: Vec<String> = ended.iter().map(|session| session.id.clone()).collect();
        self.ended.add(ended.into_iter().map(|session| (session.id, session.forget_after)), self.timer.now_ms());
        {
            let mut map = self.generation_map();
            for id in &ids {
                map.forget(id);
            }
        }
        self.pending_confirmations.lock().unwrap_or_else(PoisonError::into_inner).retain(|(id, _)| !ids.contains(id));
        self.sockets.end_sessions(&ids);
        #[cfg(feature = "test-support")]
        self.session_ends.send_modify(|count| *count += 1);
    }

    /// Ends the sessions of `which` with `reason` (spec 9.4), and writes the event of `note` in the same transaction:
    /// the commit, the ended-session set, then the sockets. Returns how many sessions ended now.
    ///
    /// # Errors
    ///
    /// `storage` on a database error; nothing ended then.
    pub fn end_sessions(&self, which: Which<'_>, reason: &str, actor: &Actor, note: Option<Note>) -> AuthResult<usize> {
        self.end_sessions_revoking(which, reason, actor, note, None)
    }

    /// [`Auth::end_sessions`], and with `revoke_mail_of` each open mail token of that user goes in the same transaction
    /// (spec 15.3).
    fn end_sessions_revoking(
        &self,
        which: Which<'_>,
        reason: &str,
        actor: &Actor,
        note: Option<Note>,
        revoke_mail_of: Option<String>,
    ) -> AuthResult<usize> {
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        let which = owned_which(which);
        let (reason, actor) = (reason.to_string(), actor.clone());
        let (_, ended) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let ended = auth.ended_in(tx, which.borrow(), &reason, now)?;
                if let Some(user) = revoke_mail_of.filter(|_| !ended.is_empty()) {
                    crate::mail_tokens::revoke_all(tx, &user)?;
                }
                if let Some(note) = note {
                    write_note(tx, note, &ended, &actor, now)?;
                }
                Ok(ended)
            })
            .map_err(storage)?;
        let count = ended.len();
        self.after_end(ended);
        Ok(count)
    }

    /// `user_disabled` when `user` is disabled (review 15, item 1). Each bearer route of `/api/auth` calls it after
    /// [`Auth::bearer`]: a disable by another path ends the sessions just after its commit, and this read covers the
    /// time before that end, and an end that failed and waits for its next try. The bearer check itself reads no row
    /// (spec 9.4).
    ///
    /// # Errors
    ///
    /// `user_disabled`, `storage`.
    pub fn refuse_disabled(&self, user: &UserId) -> AuthResult<()> {
        let id = user.to_string();
        let disabled: Option<bool> = self
            .db
            .auth_read(move |conn| conn.query_row("SELECT disabled FROM users WHERE id = ?1", [id], |row| row.get(0)).optional())
            .map_err(storage)?;
        if disabled == Some(true) {
            return Err(user_disabled());
        }
        Ok(())
    }

    /// True when the session is in the ended-session set (no database read).
    #[must_use]
    pub fn is_ended(&self, session: &str) -> bool {
        self.ended.contains(session)
    }

    /// The caller of a bearer token: an access token of this server whose session is not in the ended-session set.
    /// No database row is read (spec 9.4), but for one load of the signing keys when the token names a `kid` that the
    /// server does not hold (spec 10; on a blocking thread), and the actor's row of an impersonation session (spec 21:
    /// a disabled actor or one who is no superuser ends it at once). The kind of the caller is the `knd` claim. The use
    /// counts for `last_used_at`, which the timer of 5 minutes writes (spec 8, D8).
    ///
    /// # Errors
    ///
    /// `invalid_token` with no token or one that does not verify, `token_expired`, `session_ended`, `storage`.
    pub async fn bearer(&self, token: Option<&str>) -> AuthResult<Caller> {
        let token = token.ok_or_else(|| AuthError::new("invalid_token", 401, "the route needs Authorization: Bearer <access token>"))?;
        // A text with the API token prefix is an API token (spec 22): its row is read, on a blocking thread.
        if crate::api_tokens::parse(&self.settings.api_token_prefix, token).is_some() {
            let text = Zeroizing::new(token.to_string());
            let found = self.blocking(move |auth| auth.api_token_check(&text).map_err(|error| refusal(&error))).await?;
            let Binding::ApiToken(id) = found.binding else { return Err(AuthError::storage("an API token is bound to its id")) };
            return Ok(Caller { user: found.user.id, session: id, kind: SessionKind::ApiToken, scopes: found.scopes });
        }
        let now = self.timer.now_ms();
        let verify = || verify_access(&self.keys, token, &self.issuer, &self.audience, self.longest_life_s(), now);
        let claims = match verify() {
            Err(AuthRefusal::InvalidToken) if self.reload_for_kid(token, now).await => verify(),
            other => other,
        }
        .map_err(|error| refusal(&error))?;
        if self.is_ended(&claims.sid) {
            return Err(refusal(&AuthRefusal::SessionEnded));
        }
        self.check_generation(&claims.sid, claims.generation, None).map_err(|error| refusal(&error))?;
        // The kind of a session never changes, so the token carries it and no row of the session is read (spec 7.1, 9.4).
        // An unknown kind is refused (fail closed); `verify_access` refuses it first.
        let kind = SessionKind::parse(&claims.knd).ok_or_else(|| refusal(&AuthRefusal::InvalidToken))?;
        if kind == SessionKind::Impersonation {
            let session = claims.sid.clone();
            let may = self
                .blocking(move |auth| auth.db.auth_read(move |conn| crate::impersonation::actor_may_act(conn, &session)).map_err(storage))
                .await?;
            if !may {
                return Err(refusal(&AuthRefusal::SessionEnded));
            }
        }
        self.note_use(&claims.sid, now);
        Ok(Caller { user: UserId::from(claims.sub), session: claims.sid, kind, scopes: None })
    }

    /// The kind of the session of the access token `token` when it verifies (spec 7.1; one load of the keys for an
    /// unknown `kid`), else `None`. No row is read, and the use does not count: the guard of each route reads it to
    /// refuse an impersonation session on a route that `ROUTES` does not open to it (spec 21). The route checks the
    /// token again.
    pub(crate) async fn bearer_kind(&self, token: &str) -> Option<SessionKind> {
        let now = self.timer.now_ms();
        let verify = || verify_access(&self.keys, token, &self.issuer, &self.audience, self.longest_life_s(), now);
        let claims = match verify() {
            Err(AuthRefusal::InvalidToken) if self.reload_for_kid(token, now).await => verify(),
            other => other,
        }
        .ok()?;
        SessionKind::parse(&claims.knd)
    }

    /// Loads the signing keys again, on a blocking thread, when `token` names a `kid` that this server does not hold:
    /// at most one time in [`KID_RELOAD_MS`] for a `kid`, and at most one time in [`ANY_KID_RELOAD_MS`] in all (review
    /// 10, item 8), by the clock. A clock that went back starts the waits again. Returns true when the keys now hold
    /// the `kid`.
    async fn reload_for_kid(&self, token: &str, now: i64) -> bool {
        let Some(kid) = self.kid_to_load(token, now) else { return false };
        let loaded = self.blocking(move |auth| Ok(auth.load_kid(&kid))).await;
        loaded.unwrap_or(false)
    }

    /// The `kid` of `token` when this server does not hold it and the limits of [`Auth::reload_for_kid`] let a load of
    /// the keys run now.
    pub(crate) fn kid_to_load(&self, token: &str, now: i64) -> Option<String> {
        let kid = kid_of(token)?;
        let admitted =
            self.keys.public_key(&kid).is_none() && self.kid_reload.lock().unwrap_or_else(PoisonError::into_inner).admit(&kid, now);
        admitted.then_some(kid)
    }

    /// Loads the signing keys again (on the caller's thread, which may block), and says whether they now hold `kid`.
    pub(crate) fn load_kid(&self, kid: &str) -> bool {
        match self.reload_keys() {
            Ok(()) => self.keys.public_key(kid).is_some(),
            Err(error) => {
                tracing::warn!(code = error.code, "the signing keys did not load again for an unknown kid");
                false
            }
        }
    }

    /// A signed access token for `user` and `session` of `kind`, and its expiry in milliseconds. Only the test support
    /// uses it: each session of the service caps its token at the session's end ([`Auth::access_token_until`]).
    #[cfg(feature = "test-support")]
    pub(crate) fn access_token_of(&self, user: &str, session: &str, kind: SessionKind, generation: i64, now: i64) -> (String, i64) {
        let end = now.saturating_add(i64::from(self.settings.access_token_seconds) * 1000);
        self.access_token_until(user, session, kind, generation, now, end)
    }

    /// As `Auth::access_token_of` (a test-support helper), but the token never outlives `session_end`, the absolute end of its session (a
    /// package session with a short ttl), so its `expiresAt` is true.
    pub(crate) fn access_token_within(
        &self,
        user: &str,
        session: &str,
        kind: SessionKind,
        generation: i64,
        now: i64,
        session_end: i64,
    ) -> (String, i64) {
        let end = now.saturating_add(i64::from(self.settings.access_token_seconds) * 1000).min(session_end);
        self.access_token_until(user, session, kind, generation, now, end)
    }

    /// A signed access token for `user` and `session` of `kind` and of the pair `generation` that expires at `end`
    /// (milliseconds; cut to whole seconds from the second of `now`), and that expiry in milliseconds.
    pub(crate) fn access_token_until(
        &self,
        user: &str,
        session: &str,
        kind: SessionKind,
        generation: i64,
        now: i64,
        end: i64,
    ) -> (String, i64) {
        let iat = now.div_euclid(1000);
        let exp = iat.saturating_add(end.saturating_sub(now).div_euclid(1000));
        let claims = AccessClaims {
            iss: self.issuer.clone(),
            aud: self.audience.clone(),
            sub: user.to_string(),
            sid: session.to_string(),
            generation,
            knd: kind.as_str().to_string(),
            iat,
            exp,
        };
        (sign_access(&self.keys, &claims), exp.saturating_mul(1000))
    }

    /// Starts a session (spec 8): a new row of `_sessions` with the hash of a new refresh token, the event `sign_in`,
    /// and the session answer. Only the grants of decision P12 reach it.
    ///
    /// # Errors
    ///
    /// `invalid_credentials` when the user is gone; `user_disabled`; `storage`.
    pub(crate) fn start_session(&self, grant: Grant, new: NewSession<'_>) -> AuthResult<SessionAnswer> {
        let prepared = self.prepare_session(grant, new)?;
        let (_, (started, prepared)) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let started = prepared.insert(tx)?;
                Ok((started, prepared))
            })
            .map_err(storage)?;
        prepared.finish(started)
    }

    /// The id, the tokens and the row of a new session of `grant` (decision P12), for [`Prepared::insert`] in a
    /// transaction of the caller. Each session of a sign-in comes here first, so a browser that cannot keep the refresh
    /// cookie gets none on any route ([`Auth::secure_transport`]); an impersonation session has no refresh token.
    ///
    /// # Errors
    ///
    /// `insecure_transport`; `storage` when the operating system gives no random bytes, or the service stopped.
    pub(crate) fn prepare_session(&self, grant: Grant, new: NewSession<'_>) -> AuthResult<Prepared> {
        // A package start checks the transport last, in its write (ruling R13 of the package-sessions design).
        if !matches!(grant, Grant::Impersonation | Grant::PackageStart(_)) {
            self.secure_transport(new.request)?;
        }
        let package = package_of(grant, &new)?;
        let now = self.timer.now_ms();
        let id = BASE64URL_NOPAD.encode(&random::bytes::<16>()?);
        let family = Zeroizing::new(random::bytes::<FAMILY_KEY_BYTES>()?);
        let (refresh, hash) = new_refresh(family.as_slice(), &id, 0)?;
        let impersonation = grant == Grant::Impersonation;
        let (access_token, expires_at, max) = if impersonation {
            // One access token that lives to the session's end: `auth.impersonation.minutes` (spec 7, 21).
            let end = now.saturating_add(i64::from(self.settings.impersonation_minutes) * 60 * 1000);
            let (token, exp) = self.access_token_until(new.user.as_str(), &id, new.kind, 0, now, end);
            (token, exp, exp)
        } else {
            let max_ms = package_sessions::max_session_ms(&self.settings);
            // The ttl of a package start (R14): the smaller of now + ttl and the absolute limit.
            let life = match (grant, new.package.and_then(|start| start.ttl_ms)) {
                (Grant::PackageStart(_), Some(ttl)) => {
                    package_sessions::check_ttl(&self.settings, ttl)?;
                    ttl.min(max_ms)
                }
                _ => max_ms,
            };
            let end = now.saturating_add(life);
            let (token, exp) = self.access_token_within(new.user.as_str(), &id, new.kind, 0, now, end);
            (token, exp, end)
        };
        // The method of a package session is its proof (decision D1), whatever the caller gave.
        let method = match grant {
            Grant::PackageStart(proof) => proof.as_str(),
            _ => new.method,
        };
        Ok(Prepared {
            service: self.arc()?,
            detail: grant.detail(&new, package.as_ref(), &id),
            event: grant.event(),
            impersonation,
            user: new.user.to_string(),
            kind: new.kind,
            method: method.to_string(),
            mfa: new.mfa,
            now,
            proved_at: if matches!(grant, Grant::PackageStart(_)) { 0 } else { now },
            package,
            family,
            refresh,
            hash,
            access_token,
            expires_at,
            max,
            source: source_of(new.request),
            actor: new.actor.cloned(),
            id,
        })
    }

    /// R3: a new access token for the session of `refresh_token` (spec 8, and the G114 design).
    ///
    /// The current token rotates: it becomes the anchor, and the new pair is a candidate, kept sealed for the grace
    /// time. Until a candidate is used, the anchor gets the latest candidate again inside its window, up to the replay
    /// limit of its `channel` ([`Channel::grace_replays`]), and after that a new candidate (a reissue, at most 3, inside
    /// the cap). The first candidate that is used wins: the others are dead, and it rotates. A late copy of the anchor
    /// inside the late window is refused with `refresh_superseded`, and the session lives. Each other token whose
    /// secret verifies against the session's family key is reuse: the session ends, with the event `session.reuse` and
    /// its cause. A token that does not verify changes nothing. A session past its idle or absolute limit ends with the
    /// event `session.expired`; a session of a disabled or deleted user ends.
    ///
    /// # Errors
    ///
    /// `invalid_refresh`, `refresh_superseded`, `user_disabled`, `storage`.
    pub fn refresh(&self, refresh_token: &str, channel: Channel, request: &Request<'_>) -> Result<SessionAnswer, RefreshRefused> {
        if !refresh_token.starts_with(REFRESH_PREFIX) || refresh_token.len() > REFRESH_TOKEN_BYTES {
            return Err(invalid_refresh().into());
        }
        let auth = self.arc()?;
        let hash = random::sha256(refresh_token);
        // The text names the session, the generation and its secret; a token of another form is unknown.
        let Some((session, presented, secret)) = named_in(refresh_token) else { return Err(invalid_refresh().into()) };
        let (id, secret) = (session.to_string(), Zeroizing::new(secret.to_string()));
        let now = self.timer.now_ms();
        let source = source_of(request);
        let day_ms: i64 = 24 * 60 * 60 * 1000;
        let idle_ms = i64::from(self.settings.session_idle_days) * day_ms;
        let grace_ms = i64::from(self.settings.refresh_grace_seconds) * 1000;
        let windows = Windows { grace_ms, previous_max_ms: i64::from(self.settings.refresh_previous_max_seconds) * 1000 };
        // What the transaction changed of the generations, for after its commit.
        let changes = Arc::new(Mutex::new(Vec::new()));
        let changed = changes.clone();
        let (_, outcome) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<Refreshed, WriteError> {
                let refused = |error: AuthError| Ok(Refreshed::Refused { refused: error.into(), ended: Vec::new() });
                let sealing = |error: AuthError| WriteError::Storage(error.message);
                // Read on the writer, where a master key rotation swaps it (spec 10).
                let master = auth.master();
                // A grace pair past its time is no longer kept (review 9, item 2).
                tx.execute("UPDATE _sessions SET grace_pair = NULL WHERE grace_pair IS NOT NULL AND prev_until <= ?1", [now])?;
                let note = |change| changed.lock().unwrap_or_else(PoisonError::into_inner).push(change);
                // A pending confirmation counts at once (G114 R4), before the row is read.
                for k in auth.pending_confirmations_of(&id) {
                    if let Some(confirmed) = auth.confirm_candidate_in(tx, &id, k, now, &source)? {
                        note(confirmed.change);
                        if !confirmed.ended.is_empty() {
                            return Ok(Refreshed::Refused { refused: invalid_refresh().into(), ended: confirmed.ended });
                        }
                    }
                }
                let Some(row) = refresh_row(tx, &id, &hash)? else { return refused(invalid_refresh()) };
                let RefreshRow {
                    user: user_id,
                    kind,
                    mfa,
                    proved_at,
                    last_used_at,
                    expires_at: session_end,
                    ended,
                    current,
                    previous,
                    family_key,
                    package,
                    reason,
                    generations: mut state,
                } = row;
                // R18, before any check of the secret: an ended row has no family key.
                if ended {
                    let refused = RefreshRefused { keep_cookie: true, ..invalid_refresh().into() };
                    return Ok(Refreshed::Refused { refused, ended: Vec::new() });
                }
                // The secret of each generation comes from the session's family key, so a token of any generation is
                // verified exactly (the ruling after Task 11). A master key rotation seals the family key again (the
                // ruling after Task 12); only an end of the session and the delete trigger of its user erase it, with
                // the hashes, so no token of a session without its family key verifies. A token that does not verify
                // is unknown, with no other effect: the session id and the generation are public, the secret is not.
                let Some(family_key) = family_key else { return refused(invalid_refresh()) };
                let family = master.wrap_key(WrapLabel::RefreshFamily).open(SESSIONS, id.as_bytes(), &family_key).map_err(sealing)?;
                let verified = current || previous || {
                    let expected = generation_secret(&family, presented).map_err(sealing)?;
                    bool::from(expected.as_bytes().ct_eq(secret.as_bytes()))
                };
                if !verified {
                    return refused(invalid_refresh());
                }
                let end = |reason: &str, event: Option<(&str, Value)>, error: AuthError| -> Result<Refreshed, WriteError> {
                    let ended = auth.ended_in(tx, Which::One(&id), reason, now)?;
                    if let Some((event, detail)) = event {
                        let fields = EventFields {
                            at: now,
                            user: Some(&user_id),
                            actor: None,
                            session: Some(&id),
                            api_token: None,
                            source: &source,
                            detail,
                        };
                        record_in(tx, event, fields)?;
                    }
                    Ok(Refreshed::Refused { refused: error.into(), ended })
                };
                // A verified token of a row whose kind is unknown, or the kind of an API token (whose row is not in
                // `_sessions`), ends the row (fail closed): it is never a session of kind `user`.
                let kind = match SessionKind::parse(&kind) {
                    Some(kind @ (SessionKind::User | SessionKind::Impersonation | SessionKind::Package)) => kind,
                    Some(SessionKind::ApiToken) | None => return end("unknown_kind", None, invalid_refresh()),
                };
                let step = generations::step(tx, &id, &mut state, presented, channel, now, windows)?;
                if let Step::Reuse(cause) = step {
                    let detail = json!({"session": id, "cause": cause});
                    return end("reuse", Some(("session.reuse", detail)), invalid_refresh());
                }
                // A use of an access token that the timer did not write yet counts too.
                let last_used_at = last_used_at.max(auth.pending_use_of(&id).unwrap_or(i64::MIN));
                if now.saturating_sub(last_used_at) >= idle_ms {
                    return end("idle", Some(("session.expired", json!({"reason": "idle"}))), invalid_refresh());
                }
                if now >= session_end {
                    return end("absolute", Some(("session.expired", json!({"reason": "absolute"}))), invalid_refresh());
                }
                let Some((user, disabled)) = user_row(tx, &user_id)? else { return end("deleted", None, invalid_refresh()) };
                if disabled {
                    return end("disabled", None, user_disabled());
                }
                let session = SessionView { id: id.clone(), kind: kind.as_str(), mfa, proved_at, package, reason };
                let wrap = master.wrap_key(WrapLabel::RefreshGrace);
                let answer = |pair: &GracePair, user: UserView, session: SessionView| {
                    Ok(Refreshed::Live(Box::new(SessionAnswer {
                        access_token: pair.access_token.clone(),
                        expires_at: pair.expires_at,
                        refresh_token: Some(pair.refresh_token.clone()),
                        user_tag: user.tag.clone(),
                        user,
                        session,
                    })))
                };
                // Each mint is above each earlier one (G114 R7a).
                let next = state.high.saturating_add(1);
                let mint = |user: &str| -> Result<Minted, WriteError> {
                    let (token, hash) = new_refresh(&family, &id, next).map_err(sealing)?;
                    let (access_token, expires_at) = auth.access_token_within(user, &id, kind, next, now, session_end);
                    let pair = GracePair { refresh_token: token.to_string(), access_token, expires_at };
                    let sealed = if grace_ms > 0 {
                        let text = Zeroizing::new(
                            serde_json::to_vec(&pair).map_err(|_| WriteError::Storage("a grace pair does not serialize".into()))?,
                        );
                        Some(wrap.seal(SESSIONS, id.as_bytes(), &text).map_err(sealing)?)
                    } else {
                        None
                    };
                    Ok(Minted { pair, hash, sealed })
                };
                let event = |name: &str, detail: Value| {
                    let fields = EventFields {
                        at: now,
                        user: Some(&user_id),
                        actor: None,
                        session: Some(&id),
                        api_token: None,
                        source: &source,
                        detail,
                    };
                    record_in(tx, name, fields)
                };
                match step {
                    // Ended above.
                    Step::Reuse(_) => Err(WriteError::Storage("a reused refresh token got past its end".into())),
                    Step::Replay(sealed) => {
                        let opened = wrap.open(SESSIONS, id.as_bytes(), &sealed).map_err(sealing)?;
                        let pair: GracePair = ferrobase_json::from_slice(&opened)
                            .map_err(|_| WriteError::Storage("a stored grace pair does not parse".into()))?;
                        tx.execute(
                            "UPDATE _sessions SET grace_replays = grace_replays + 1, last_used_at = max(last_used_at, ?1) WHERE id = ?2",
                            params![now, id],
                        )?;
                        answer(&pair, user, session)
                    }
                    Step::Superseded { slot } => {
                        let seen = state.late.get(slot).map_or(0, |late| late.seen);
                        let sql = if slot == 0 {
                            "UPDATE _sessions SET late1_seen = late1_seen + 1 WHERE id = ?1"
                        } else {
                            "UPDATE _sessions SET late2_seen = late2_seen + 1 WHERE id = ?1"
                        };
                        tx.execute(sql, [&id])?;
                        // One event for each late window; the later copies count in the throttle instead (M3).
                        if seen == 0 {
                            event("session.late_refresh", json!({"session": id, "generation": presented}))?;
                        }
                        let refused = RefreshRefused { error: refresh_superseded(), keep_cookie: false, counts: seen > 0 };
                        Ok(Refreshed::Refused { refused, ended: Vec::new() })
                    }
                    Step::Reissue(cause) => {
                        let minted = mint(&user.id)?;
                        // `rotated_at` and `anchor_low` stay; `last_used_at` and `tokens_until` never go back.
                        tx.execute(
                            "UPDATE _sessions SET prev_until = ?1, refresh_hash = ?2, grace_pair = ?3, grace_replays = 0, \
                             reissues = reissues + 1, generation = ?7, high_generation = ?7, last_used_at = max(last_used_at, ?4), \
                             tokens_until = max(tokens_until, ?5) WHERE id = ?6",
                            params![
                                now.saturating_add(grace_ms),
                                minted.hash.as_slice(),
                                minted.sealed,
                                now,
                                minted.pair.expires_at,
                                id,
                                next
                            ],
                        )?;
                        let reissues = state.reissues.saturating_add(1);
                        event("session.reissue", json!({"session": id, "generation": next, "reissues": reissues, "cause": cause}))?;
                        let low = state.anchor.as_ref().map(|anchor| anchor.low);
                        note(Change { session: id.clone(), high: next, low, dead: Vec::new(), until: now });
                        answer(&minted.pair, user, session)
                    }
                    Step::Rotate | Step::ConfirmAndRotate => {
                        if matches!(step, Step::ConfirmAndRotate) {
                            let Some(confirmed) = auth.confirm_candidate_in(tx, &id, presented, now, &source)? else {
                                return Err(WriteError::Storage("a candidate of the session was not confirmed".into()));
                            };
                            note(confirmed.change);
                            if !confirmed.ended.is_empty() {
                                return Ok(Refreshed::Refused { refused: invalid_refresh().into(), ended: confirmed.ended });
                            }
                        }
                        let minted = mint(&user.id)?;
                        // The current token becomes the anchor. The late slots stay (G114 M1). `last_used_at` and
                        // `tokens_until` never go back, also when the clock does.
                        tx.execute(
                            "UPDATE _sessions SET prev_hash = refresh_hash, anchor_generation = generation, anchor_low = ?7, \
                             rotated_at = ?4, prev_until = ?1, refresh_hash = ?2, grace_pair = ?3, grace_replays = 0, reissues = 0, \
                             generation = ?7, high_generation = ?7, last_used_at = max(last_used_at, ?4), \
                             tokens_until = max(tokens_until, ?5) WHERE id = ?6",
                            params![
                                now.saturating_add(grace_ms),
                                minted.hash.as_slice(),
                                minted.sealed,
                                now,
                                minted.pair.expires_at,
                                id,
                                next
                            ],
                        )?;
                        note(Change { session: id.clone(), high: next, low: Some(next), dead: Vec::new(), until: now });
                        answer(&minted.pair, user, session)
                    }
                }
            })
            .map_err(storage)?;
        let changes = std::mem::take(&mut *changes.lock().unwrap_or_else(PoisonError::into_inner));
        for change in changes {
            self.after_change(change);
        }
        match outcome {
            Refreshed::Refused { refused, ended } => {
                self.after_end(ended);
                Err(refused)
            }
            Refreshed::Live(answer) => Ok(*answer),
        }
    }

    /// R4 with a refresh token: ends its session and each session that it started, as the session's own user, and
    /// returns true. Each token whose secret verifies against the session's family key ends it, also an anchor, a
    /// candidate or a dead one (G114, fail closed). An unknown token, or one of an ended session, does nothing and
    /// returns false.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn sign_out_refresh(&self, refresh_token: &str, request: &Request<'_>) -> AuthResult<bool> {
        if !refresh_token.starts_with(REFRESH_PREFIX) || refresh_token.len() > REFRESH_TOKEN_BYTES {
            return Ok(false);
        }
        let Some((session, presented, secret)) = named_in(refresh_token) else { return Ok(false) };
        let (session, secret) = (session.to_string(), Zeroizing::new(secret.to_string()));
        // On a reader: the route has no authentication, so a made-up token must take no write.
        let id = session.clone();
        let family_key: Option<Vec<u8>> =
            self.db.auth_read(move |conn| conn.query_row(LIVE_FAMILY_KEY, [id], |row| row.get(0)).optional()).map_err(storage)?.flatten();
        let Some(family_key) = family_key else { return Ok(false) };
        let family = match self.master().wrap_key(WrapLabel::RefreshFamily).open(SESSIONS, session.as_bytes(), &family_key) {
            Ok(family) => family,
            // A master key rotation runs: the writer is where it swaps the key that opens the family key (spec 10).
            Err(_) => match self.family_on_writer(&session)? {
                Some(family) => family,
                None => return Ok(false),
            },
        };
        let expected = generation_secret(&family, presented)?;
        if !bool::from(expected.as_bytes().ct_eq(secret.as_bytes())) {
            return Ok(false);
        }
        let actor = self.actor_of(&session)?.unwrap_or(Actor::System);
        self.sign_out_session(&session, &actor, request)?;
        Ok(true)
    }

    /// The family key of the live session `session`, read and opened on the writer.
    fn family_on_writer(&self, session: &str) -> AuthResult<Option<Zeroizing<Vec<u8>>>> {
        let (auth, id) = (self.arc()?, session.to_string());
        let (_, family) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let family_key: Option<Option<Vec<u8>>> = tx.query_row(LIVE_FAMILY_KEY, [&id], |row| row.get(0)).optional()?;
                let Some(family_key) = family_key.flatten() else { return Ok(None) };
                let sealing = |error: AuthError| WriteError::Storage(error.message);
                auth.master().wrap_key(WrapLabel::RefreshFamily).open(SESSIONS, id.as_bytes(), &family_key).map(Some).map_err(sealing)
            })
            .map_err(storage)?;
        Ok(family)
    }

    /// R4 and R10 for a session: it ends, with the event `sign_out`, and each impersonation session that it started
    /// ends (spec 29a).
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn sign_out_session(&self, session: &str, actor: &Actor, request: &Request<'_>) -> AuthResult<usize> {
        self.sign_out_session_revoking(session, actor, request, None)
    }

    /// [`Auth::sign_out_session`]; with `revoke_mail_of`, each open mail token of that user goes in the transaction of
    /// the end (R10: an end of a session by its owner, review 23 item 1).
    pub(crate) fn sign_out_session_revoking(
        &self,
        session: &str,
        actor: &Actor,
        request: &Request<'_>,
        revoke_mail_of: Option<String>,
    ) -> AuthResult<usize> {
        let note = Note {
            event: "sign_out",
            user: None,
            session: Some(session.to_string()),
            source: source_of(request),
            detail: json!({}),
            always: false,
        };
        let ended = self.end_sessions_revoking(Which::One(session), "sign_out", actor, Some(note), revoke_mail_of)?;
        self.end_sessions(Which::StartedBy(session), "sign_out", actor, None)?;
        Ok(ended)
    }

    /// The actor of a request of `session`, read from the session row and its user (decision P5): the user's
    /// superuser flag and role. `None` when no such session exists.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn actor_of(&self, session: &str) -> AuthResult<Option<Actor>> {
        let session = session.to_string();
        self.db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT s.user, coalesce(u.superuser, 0), coalesce(u.role, '') FROM _sessions s LEFT JOIN users u ON u.id = s.user \
                     WHERE s.id = ?1",
                    [&session],
                    |row| {
                        Ok(Actor::User {
                            id: UserId::from(row.get::<_, String>(0)?),
                            session: session.clone(),
                            superuser: row.get(1)?,
                            role: row.get(2)?,
                            api_token: false,
                        })
                    },
                )
                .optional()
            })
            .map_err(storage)
    }

    /// The user who causes the writes of an admin route (R40 to R47): the signed-in user of `actor`, with the session
    /// values of `caller` (its kind, and `mfa` of its session row), as the socket gives them. The `after` hooks of these
    /// writes see this user, and their audit rows name it. Only `Actor::User` gives a user: `None` for each other actor.
    /// The value comes from the session of the route, never from the body of the request, and it changes no authority.
    ///
    /// # Errors
    ///
    /// `session_ended` when the session row is gone, `storage`.
    pub(crate) fn admin_writer(&self, caller: &Caller, actor: &Actor) -> AuthResult<Option<ferrobase_data::User>> {
        let Actor::User { id, role, .. } = actor else { return Ok(None) };
        // Only a session of the kind `user` has `mfa` (spec 22a); an API token and impersonation never do.
        let mfa = if caller.kind == SessionKind::User {
            let (session, user) = (caller.session.clone(), id.to_string());
            self.db
                .auth_read(move |conn| {
                    conn.query_row("SELECT mfa_at IS NOT NULL FROM _sessions WHERE id = ?1 AND user = ?2", params![session, user], |row| {
                        row.get::<_, bool>(0)
                    })
                    .optional()
                })
                .map_err(storage)?
                .ok_or_else(|| AuthError::new("session_ended", 401, "the session ended"))?
        } else {
            false
        };
        // A package session never reaches an admin route, so the writer has no package and no reason.
        Ok(Some(ferrobase_sync::auth::session_user(id.clone(), role.clone(), caller.kind, mfa, None, None)))
    }

    /// R2: a sign-in with a name and a password (spec 12.1, 13, 14). The order: a browser on a plain HTTP origin that
    /// is not local is refused; class A is checked by address and by name; the call takes its place in the hash queue
    /// (by name and by address); one hash runs in each case (the dummy hash for an unknown name or a user with no
    /// password); a failure counts in class A, and is an event for a known user and a log line for an unknown name; a
    /// right password of a disabled user is `user_disabled`; else the account counter clears, a stored text with old
    /// parameters is hashed again, and the session starts.
    ///
    /// # Errors
    ///
    /// `insecure_transport`, `invalid_request` (a password of more than 256 bytes), `rate_limited`, `busy`,
    /// `invalid_credentials`, `user_disabled`, `storage`.
    pub async fn sign_in_password(&self, name: &str, password: &str, request: &Request<'_>) -> AuthResult<SignedIn> {
        self.secure_transport(request)?;
        if password.len() > crate::password::MAX_PASSWORD_BYTES {
            return Err(AuthError::new("invalid_request", 400, "a password has at most 256 bytes"));
        }
        let SignInLookup { key_text, name_hash, found, name_key, address, address_key } = self.sign_in_lookup(name, request.ip).await?;
        self.throttle.check(LimitClass::A, &address_key)?;
        self.throttle.check(LimitClass::A, &name_key)?;
        if let Some((user, _)) = &found {
            // The wrong second-factor codes of the user, in the database (review 25, item 1): over the limit, R2 answers
            // as class A does, before the hash. A correct password does not clear them.
            let (user, now, limit) = (user.clone(), self.timer.now_ms(), self.second_factor_limit());
            let wait =
                self.blocking(move |auth| auth.db.auth_read(move |conn| Ok(limit.wait_in(conn, &user, now))).map_err(storage)?).await?;
            if let Some(wait) = wait {
                return Err(crate::throttle::limited(wait));
            }
        }
        let ticket = self.hasher.admit(&QueueKeys { name: Some(name_hash), address: Some(address) })?;
        let (user, phc) = match found {
            Some((user, phc)) => (Some(user), phc),
            None => (None, None),
        };
        let verified = self.hasher.verify_with(ticket, password, phc.as_deref()).await?;
        let (Some(user), Verified::Right { rehash }) = (&user, verified) else {
            self.throttle.fail(LimitClass::A, &address_key);
            self.throttle.fail(LimitClass::A, &name_key);
            match user {
                Some(user) => self.failed_first_factor(&user, "password", json!({}), source_of(request)).await,
                None => self.log_unknown_name(&key_text),
            }
            return Err(invalid_credentials());
        };
        let user = user.clone();
        let disabled = self
            .blocking({
                let user = user.clone();
                move |auth| {
                    auth.db
                        .auth_read(move |conn| {
                            conn.query_row("SELECT disabled FROM users WHERE id = ?1", [user], |row| row.get::<_, bool>(0)).optional()
                        })
                        .map_err(storage)
                }
            })
            .await?;
        match disabled {
            None => {
                // The user went between the two reads.
                self.throttle.fail(LimitClass::A, &address_key);
                self.throttle.fail(LimitClass::A, &name_key);
                return Err(invalid_credentials());
            }
            Some(true) => return Err(user_disabled()),
            Some(false) => {}
        }
        self.throttle.clear(LimitClass::A, &name_key);
        if rehash {
            self.rehash(&user, password, QueueKeys { name: Some(name_hash), address: Some(address) }).await;
        }
        let (ip, user_agent, browser) = (request.ip, request.user_agent.to_string(), request.browser);
        let answer = self
            .blocking(move |auth| {
                let request = Request { ip, user_agent: &user_agent, browser };
                mfa::after_first_factor(auth, &UserId::from(user), "password", &request)
            })
            .await?;
        Ok(answer)
    }

    /// The sign-in name rule of R2 and of the Basic verify handle (plan dav-1a, Task 4): the normal form of `name` by
    /// `auth.signInWith` (an email or a username, spec 5.3), its keyed hash (the throttle label), the credential read
    /// (the user and the stored PHC text) and the class A keys of the name and of the client address `ip`. A name that
    /// has no valid form is read as no user.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub(crate) async fn sign_in_lookup(&self, name: &str, ip: std::net::IpAddr) -> AuthResult<SignInLookup> {
        let SignInName { form, key_text, name_hash } = self.sign_in_name(name);
        let by_email = self.settings.sign_in_with == SignInWith::Email;
        let found = match form {
            Some(form) => {
                self.blocking(move |auth| {
                    let column = if by_email {
                        "SELECT user, password FROM _credentials WHERE email = ?1"
                    } else {
                        "SELECT user, password FROM _credentials WHERE username = ?1"
                    };
                    auth.db
                        .auth_read(move |conn| {
                            conn.query_row(column, [form], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)))
                                .optional()
                        })
                        .map_err(storage)
                })
                .await?
            }
            None => None,
        };
        let name_key = if found.is_some() { ThrottleKey::Name(name_hash) } else { ThrottleKey::UnknownName(name_hash) };
        let address = limit_key(ip);
        Ok(SignInLookup { key_text, name_hash, found, name_key, address, address_key: ThrottleKey::Address(address) })
    }

    /// The class A name of `text` as R2, R22 and the Basic verify handle read it (one sign-in name rule): the normal
    /// form for the sign-in mode (an email or a username, spec 5.3), or the plain normal form of a text that is
    /// neither, and its keyed hash with the throttle label, the key of the throttle maps.
    pub(crate) fn sign_in_name(&self, text: &str) -> SignInName {
        let form = match self.settings.sign_in_with {
            SignInWith::Email => names::email(text).ok(),
            SignInWith::Username => names::username(text).ok(),
        };
        let key_text = form.clone().unwrap_or_else(|| names::normal(text));
        let name_hash = self.master().mac_key(MacLabel::Throttle).mac(&[b"name", key_text.as_bytes()]);
        SignInName { form, key_text, name_hash }
    }

    /// The log line of a failed sign-in of a name of no user (spec 23): the keyed hash of `key_text` (the normal form of
    /// [`SignInLookup`]) and no event.
    pub(crate) fn log_unknown_name(&self, key_text: &str) {
        // Its own label: a log line never holds a key of the throttle maps (review 10, item 8).
        let logged = self.master().mac_key(MacLabel::LogName).mac(&[b"name", key_text.as_bytes()]);
        tracing::info!(name = %HEXLOWER.encode(&logged), "a failed sign-in for an unknown name");
    }

    /// The event `sign_in.failed` of a known user (spec 23), at most `auth.throttle.accountFailures` rows in the
    /// window of class A for the user, so that a flood of wrong passwords cannot fill the log. The bound reads the rows,
    /// so a restart or a success that clears the throttle does not lift it. Past the bound, one row
    /// `sign_in.failed_suppressed` of the window counts each further failure in its detail (review 10, item 2), so no
    /// failure goes unrecorded. A failure to write is a log line: the answer does not change.
    pub(crate) async fn failed_first_factor(&self, user: &str, method: &str, detail: Value, source: Source) {
        let (user, method, now, bound) = (user.to_string(), method.to_string(), self.timer.now_ms(), self.failure_bound());
        let written = self
            .blocking(move |auth| {
                auth.db
                    .system_write(Vec::new(), move |tx| bound.record_in(tx, Failed::User(&user), &method, detail, &source, now))
                    .map_err(storage)
            })
            .await;
        if let Err(error) = written {
            tracing::warn!(code = error.code, "the event of a failed sign-in was not written");
        }
    }

    /// The bound of the events of failed sign-ins (`auth.throttle.accountFailures` in the window of class A).
    pub(crate) fn failure_bound(&self) -> FailureBound {
        FailureBound {
            limit: i64::from(self.settings.throttle_account_failures),
            window_ms: i64::from(self.settings.throttle_window_minutes) * 60 * 1000,
        }
    }
}

/// What [`Auth::sign_in_name`] gives.
pub(crate) struct SignInName {
    /// The normal form for the sign-in mode; `None` for a text that is not a valid email or username.
    pub(crate) form: Option<String>,
    /// `form`, or the plain normal form of a text that has no valid form.
    pub(crate) key_text: String,
    /// The keyed hash of `key_text` with the throttle label.
    pub(crate) name_hash: [u8; 32],
}

/// What [`Auth::sign_in_lookup`] gives. It has no `Debug`: it holds the stored PHC text.
pub(crate) struct SignInLookup {
    /// The normal form of the name; a name with no valid form is in the plain normal form of spec 5.3.
    pub(crate) key_text: String,
    /// The keyed hash of `key_text` with the throttle label.
    pub(crate) name_hash: [u8; 32],
    /// The user of the name and its stored PHC text (`None` for a user with no password); `None` for no user.
    pub(crate) found: Option<(String, Option<String>)>,
    /// The class A key of the name: [`ThrottleKey::Name`] for a user, else [`ThrottleKey::UnknownName`].
    pub(crate) name_key: ThrottleKey,
    /// The client address as the limits key it (spec 4, D17).
    pub(crate) address: ipnet::IpNet,
    /// The class A key of the client address.
    pub(crate) address_key: ThrottleKey,
}

/// The bound of the events of failed sign-ins of one user in a window (see [`Auth::failed_first_factor`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FailureBound {
    /// The most rows in a window; past it one row counts the rest.
    pub(crate) limit: i64,
    /// The length of the window, in milliseconds.
    pub(crate) window_ms: i64,
}

/// Whose failure an event of [`FailureBound`] records.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Failed<'a> {
    /// A known user: the row has the user.
    User(&'a str),
    /// The `_otp` row of an address of no user (the ruling after Task 28): the row has no user, and its detail has
    /// `name`, a keyed hash (the log label) of the row's class A name, never the address.
    UnknownName(&'a str),
}

impl FailureBound {
    /// The write of [`Auth::failed_first_factor`] in `tx`, for a caller that writes the event in its own transaction
    /// (R23, review 27, item 1). For [`Failed::UnknownName`] the write is the same, with the bound counted by the
    /// hash of the name, so a wrong R23 code does the same work for each address.
    pub(crate) fn record_in(
        self,
        tx: &rusqlite::Transaction<'_>,
        failed: Failed<'_>,
        method: &str,
        mut detail: Value,
        source: &Source,
        now: i64,
    ) -> Result<(), WriteError> {
        if let Value::Object(map) = &mut detail {
            map.insert("method".into(), Value::from(method));
            if let Failed::UnknownName(name) = failed {
                map.insert("name".into(), Value::from(name));
            }
        }
        let (key, user, count_sql, last_sql) = match failed {
            Failed::User(user) => (
                user,
                Some(user),
                "SELECT count(*) FROM _auth_events WHERE user = ?1 AND event = 'sign_in.failed' AND at > ?2",
                "SELECT id FROM _auth_events WHERE user = ?1 AND event = 'sign_in.failed_suppressed' AND at > ?2 \
                 ORDER BY id DESC LIMIT 1",
            ),
            Failed::UnknownName(name) => (
                name,
                None,
                "SELECT count(*) FROM _auth_events WHERE user IS NULL AND event = 'sign_in.failed' AND at > ?2 \
                 AND detail ->> '$.name' = ?1",
                "SELECT id FROM _auth_events WHERE user IS NULL AND event = 'sign_in.failed_suppressed' AND at > ?2 \
                 AND detail ->> '$.name' = ?1 ORDER BY id DESC LIMIT 1",
            ),
        };
        let FailureBound { limit, window_ms } = self;
        let recent: i64 = tx.query_row(count_sql, params![key, now.saturating_sub(window_ms)], |row| row.get(0))?;
        let mut event = "sign_in.failed";
        if recent >= limit {
            // Past the bound, one row of the window counts each further failure (review 10, item 2).
            let counted: Option<i64> = tx.query_row(last_sql, params![key, now.saturating_sub(window_ms)], |row| row.get(0)).optional()?;
            if let Some(id) = counted {
                tx.execute(
                    "UPDATE _auth_events SET detail = json_set(detail, '$.count', coalesce(detail ->> '$.count', 0) + 1) WHERE id = ?1",
                    [id],
                )?;
                return Ok(());
            }
            if let Value::Object(map) = &mut detail {
                map.insert("count".into(), Value::from(1));
            }
            event = "sign_in.failed_suppressed";
        }
        let fields = EventFields { at: now, user, actor: None, session: None, api_token: None, source, detail };
        record_in(tx, event, fields)
    }
}

impl Auth {
    /// Stores a new hash of `password` with the current parameters (spec 13). A failure is a log line: the sign-in
    /// goes on with the old text.
    async fn rehash(&self, user: &str, password: &str, keys: QueueKeys) {
        let phc = match self.hasher.admit(&keys) {
            Ok(ticket) => self.hasher.hash_with(ticket, password).await,
            Err(error) => Err(error),
        };
        let phc = match phc {
            Ok(phc) => phc,
            Err(error) => {
                tracing::warn!(code = error.code, "the password was not hashed again with the current parameters");
                return;
            }
        };
        let (user, now) = (user.to_string(), self.timer.now_ms());
        let written = self
            .blocking(move |auth| {
                auth.db
                    .system_write(Vec::new(), move |tx| {
                        Ok(tx.execute("UPDATE _credentials SET password = ?1, password_at = ?2 WHERE user = ?3", params![phc, now, user])?)
                    })
                    .map_err(storage)
            })
            .await;
        if let Err(error) = written {
            tracing::warn!(code = error.code, "the new hash of a password was not stored");
        }
    }
}

/// The source of a request, as an event row keeps it: the cut address and at most 256 characters of the user agent.
#[must_use]
pub fn source_of(request: &Request<'_>) -> Source {
    Source { ip: stored(request.ip), user_agent: request.user_agent.chars().take(256).collect() }
}

/// Writes the event of `note` for the sessions that an end ended.
fn write_note(tx: &Transaction<'_>, note: Note, ended: &Ended, actor: &Actor, now: i64) -> Result<(), WriteError> {
    if ended.is_empty() && !note.always {
        return Ok(());
    }
    let user = note.user.map(String::from).or_else(|| ended.first().map(|session| session.user.clone()));
    let session = note.session.or_else(|| ended.first().map(|session| session.id.clone()));
    let fields = EventFields {
        at: now,
        user: user.as_deref(),
        actor: Some(actor),
        session: session.as_deref(),
        api_token: None,
        source: &note.source,
        detail: note.detail,
    };
    record_in(tx, note.event, fields)
}

/// The package and the reason of the new session `new` of `grant`. Only a package start makes a session of the kind
/// `package`, and it always has a package, a reason that passes [`package_sessions::check_reason`], and no second
/// factor (fail closed: any other mix is refused, also where the row's check would refuse it later).
///
/// # Errors
///
/// `invalid_request` (the reason); `storage` (a mix that no caller may give).
fn package_of(grant: Grant, new: &NewSession<'_>) -> AuthResult<Option<(String, String)>> {
    let is_package = new.kind == SessionKind::Package;
    match (grant, new.package) {
        (Grant::PackageStart(_), Some(start)) if is_package && !new.mfa && !start.package.is_empty() => {
            package_sessions::check_reason(start.reason)?;
            Ok(Some((start.package.to_string(), start.reason.to_string())))
        }
        (Grant::PackageStart(_), _) => Err(AuthError::storage("a package start needs the kind package, a package and no second factor")),
        (_, None) if !is_package => Ok(None),
        _ => Err(AuthError::storage("only a package start makes a session of the kind package")),
    }
}

/// [`Which`] with owned values, to move into the writer's closure.
enum OwnedWhich {
    One(String),
    AllOf(UserId),
    AllOfExcept(UserId, String),
    StartedBy(String),
    ImpersonationOn(UserId),
    ImpersonationBy(UserId),
    PackageSessionsOf(String),
    DemoSessionsOf(UserId, String),
}

impl OwnedWhich {
    fn borrow(&self) -> Which<'_> {
        match self {
            OwnedWhich::One(id) => Which::One(id),
            OwnedWhich::AllOf(user) => Which::AllOf(user),
            OwnedWhich::AllOfExcept(user, keep) => Which::AllOfExcept(user, keep),
            OwnedWhich::StartedBy(id) => Which::StartedBy(id),
            OwnedWhich::ImpersonationOn(user) => Which::ImpersonationOn(user),
            OwnedWhich::ImpersonationBy(user) => Which::ImpersonationBy(user),
            OwnedWhich::PackageSessionsOf(package) => Which::PackageSessionsOf(package),
            OwnedWhich::DemoSessionsOf(user, package) => Which::DemoSessionsOf(user, package),
        }
    }
}

fn owned_which(which: Which<'_>) -> OwnedWhich {
    match which {
        Which::One(id) => OwnedWhich::One(id.to_string()),
        Which::AllOf(user) => OwnedWhich::AllOf(user.clone()),
        Which::AllOfExcept(user, keep) => OwnedWhich::AllOfExcept(user.clone(), keep.to_string()),
        Which::StartedBy(id) => OwnedWhich::StartedBy(id.to_string()),
        Which::ImpersonationOn(user) => OwnedWhich::ImpersonationOn(user.clone()),
        Which::ImpersonationBy(user) => OwnedWhich::ImpersonationBy(user.clone()),
        Which::PackageSessionsOf(package) => OwnedWhich::PackageSessionsOf(package.to_string()),
        Which::DemoSessionsOf(user, package) => OwnedWhich::DemoSessionsOf(user.clone(), package.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use ferrobase_data::UserId;
    use ferrobase_sync::auth::SessionKind;

    use super::{Grant, NewSession, PackageStart, package_of};
    use crate::{package_sessions::Proof, service::Request};

    /// The new session of `kind` with `mfa` and `package`, for [`package_of`].
    fn check(grant: Grant, kind: SessionKind, mfa: bool, package: Option<PackageStart<'_>>) -> Result<Option<(String, String)>, String> {
        let user = UserId::from("u1".to_string());
        let request = Request { ip: IpAddr::from([127, 0, 0, 1]), user_agent: "", browser: false };
        let new = NewSession { user: &user, kind, method: "email", mfa, request: &request, actor: None, package };
        package_of(grant, &new).map_err(|error| error.code.to_string())
    }

    /// `package_of` refuses each mix that is not a whole package start: a second factor, an empty package name, the kind
    /// `package` from another grant, and a package start of another kind. The positive controls: a whole package start
    /// (also with a ttl), and a sign-in of kind `user`.
    #[test]
    fn package_of_refuses_each_wrong_mix() {
        let start = |package| Some(PackageStart { package, reason: "r", ttl_ms: None });
        let grant = Grant::PackageStart(Proof::Email);
        assert_eq!(check(grant, SessionKind::Package, false, start("demo")), Ok(Some(("demo".into(), "r".into()))), "the control");
        let ttl = Some(PackageStart { package: "demo", reason: "r", ttl_ms: Some(300_000) });
        assert_eq!(check(grant, SessionKind::Package, false, ttl), Ok(Some(("demo".into(), "r".into()))), "a start with a ttl");
        assert_eq!(check(Grant::FirstFactorDone, SessionKind::User, false, None), Ok(None), "a sign-in");
        let refused = [
            ("mfa true", check(grant, SessionKind::Package, true, start("demo"))),
            ("an empty package name", check(grant, SessionKind::Package, false, start(""))),
            ("no package", check(grant, SessionKind::Package, false, None)),
            ("kind package from a sign-in", check(Grant::FirstFactorDone, SessionKind::Package, false, start("demo"))),
            ("kind package with no package from a sign-in", check(Grant::FirstFactorDone, SessionKind::Package, false, None)),
            ("kind package from the CLI", check(Grant::Cli, SessionKind::Package, false, start("demo"))),
            ("a package start of kind user", check(grant, SessionKind::User, false, start("demo"))),
            ("a package start of kind impersonation", check(grant, SessionKind::Impersonation, false, start("demo"))),
            ("a package on a sign-in of kind user", check(Grant::FirstFactorDone, SessionKind::User, false, start("demo"))),
        ];
        for (what, result) in refused {
            assert_eq!(result, Err("storage".to_string()), "{what}");
        }
        let bad_reason = check(grant, SessionKind::Package, false, Some(PackageStart { package: "demo", reason: "a\nb", ttl_ms: None }));
        assert_eq!(bad_reason, Err("invalid_request".to_string()), "a reason with a line break");
    }
}
