//! Sessions (spec 8, 9.4, 14): the start of a session, the refresh with rotation, the grace time and reuse, the limits,
//! the end of sessions and the ended-session set, the bearer check, and the sign-in with a password.
//!
//! [`Auth::end_sessions`] and the refresh are the only code that sets `ended_at`; both end through
//! [`Auth::ended_in`] and [`Auth::after_end`]: the commit, then the ended-session set, then the sockets.
use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{UserId, WriteError};
use ferrobase_sync::auth::{AuthRefusal, SessionKind};
use rusqlite::{OptionalExtension as _, Transaction, params};
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    http::address::{limit_key, stored},
    mfa, names,
    password::{QueueKeys, Verified},
    random,
    secrets::MacLabel,
    service::{Actor, Auth, Caller, Request, SessionAnswer, SessionView, SignedIn, UserView},
    settings::SignInWith,
    throttle::{LimitClass, ThrottleKey},
    token::{AccessClaims, sign_access, verify_access},
};

/// The prefix of a refresh token (spec 7).
pub const REFRESH_PREFIX: &str = "fb_rt_";

/// The longest refresh token text that the server reads: the prefix and 43 characters of base64url.
pub const REFRESH_TOKEN_BYTES: usize = 49;

/// What a first factor or another grant gives to [`Auth::start_session`] (decision P12). Later tasks add the other
/// grants (a second factor, setup, the CLI, impersonation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Grant {
    /// The first factor is correct and no second factor is necessary. Only `mfa.rs` builds it.
    FirstFactorDone,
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
}

/// An ended session: its id and when it leaves the ended-session set.
type Ended = Vec<(String, i64)>;

fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage(format!("the sessions cannot be read or written: {error}"))
}

fn invalid_refresh() -> AuthError {
    AuthError::new("invalid_refresh", 401, "the refresh token is unknown, reused, or of an ended session")
}

fn invalid_credentials() -> AuthError {
    AuthError::new("invalid_credentials", 401, "the name or the password is wrong")
}

fn user_disabled() -> AuthError {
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
    }
}

/// The row of a user that a session answer shows, and whether the user is disabled.
fn user_row(tx: &rusqlite::Connection, user: &str) -> rusqlite::Result<Option<(UserView, bool)>> {
    tx.query_row("SELECT id, name, email, username, role, superuser, email_verified, disabled FROM users WHERE id = ?1", [user], |row| {
        Ok((
            UserView {
                id: row.get(0)?,
                name: row.get(1)?,
                email: row.get(2)?,
                username: row.get(3)?,
                role: row.get(4)?,
                superuser: row.get(5)?,
                email_verified: row.get(6)?,
            },
            row.get(7)?,
        ))
    })
    .optional()
}

/// The ids that `which` names among the sessions that did not end, in the transaction.
fn select_live(tx: &Transaction<'_>, which: Which<'_>) -> rusqlite::Result<Vec<(String, String, i64)>> {
    let (sql, value_a, value_b): (&str, &str, &str) = match which {
        Which::One(id) => ("SELECT id, kind, expires_at FROM _sessions WHERE id = ?1 AND ?2 = ?2 AND ended_at IS NULL", id, ""),
        Which::AllOf(user) => {
            ("SELECT id, kind, expires_at FROM _sessions WHERE user = ?1 AND ?2 = ?2 AND ended_at IS NULL", user.as_str(), "")
        }
        Which::AllOfExcept(user, keep) => {
            ("SELECT id, kind, expires_at FROM _sessions WHERE user = ?1 AND id <> ?2 AND ended_at IS NULL", user.as_str(), keep)
        }
        Which::StartedBy(actor_session) => {
            ("SELECT id, kind, expires_at FROM _sessions WHERE actor_session = ?1 AND ?2 = ?2 AND ended_at IS NULL", actor_session, "")
        }
        Which::ImpersonationOn(user) => (
            "SELECT id, kind, expires_at FROM _sessions WHERE user = ?1 AND kind = 'impersonation' AND ?2 = ?2 AND ended_at IS NULL",
            user.as_str(),
            "",
        ),
    };
    tx.prepare(sql)?.query_map(params![value_a, value_b], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect()
}

/// The parts of a new refresh token: the text and its hash.
fn new_refresh() -> AuthResult<(Zeroizing<String>, [u8; 32])> {
    let token = random::token(REFRESH_PREFIX)?;
    let hash = random::sha256(&token);
    Ok((token, hash))
}

/// What a refresh found and did in its transaction.
enum Refreshed {
    /// A new access token for the session; `Some` token when it rotated.
    Live { user: UserView, session: SessionView, refresh: Option<Zeroizing<String>> },
    /// The token is refused; the sessions that the refusal ended.
    Refused { error: AuthError, ended: Ended },
}

impl Auth {
    /// Ends the sessions of `which` in the transaction `tx` with `reason`, and returns them. Only this function and
    /// [`Auth::end_sessions`] set `ended_at`. The caller calls [`Auth::after_end`] after the commit.
    pub(crate) fn ended_in(&self, tx: &Transaction<'_>, which: Which<'_>, reason: &str, now: i64) -> rusqlite::Result<Ended> {
        let live = select_live(tx, which)?;
        let mut ended = Vec::with_capacity(live.len());
        for (id, kind, expires_at) in live {
            tx.execute(
                "UPDATE _sessions SET ended_at = ?1, ended_reason = ?2 WHERE id = ?3 AND ended_at IS NULL",
                params![now, reason, id],
            )?;
            ended.push((id, self.forget_after(now, &kind, expires_at)));
        }
        Ok(ended)
    }

    /// After the commit of an end: the ids go into the ended-session set, then to the sockets (spec 9.4).
    pub(crate) fn after_end(&self, ended: Ended) {
        if ended.is_empty() {
            return;
        }
        let ids: Vec<String> = ended.iter().map(|(id, _)| id.clone()).collect();
        self.ended.add(ended, self.timer.now_ms());
        self.sockets.end_sessions(&ids);
    }

    /// The record of an event (Task 10 writes the row of `_auth_events`).
    fn record(&self, _tx: &Transaction<'_>, _event: &str, _user: Option<&str>, _session: Option<&str>, _actor: Option<&Actor>) {}

    /// Ends the sessions of `which` with `reason` (spec 9.4): the commit, the ended-session set, then the sockets.
    /// Returns how many sessions ended now.
    ///
    /// # Errors
    ///
    /// `storage` on a database error; nothing ended then.
    pub fn end_sessions(&self, which: Which<'_>, reason: &str, actor: &Actor) -> AuthResult<usize> {
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        let which = owned_which(which);
        let (reason, actor) = (reason.to_string(), actor.clone());
        let (_, ended) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let ended = auth.ended_in(tx, which.borrow(), &reason, now)?;
                for (id, _) in &ended {
                    auth.record(tx, "sign_out", None, Some(id), Some(&actor));
                }
                Ok(ended)
            })
            .map_err(storage)?;
        let count = ended.len();
        self.after_end(ended);
        Ok(count)
    }

    /// True when the session is in the ended-session set (no database read).
    #[must_use]
    pub fn is_ended(&self, session: &str) -> bool {
        self.ended.contains(session)
    }

    /// The caller of a bearer token: an access token of this server whose session is not in the ended-session set.
    /// No database row is read (spec 9.4).
    ///
    /// # Errors
    ///
    /// `invalid_token` with no token or one that does not verify, `token_expired`, `session_ended`.
    pub fn bearer(&self, token: Option<&str>) -> AuthResult<Caller> {
        let token = token.ok_or_else(|| AuthError::new("invalid_token", 401, "the route needs Authorization: Bearer <access token>"))?;
        let claims =
            verify_access(&self.keys, token, &self.issuer, &self.audience, self.timer.now_ms()).map_err(|error| refusal(&error))?;
        if self.is_ended(&claims.sid) {
            return Err(refusal(&AuthRefusal::SessionEnded));
        }
        Ok(Caller { user: UserId::from(claims.sub), session: claims.sid, kind: SessionKind::User })
    }

    /// A signed access token for `user` and `session`, and its expiry in milliseconds.
    fn access_token(&self, user: &str, session: &str, now: i64) -> (String, i64) {
        let iat = now.div_euclid(1000);
        let exp = iat.saturating_add(i64::from(self.settings.access_token_seconds));
        let claims = AccessClaims {
            iss: self.issuer.clone(),
            aud: self.audience.clone(),
            sub: user.to_string(),
            sid: session.to_string(),
            iat,
            exp,
        };
        (sign_access(&self.keys, &claims), exp.saturating_mul(1000))
    }

    /// Starts a session (spec 8): a new row of `_sessions` with the hash of a new refresh token, and the session
    /// answer. Only the grants of decision P12 reach it.
    ///
    /// # Errors
    ///
    /// `invalid_credentials` when the user is gone; `user_disabled`; `storage`.
    pub(crate) fn start_session(&self, _grant: Grant, new: NewSession<'_>) -> AuthResult<SessionAnswer> {
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        let id = BASE64URL_NOPAD.encode(&random::bytes::<16>()?);
        let (refresh, hash) = new_refresh()?;
        let max_ms = i64::from(self.settings.session_max_days) * 24 * 60 * 60 * 1000;
        let row = (
            id.clone(),
            new.user.to_string(),
            new.kind.as_str(),
            new.method.to_string(),
            new.mfa.then_some(now),
            now.saturating_add(max_ms),
            new.request.user_agent.chars().take(256).collect::<String>(),
            stored(new.request.ip),
        );
        let (_, found) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let Some((user, disabled)) = user_row(tx, &row.1)? else { return Ok(None) };
                if disabled {
                    return Ok(Some(Err(())));
                }
                tx.execute(
                    "INSERT INTO _sessions (id, user, kind, method, created_at, last_used_at, proved_at, mfa_at, refresh_hash, \
                     expires_at, user_agent, ip) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![row.0, row.1, row.2, row.3, now, row.4, hash.as_slice(), row.5, row.6, row.7],
                )?;
                auth.record(tx, "sign_in", Some(&row.1), Some(&row.0), None);
                Ok(Some(Ok(user)))
            })
            .map_err(storage)?;
        let user = match found {
            None => return Err(invalid_credentials()),
            Some(Err(())) => return Err(user_disabled()),
            Some(Ok(user)) => user,
        };
        let (access_token, expires_at) = self.access_token(&user.id, &id, now);
        Ok(SessionAnswer {
            access_token,
            expires_at,
            refresh_token: Some(refresh.to_string()),
            user,
            session: SessionView { id, kind: new.kind.as_str(), mfa: new.mfa, proved_at: now },
        })
    }

    /// R3: a new access token for the session of `refresh_token` (spec 8). The current token rotates. The previous
    /// token before `prev_until` is not reuse: a browser (`request.browser`, the cookie) gets an access token and no new
    /// refresh token; a body request rotates again and keeps `prev_hash`. The previous token after `prev_until` ends
    /// the session (`reuse`). A session past its idle or absolute limit, or of a disabled or deleted user, ends.
    ///
    /// # Errors
    ///
    /// `invalid_refresh`, `user_disabled`, `storage`.
    pub fn refresh(&self, refresh_token: &str, request: &Request<'_>) -> AuthResult<SessionAnswer> {
        if !refresh_token.starts_with(REFRESH_PREFIX) || refresh_token.len() > REFRESH_TOKEN_BYTES {
            return Err(invalid_refresh());
        }
        let auth = self.arc()?;
        let hash = random::sha256(refresh_token);
        let now = self.timer.now_ms();
        let browser = request.browser;
        let day_ms: i64 = 24 * 60 * 60 * 1000;
        let idle_ms = i64::from(self.settings.session_idle_days) * day_ms;
        let grace_ms = i64::from(self.settings.refresh_grace_seconds) * 1000;
        let (_, outcome) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<Refreshed, WriteError> {
                let refused = |error| Ok(Refreshed::Refused { error, ended: Vec::new() });
                type Row = (String, String, String, bool, i64, i64, i64, Option<i64>, Option<i64>, bool);
                let found: Option<Row> = tx
                    .query_row(
                        "SELECT id, user, kind, mfa_at IS NOT NULL, proved_at, last_used_at, expires_at, ended_at, prev_until, \
                         refresh_hash = ?1 FROM _sessions WHERE refresh_hash = ?1 OR prev_hash = ?1 LIMIT 1",
                        [hash.as_slice()],
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                                row.get(6)?,
                                row.get(7)?,
                                row.get(8)?,
                                row.get::<_, Option<bool>>(9)?.unwrap_or(false),
                            ))
                        },
                    )
                    .optional()?;
                let Some((id, user_id, kind, mfa, proved_at, last_used_at, expires_at, ended_at, prev_until, current)) = found else {
                    return refused(invalid_refresh());
                };
                if ended_at.is_some() {
                    return refused(invalid_refresh());
                }
                let end = |reason: &str, error: AuthError| -> Result<Refreshed, WriteError> {
                    let ended = auth.ended_in(tx, Which::One(&id), reason, now)?;
                    auth.record(tx, reason, Some(&user_id), Some(&id), None);
                    Ok(Refreshed::Refused { error, ended })
                };
                if !current && prev_until.is_none_or(|until| now >= until) {
                    return end("reuse", invalid_refresh());
                }
                if now.saturating_sub(last_used_at) >= idle_ms {
                    return end("idle", invalid_refresh());
                }
                if now >= expires_at {
                    return end("absolute", invalid_refresh());
                }
                let Some((user, disabled)) = user_row(tx, &user_id)? else { return end("deleted", invalid_refresh()) };
                if disabled {
                    return end("disabled", user_disabled());
                }
                let refresh = if !current && browser {
                    // The grace time of a cookie: the browser has, or gets, the current token from the other answer.
                    tx.execute("UPDATE _sessions SET last_used_at = ?1 WHERE id = ?2", params![now, id])?;
                    None
                } else {
                    let (token, new_hash) = new_refresh().map_err(|error| WriteError::Storage(error.message))?;
                    if current {
                        tx.execute(
                            "UPDATE _sessions SET prev_hash = refresh_hash, prev_until = ?1, refresh_hash = ?2, last_used_at = ?3 \
                             WHERE id = ?4",
                            params![now.saturating_add(grace_ms), new_hash.as_slice(), now, id],
                        )?;
                    } else {
                        // The grace time of a body request: a new rotation; `prev_hash` and `prev_until` stay.
                        tx.execute(
                            "UPDATE _sessions SET refresh_hash = ?1, last_used_at = ?2 WHERE id = ?3",
                            params![new_hash.as_slice(), now, id],
                        )?;
                    }
                    Some(token)
                };
                let kind = if kind == SessionKind::Impersonation.as_str() { SessionKind::Impersonation } else { SessionKind::User };
                Ok(Refreshed::Live { user, session: SessionView { id, kind: kind.as_str(), mfa, proved_at }, refresh })
            })
            .map_err(storage)?;
        match outcome {
            Refreshed::Refused { error, ended } => {
                self.after_end(ended);
                Err(error)
            }
            Refreshed::Live { user, session, refresh } => {
                let (access_token, expires_at) = self.access_token(&user.id, &session.id, now);
                Ok(SessionAnswer { access_token, expires_at, refresh_token: refresh.map(|token| token.to_string()), user, session })
            }
        }
    }

    /// R4 with a refresh token: ends its session and each session that it started. An unknown token, or one of an
    /// ended session, does nothing.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn sign_out_refresh(&self, refresh_token: &str, actor: &Actor) -> AuthResult<()> {
        if !refresh_token.starts_with(REFRESH_PREFIX) || refresh_token.len() > REFRESH_TOKEN_BYTES {
            return Ok(());
        }
        let hash = random::sha256(refresh_token);
        let session: Option<String> = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT id FROM _sessions WHERE (refresh_hash = ?1 OR prev_hash = ?1) AND ended_at IS NULL LIMIT 1",
                    [hash.as_slice()],
                    |row| row.get(0),
                )
                .optional()
            })
            .map_err(storage)?;
        if let Some(session) = session {
            self.sign_out_session(&session, actor)?;
        }
        Ok(())
    }

    /// R4 for a session: it ends, and each impersonation session that it started ends (spec 29a).
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn sign_out_session(&self, session: &str, actor: &Actor) -> AuthResult<()> {
        self.end_sessions(Which::One(session), "sign_out", actor)?;
        self.end_sessions(Which::StartedBy(session), "sign_out", actor)?;
        Ok(())
    }

    /// R2: a sign-in with a name and a password (spec 12.1, 13, 14). The order: a browser on a plain HTTP origin that
    /// is not local is refused; class A is checked by address and by name; the call takes its place in the hash queue
    /// (by name and by address); one hash runs in each case (the dummy hash for an unknown name or a user with no
    /// password); a failure counts in class A; a right password of a disabled user is `user_disabled`; else the
    /// account counter clears, a stored text with old parameters is hashed again, and the session starts.
    ///
    /// # Errors
    ///
    /// `insecure_transport`, `invalid_request` (a password of more than 256 bytes), `rate_limited`, `busy`,
    /// `invalid_credentials`, `user_disabled`, `storage`.
    pub async fn sign_in_password(&self, name: &str, password: &str, request: &Request<'_>) -> AuthResult<SignedIn> {
        if request.browser && !self.cookie_allowed() {
            return Err(AuthError::new(
                "insecure_transport",
                403,
                "a browser signs in only over https or on a local host; this server's public URL is plain http",
            ));
        }
        if password.len() > crate::password::MAX_PASSWORD_BYTES {
            return Err(AuthError::new("invalid_request", 400, "a password has at most 256 bytes"));
        }
        let form = match self.settings.sign_in_with {
            SignInWith::Email => names::email(name).ok(),
            SignInWith::Username => names::username(name).ok(),
        };
        let key_text = form.clone().unwrap_or_else(|| names::normal(name));
        let name_hash = self.master.mac_key(MacLabel::Throttle).mac(&[b"name", key_text.as_bytes()]);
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
        let address = limit_key(request.ip);
        let address_key = ThrottleKey::Address(address);
        self.throttle.check(LimitClass::A, &address_key)?;
        self.throttle.check(LimitClass::A, &name_key)?;
        let ticket = self.hasher.admit(&QueueKeys { name: Some(name_hash), address: Some(address) })?;
        let (user, phc) = match found {
            Some((user, phc)) => (Some(user), phc),
            None => (None, None),
        };
        let verified = self.hasher.verify_with(ticket, password, phc.as_deref()).await?;
        let (Some(user), Verified::Right { rehash }) = (user, verified) else {
            self.throttle.fail(LimitClass::A, &address_key);
            self.throttle.fail(LimitClass::A, &name_key);
            return Err(invalid_credentials());
        };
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

/// [`Which`] with owned values, to move into the writer's closure.
enum OwnedWhich {
    One(String),
    AllOf(UserId),
    AllOfExcept(UserId, String),
    StartedBy(String),
    ImpersonationOn(UserId),
}

impl OwnedWhich {
    fn borrow(&self) -> Which<'_> {
        match self {
            OwnedWhich::One(id) => Which::One(id),
            OwnedWhich::AllOf(user) => Which::AllOf(user),
            OwnedWhich::AllOfExcept(user, keep) => Which::AllOfExcept(user, keep),
            OwnedWhich::StartedBy(id) => Which::StartedBy(id),
            OwnedWhich::ImpersonationOn(user) => Which::ImpersonationOn(user),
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
    }
}
