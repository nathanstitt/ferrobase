//! The account routes of spec 12.1 and 12.2 that act on the caller's own user: R5 (sign-out everywhere), R6 and R7
//! (the own profile), R9 and R10 (the own sessions), R11 (the own events); and the mail flows of spec 15 (plan Task
//! 22): R12 (the password change), R13 and R14 (the reset), R45 (a manager's reset link), R15 and R16 (the
//! verification), R17 and R18 (the email change). A mail goes after the commit, in a task of its own
//! (`Auth::send_mail`).
use ferrobase_data::{CollectionName, Op, Row, UserId, Value as DataValue, WriteError};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    events::{EventFields, Source, record_in},
    invite::SendMail,
    mail::MailKind,
    mail_tokens::{self, IssuedToken, MailTokenKind, NewToken},
    manage::{Act, Refusal},
    names,
    ops::checked,
    password::UserNames,
    service::{Actor, Auth, Caller, Request, SessionView, UserView},
    sessions::{Ended, Which, source_of, storage, user_row},
};

/// The most characters of a shown name (spec 5.1).
pub const NAME_CHARS: usize = 200;

/// The most events of one page of R11 (spec 12.1), and the count when the request names none.
pub const EVENTS_PAGE: u32 = 100;

/// The second factor of a user in R6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MfaView {
    /// True when the user has a confirmed TOTP enrolment.
    pub enrolled: bool,
    /// True when the org requires a second factor.
    pub required: bool,
    /// The recovery codes that are not used.
    pub recovery_codes_left: i64,
}

/// A linked provider identity in R6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityView {
    /// The id of the link (R38): 16 bytes of the SHA-256 of the issuer and the subject, in base64url. It is not the
    /// subject, which is the provider's data.
    pub id: String,
    /// The provider id.
    pub provider: String,
    /// When it was linked, in milliseconds.
    pub created_at: i64,
}

/// The answer of R6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeView {
    /// The user.
    pub user: UserView,
    /// The caller's session.
    pub session: SessionView,
    /// The second factor.
    pub mfa: MfaView,
    /// True when the user has a password.
    pub has_password: bool,
    /// The linked provider identities.
    pub identities: Vec<IdentityView>,
}

/// One live session in R9.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionItem {
    /// The session id.
    pub id: String,
    /// True for the caller's session.
    pub current: bool,
    /// `user`, `impersonation` or `package`.
    pub kind: String,
    /// How the session started.
    pub method: String,
    /// When it started, in milliseconds.
    pub created_at: i64,
    /// Its last use, in milliseconds.
    pub last_used_at: i64,
    /// The user agent of its start.
    pub user_agent: String,
    /// The cut address of its start.
    pub ip: String,
    /// True when it used a second factor.
    pub mfa: bool,
    /// The package that started a session of kind `package`; null for each other kind (ruling R4).
    pub package: Option<String>,
    /// The reason that the package gave at the start; null for each other kind (ruling R4).
    pub reason: Option<String>,
}

/// One event in R11.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventView {
    /// The row id: the cursor of `before`.
    pub id: i64,
    /// The time, in milliseconds.
    pub at: i64,
    /// The event name of spec 23.
    pub event: String,
    /// The user that the event is about.
    pub user: Option<String>,
    /// Who did it: a user id, `cli` or `system`.
    pub actor: Option<String>,
    /// The session.
    pub session: Option<String>,
    /// The API token id.
    pub api_token: Option<String>,
    /// The cut address.
    pub ip: String,
    /// The user agent.
    pub user_agent: String,
    /// The detail.
    pub detail: Value,
}

/// A page of R11: the events, newest first, and the `before` of the next page (`None` at the end).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventsPage {
    /// The events.
    pub events: Vec<EventView>,
    /// The `before` of the next page.
    pub next: Option<i64>,
}

fn not_found() -> AuthError {
    AuthError::new("not_found", 404, "no such session of this user")
}

fn session_ended() -> AuthError {
    AuthError::new("session_ended", 401, "the session ended")
}

/// The rule of a shown name (spec 5.1): 1 to 200 characters, and no control or format character (an empty name:
/// review 10, item 8).
///
/// # Errors
///
/// `invalid_request` (400).
pub fn check_name(name: &str) -> AuthResult<()> {
    let format = |c: char| matches!(u32::from(c), 0x00AD | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF);
    if name.is_empty() || name.chars().count() > NAME_CHARS || name.chars().any(|c| c.is_control() || format(c)) {
        return Err(AuthError::new(
            "invalid_request",
            400,
            format!("a name has 1 to {NAME_CHARS} characters and no control or format character"),
        ));
    }
    Ok(())
}

impl Auth {
    /// R6: the caller's own user, session, second factor, password and identities.
    ///
    /// # Errors
    ///
    /// `session_ended` when the session row is ended or gone, `storage`.
    pub fn me(&self, caller: &Caller) -> AuthResult<MeView> {
        let (user, session, by_token) = (caller.user.to_string(), caller.session.clone(), caller.kind == SessionKind::ApiToken);
        let found = self
            .db
            .auth_read(move |conn| {
                let Some((user_view, _)) = user_row(conn, &user)? else { return Ok(None) };
                // An API token has no session row: its kind is `api_token`, with no second factor and no proof (spec 22).
                let row = if by_token {
                    Some((SessionKind::ApiToken.as_str().to_string(), false, 0, None, None))
                } else {
                    conn.query_row(
                        "SELECT kind, mfa_at IS NOT NULL, proved_at, package, reason FROM _sessions \
                         WHERE id = ?1 AND user = ?2 AND ended_at IS NULL",
                        params![session, user],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?, row.get::<_, i64>(2)?, row.get(3)?, row.get(4)?)),
                    )
                    .optional()?
                };
                let Some((kind, mfa, proved_at, package, reason)) = row else {
                    return Ok(None);
                };
                // An unknown kind text is `session_ended` (fail closed): it is never a session of kind `user`.
                let Some(kind) = SessionKind::parse(&kind) else { return Ok(None) };
                let enrolled: bool =
                    conn.query_row("SELECT EXISTS (SELECT 1 FROM _totp WHERE user = ?1 AND confirmed_at IS NOT NULL)", [&user], |row| {
                        row.get(0)
                    })?;
                let left: i64 =
                    conn.query_row("SELECT count(*) FROM _recovery_codes WHERE user = ?1 AND used_at IS NULL", [&user], |row| row.get(0))?;
                let required: bool = conn
                    .query_row("SELECT value FROM _settings WHERE key = 'requireMfa'", [], |row| row.get::<_, String>(0))
                    .optional()?
                    .is_some_and(|value| value == "true");
                let has_password: bool = conn
                    .query_row("SELECT password IS NOT NULL FROM _credentials WHERE user = ?1", [&user], |row| row.get(0))
                    .optional()?
                    .unwrap_or(false);
                let identities = conn
                    .prepare(
                        "SELECT issuer, subject, provider, created_at FROM _oauth_identities WHERE user = ?1 ORDER BY created_at, subject",
                    )?
                    .query_map([&user], |row| {
                        let (issuer, subject): (String, String) = (row.get(0)?, row.get(1)?);
                        Ok(IdentityView {
                            id: crate::oidc::flow::identity_id(&issuer, &subject),
                            provider: row.get(2)?,
                            created_at: row.get(3)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Some(MeView {
                    user: user_view,
                    session: SessionView { id: session, kind: kind.as_str(), mfa, proved_at, package, reason },
                    mfa: MfaView { enrolled, required, recovery_codes_left: left },
                    has_password,
                    identities,
                }))
            })
            .map_err(storage)?;
        found.ok_or_else(session_ended)
    }

    /// R7: a new shown name for the caller's own user, as a system write of `users`, with the event `user.renamed`.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a name that breaks [`check_name`], `session_ended` when the user is gone, `storage`.
    pub fn rename(&self, caller: &Caller, name: &str, request: &Request<'_>) -> AuthResult<UserView> {
        check_name(name)?;
        let actor = self.actor_of(&caller.session)?.ok_or_else(session_ended)?;
        let user = caller.user.to_string();
        let old: Option<String> = {
            let user = user.clone();
            self.db
                .auth_read(move |conn| conn.query_row("SELECT name FROM users WHERE id = ?1", [user], |row| row.get(0)).optional())
                .map_err(storage)?
        };
        let old = old.ok_or_else(session_ended)?;
        let users = CollectionName::parse("users").map_err(|error| AuthError::storage(error.to_string()))?;
        let set: Row = [("name".to_string(), DataValue::Text(name.to_string()))].into_iter().collect();
        let (now, source, new) = (self.timer.now_ms(), source_of(request), name.to_string());
        let id = user.clone();
        self.db
            .system_write(vec![Op::Update { collection: users, id: id.clone().into(), set }], move |tx| {
                let fields = EventFields {
                    at: now,
                    user: Some(&id),
                    actor: Some(&actor),
                    session: None,
                    api_token: None,
                    source: &source,
                    detail: json!({"old": old, "new": new}),
                };
                record_in(tx, "user.renamed", fields)
            })
            .map_err(crate::ops::storage_or_seat)?;
        let found = self.db.auth_read(move |conn| user_row(conn, &user)).map_err(storage)?;
        found.map(|(view, _)| view).ok_or_else(session_ended)
    }

    /// R9: the caller's live sessions: not ended, and not past the idle or the absolute limit.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn sessions_of(&self, caller: &Caller) -> AuthResult<Vec<SessionItem>> {
        let (user, current) = (caller.user.to_string(), caller.session.clone());
        let now = self.timer.now_ms();
        let idle_ms = i64::from(self.settings.session_idle_days) * 24 * 60 * 60 * 1000;
        let rows: Vec<(SessionItem, i64)> = self
            .db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT id, kind, method, created_at, last_used_at, user_agent, ip, mfa_at IS NOT NULL, expires_at, package, reason \
                     FROM _sessions WHERE user = ?1 AND ended_at IS NULL ORDER BY created_at DESC, id",
                )?
                .query_map([&user], |row| {
                    let id: String = row.get(0)?;
                    Ok((
                        SessionItem {
                            current: id == current,
                            id,
                            kind: row.get(1)?,
                            method: row.get(2)?,
                            created_at: row.get(3)?,
                            last_used_at: row.get(4)?,
                            user_agent: row.get(5)?,
                            ip: row.get(6)?,
                            mfa: row.get(7)?,
                            package: row.get(9)?,
                            reason: row.get(10)?,
                        },
                        row.get(8)?,
                    ))
                })?
                .collect()
            })
            .map_err(storage)?;
        // An impersonation session and a package session see only their own row (spec 21; review 10, item 6; the
        // package-sessions design). Each kind has its arm, so that a new kind is a decision here.
        let own_only = match caller.kind {
            SessionKind::Impersonation | SessionKind::Package => true,
            SessionKind::User | SessionKind::ApiToken => false,
        };
        Ok(rows
            .into_iter()
            .filter(|(item, _)| !own_only || item.current)
            .filter_map(|(mut item, expires_at)| {
                item.last_used_at = item.last_used_at.max(self.pending_use_of(&item.id).unwrap_or(i64::MIN));
                (now < expires_at && now.saturating_sub(item.last_used_at) < idle_ms).then_some(item)
            })
            .collect())
    }

    /// R10: ends one of the caller's own live sessions, with the event `sign_out`. Another user's session, an ended
    /// one or an unknown id is `not_found`.
    ///
    /// # Errors
    ///
    /// `not_found`, `storage`.
    pub fn end_own_session(&self, caller: &Caller, session: &str, request: &Request<'_>) -> AuthResult<()> {
        let (user, id) = (caller.user.to_string(), session.to_string());
        let own: bool = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL)",
                    params![id, user],
                    |row| row.get(0),
                )
            })
            .map_err(storage)?;
        if !own {
            return Err(not_found());
        }
        let actor = self.actor_of(&caller.session)?.unwrap_or(Actor::System);
        // An end of a session by its owner is a change of trust (a lost device): each open mail token goes (review 23,
        // item 1).
        if self.sign_out_session_revoking(session, &actor, request, Some(caller.user.to_string()))? == 0 {
            return Err(not_found());
        }
        Ok(())
    }

    /// R11: a page of the caller's own events, newest first: at most `limit` with an id below `before`.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn own_events(&self, caller: &Caller, before: Option<i64>, limit: u32) -> AuthResult<EventsPage> {
        let user = caller.user.to_string();
        let before = before.unwrap_or(i64::MAX);
        let limit = i64::from(limit.clamp(1, EVENTS_PAGE));
        let mut events: Vec<EventView> = self
            .db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT id, at, event, actor, session, api_token, ip, user_agent, detail, user FROM _auth_events \
                     WHERE user = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3",
                )?
                .query_map(params![user, before, limit + 1], |row| {
                    let detail: String = row.get(8)?;
                    Ok(EventView {
                        id: row.get(0)?,
                        at: row.get(1)?,
                        event: row.get(2)?,
                        user: row.get(9)?,
                        actor: row.get(3)?,
                        session: row.get(4)?,
                        api_token: row.get(5)?,
                        ip: row.get(6)?,
                        user_agent: row.get(7)?,
                        detail: ferrobase_json::from_str(&detail).unwrap_or(Value::Null),
                    })
                })?
                .collect()
            })
            .map_err(storage)?;
        let more = i64::try_from(events.len()).unwrap_or(i64::MAX) > limit;
        events.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let next = if more { events.last().map(|event| event.id) } else { None };
        Ok(EventsPage { events, next })
    }

    /// R5: ends each session of the caller's user (and each impersonation session that one of them started), and with
    /// `api_tokens` revokes each API token of the user, in one transaction with the event `sign_out.all` (and
    /// `api_token.revoked` for each token).
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn sign_out_all(&self, caller: &Caller, api_tokens: bool, request: &Request<'_>) -> AuthResult<()> {
        let auth = self.arc()?;
        let actor = self.actor_of(&caller.session)?.unwrap_or(Actor::System);
        let (user, session) = (caller.user.clone(), caller.session.clone());
        let (now, source) = (self.timer.now_ms(), source_of(request));
        let (_, (ended, revoked)) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let mut ended = auth.ended_in(tx, Which::AllOf(&user), "sign_out_all", now)?;
                let started: Vec<String> = ended.iter().map(|session| session.id.clone()).collect();
                for id in started {
                    ended.extend(auth.ended_in(tx, Which::StartedBy(&id), "sign_out_all", now)?);
                }
                // The user's pending steps end too (spec 19.1, 29a; review 10, item 7).
                tx.execute("DELETE FROM _pending WHERE user = ?1", [user.as_str()])?;
                // A phone that a thief registered must not keep the user's pushes after "sign out everywhere".
                tx.execute("DELETE FROM _push_devices WHERE user = ?1", [user.as_str()])?;
                // Each open mail token goes too (review 22, item 1): an email change of a thief must not outlive R5.
                mail_tokens::revoke_all(tx, user.as_str())?;
                let mut revoked = Vec::new();
                if api_tokens {
                    let tokens: Vec<(String, String, String)> = tx
                        .prepare(
                            "SELECT id, name, scopes FROM _api_tokens \
                             WHERE user = ?1 AND kind = 'personal' AND revoked_at IS NULL ORDER BY id",
                        )?
                        .query_map([user.as_str()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    for (id, name, scopes) in tokens {
                        tx.execute("UPDATE _api_tokens SET revoked_at = ?1 WHERE id = ?2", params![now, id])?;
                        let fields = EventFields {
                            at: now,
                            user: Some(user.as_str()),
                            actor: Some(&actor),
                            session: Some(&session),
                            api_token: Some(&id),
                            source: &source,
                            detail: json!({"tokenId": id, "name": name, "scopes": scopes}),
                        };
                        record_in(tx, "api_token.revoked", fields)?;
                        revoked.push(id);
                    }
                }
                let fields = EventFields {
                    at: now,
                    user: Some(user.as_str()),
                    actor: Some(&actor),
                    session: Some(&session),
                    api_token: None,
                    source: &source,
                    detail: json!({"apiTokens": api_tokens}),
                };
                record_in(tx, "sign_out.all", fields)?;
                Ok((ended, revoked))
            })
            .map_err(storage)?;
        self.after_end(ended);
        for id in &revoked {
            self.sockets.end_api_token(id);
        }
        Ok(())
    }
}

fn invalid_token() -> AuthError {
    mail_tokens::invalid_token()
}

/// The first check of a write of a mail token (R14, R18), before any write: a user who is gone is `invalid_token`, a
/// disabled user is `user_disabled`, and the token stays (the ruling after Task 22; review 22, item 1).
fn disabled_check(refusal: &Refusal, user: &str) -> impl FnOnce(&Transaction<'_>) -> Result<(), WriteError> + Send + 'static {
    let (kept, id) = (refusal.clone(), user.to_string());
    move |tx: &Transaction<'_>| {
        let disabled: Option<bool> = tx.query_row("SELECT disabled FROM users WHERE id = ?1", [&id], |row| row.get(0)).optional()?;
        match disabled {
            None => Err(kept.refuse(invalid_token())),
            Some(true) => Err(kept.refuse(AuthError::new("user_disabled", 403, "the user is disabled"))),
            Some(false) => Ok(()),
        }
    }
}

/// Sets the password hash of `user` in `tx`; the `_credentials` row is made from `users` when the user has none. An
/// existing row keeps its names: only the password changes. When the user has no row and the row of another user holds
/// its email or username (data written outside the runtime), the write is refused with `address_taken` through
/// `refusal`, before any write (final wave of mail-1b, item R26(a)): else the unique index gives a storage error.
fn set_password_in(tx: &Transaction<'_>, refusal: &Refusal, user: &str, phc: &str, now: i64) -> Result<(), WriteError> {
    let taken: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM users u JOIN _credentials c ON c.user <> u.id \
         AND (c.email = u.email OR c.username = u.username) \
         WHERE u.id = ?1 AND NOT EXISTS (SELECT 1 FROM _credentials own WHERE own.user = u.id))",
        [user],
        |row| row.get(0),
    )?;
    if taken {
        return Err(refusal.refuse(AuthError::new(
            "address_taken",
            409,
            "the email or the username of the user is the sign-in name of another account",
        )));
    }
    tx.execute(
        "INSERT INTO _credentials (user, email, username, password, password_at) \
         SELECT id, email, username, ?2, ?3 FROM users WHERE id = ?1 \
         ON CONFLICT (user) DO UPDATE SET password = excluded.password, password_at = excluded.password_at",
        params![user, phc, now],
    )?;
    Ok(())
}

/// True when an account other than `user` has the address `email` (in `users` or `_credentials`).
fn address_taken(conn: &Connection, email: &str, user: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM _credentials WHERE email = ?1 AND user <> ?2) \
         OR EXISTS (SELECT 1 FROM users WHERE email = ?1 AND id <> ?2)",
        params![email, user],
        |row| row.get(0),
    )
}

/// The error of a write of the mail flows: a kept refusal; a user row that is gone or an address that is taken now
/// (the unique index) is `invalid_token`; else `storage`.
fn token_write_error(refusal: &Refusal, error: WriteError) -> AuthError {
    refusal.or(error, |error| {
        if matches!(error, WriteError::NotFound { .. }) || error.to_string().contains("UNIQUE constraint failed") {
            invalid_token()
        } else {
            crate::ops::storage_or_seat(error)
        }
    })
}

impl Auth {
    /// R12 (spec 13, 29a): a new password of the caller's user, with step-up. Each other session of the user ends, and
    /// each pending step; the caller's session stays; API tokens stay (Q11). The event `password.changed`, and a notice
    /// mail.
    ///
    /// # Errors
    ///
    /// `reauth_required`, `session_ended`, `weak_password`, `invalid_request`, `address_taken` (409), `busy`, `storage`.
    pub async fn password_change(&self, caller: &Caller, password: &str) -> AuthResult<()> {
        self.password_change_from(caller, password, &Source::default()).await
    }

    /// [`Auth::password_change`] with the source of the request in the event.
    pub(crate) async fn password_change_from(&self, caller: &Caller, password: &str, source: &Source) -> AuthResult<()> {
        let step = caller.clone();
        self.blocking(move |auth| auth.require_step_up(&step)).await?;
        let id = caller.user.to_string();
        let view = self.user_view(&id).map_err(|_| session_ended())?;
        let names = UserNames { email: view.email.as_deref(), username: view.username.as_deref(), name: &view.name };
        self.hasher.check_rules(password, &names)?;
        let phc = Zeroizing::new(self.hasher.hash(password).await?);
        let (caller, source) = (caller.clone(), source.clone());
        let ended: Ended = self
            .blocking(move |auth| {
                let service = auth.arc()?;
                let actor = auth.actor_of(&caller.session)?.ok_or_else(session_ended)?;
                let now = auth.timer.now_ms();
                let refusal = Refusal::default();
                let kept = refusal.clone();
                let (_, ended) = auth
                    .db
                    .system_write(Vec::new(), move |tx| {
                        let live: bool = tx.query_row(
                            "SELECT EXISTS (SELECT 1 FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL)",
                            params![caller.session, caller.user.as_str()],
                            |row| row.get(0),
                        )?;
                        if !live {
                            return Err(kept.refuse(session_ended()));
                        }
                        set_password_in(tx, &kept, caller.user.as_str(), &phc, now)?;
                        let mut ended = service.ended_in(tx, Which::AllOfExcept(&caller.user, &caller.session), "password_change", now)?;
                        let started: Vec<String> = ended.iter().map(|session| session.id.clone()).collect();
                        for id in started {
                            ended.extend(service.ended_in(tx, Which::StartedBy(&id), "password_change", now)?);
                        }
                        tx.execute("DELETE FROM _pending WHERE user = ?1", [caller.user.as_str()])?;
                        mail_tokens::revoke_all(tx, caller.user.as_str())?;
                        let fields = EventFields {
                            at: now,
                            user: Some(caller.user.as_str()),
                            actor: Some(&actor),
                            session: Some(&caller.session),
                            api_token: None,
                            source: &source,
                            detail: json!({}),
                        };
                        record_in(tx, "password.changed", fields)?;
                        Ok(ended)
                    })
                    .map_err(|error| refusal.or(error, storage))?;
                Ok(ended)
            })
            .await?;
        self.after_end(ended);
        if let Some(to) = view.email {
            self.send_mail(self.notice_mail(MailKind::PasswordChanged, &to, Some(&view.name)));
        }
        Ok(())
    }

    /// R13 (spec 14.1, 15.4): a reset token for the user of `email`, by mail. The answer does not wait: this function
    /// returns before the lookup, which runs in a task after it, with the row write and the mail. The receiver fires
    /// when that task ends. Class M counts the request by the client address and by the address first; past a limit no
    /// task runs and no mail goes (the answer stays the same), and the receiver fires at once. A token is made only for a
    /// user who exists, is not disabled and has accepted the invite. Any spelling of the address with the same normal form finds the user.
    pub fn password_reset_request(&self, email: &str, request: &Request<'_>) -> oneshot::Receiver<()> {
        let normal = names::email(email).ok();
        let allowed = self.mail_limit(request.ip, normal.as_deref(), MailKind::Reset).is_ok();
        if allowed && normal.is_none() {
            self.drop_mail(None, MailKind::Reset, crate::mail::DropReason::UnknownTarget);
        }
        // A request that class M stops, or an address that is not valid, puts no job in the mail queue, so a flood
        // takes no place there (review 23, item 2). The answer does not wait in either case.
        let Some(email) = normal.filter(|_| allowed) else {
            let (done, receiver) = oneshot::channel();
            let _ = done.send(());
            return receiver;
        };
        let source = source_of(request);
        let to = email.clone();
        self.after_commit(MailKind::Reset, Some(&to), move |auth| {
            auth.reset_lookup_step();
            if let Err(error) = auth.reset_for_address(&email, &source) {
                tracing::warn!(code = error.code, "a reset request failed");
                auth.drop_mail(Some(email), MailKind::Reset, crate::mail::DropReason::Failed);
            }
        })
    }

    /// The lookup, the token and the mail of R13 for the normal form `email`.
    fn reset_for_address(&self, email: &str, source: &Source) -> AuthResult<()> {
        let target = email.to_string();
        let (now, settings, email, source) = (self.timer.now_ms(), self.settings.clone(), email.to_string(), source.clone());
        let (_, found) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let user: Option<(String, String)> = tx
                    .query_row(
                        "SELECT u.id, u.email FROM _credentials c JOIN users u ON u.id = c.user \
                         WHERE c.email = ?1 AND u.disabled = 0 AND u.email IS NOT NULL \
                         AND (c.password IS NOT NULL OR c.lost_method_at IS NOT NULL \
                         OR EXISTS (SELECT 1 FROM _oauth_identities WHERE user = u.id))",
                        [&email],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((user, to)) = user else { return Ok(None) };
                let new = NewToken { kind: MailTokenKind::Reset, user: &user, sent_to: &to, new_email: None, created_by: &Actor::System };
                let issued = mail_tokens::issue(tx, new, now, &settings).map_err(|error| WriteError::Storage(error.message))?;
                let fields = EventFields {
                    at: now,
                    user: Some(&user),
                    actor: None,
                    session: None,
                    api_token: None,
                    source: &source,
                    detail: json!({"by": "request"}),
                };
                record_in(tx, "password.reset_link", fields)?;
                Ok(Some((user, to, issued)))
            })
            .map_err(storage)?;
        match found {
            Some((user, to, issued)) => {
                let name = self.name_of(&user);
                if let Some(mail) = self.render_mail(self.token_mail(MailKind::Reset, &to, name.as_deref(), &issued)) {
                    self.deliver(mail);
                }
            }
            // After the answer, so the note cannot change it (plan test-e2e, Task 5c).
            None => self.drop_mail(Some(target), MailKind::Reset, crate::mail::DropReason::UnknownTarget),
        }
        Ok(())
    }

    /// R14 (spec 15.4, 29a): the new password of a reset token. Each session of the user ends, and each pending step;
    /// the TOTP enrolment, the recovery codes and the API tokens stay; nobody is signed in. The use of the token, the
    /// password, the delete of each app password of the user and the event `password.reset` commit together; then a
    /// notice mail. A disabled user is refused in the transaction before any write, and the token stays (the ruling after
    /// Task 22).
    ///
    /// # Errors
    ///
    /// `invalid_token` (400), `user_disabled` (403), `weak_password`, `invalid_request`, `address_taken` (409),
    /// `demo_user_password` (409: the user has the demo marker, whatever made the token; the token stays), `busy`,
    /// `storage`.
    pub async fn password_reset_confirm(&self, token: &str, password: &str) -> AuthResult<()> {
        self.password_reset_confirm_from(token, password, &Source::default()).await
    }

    /// [`Auth::password_reset_confirm`] with the source of the request in the event.
    pub(crate) async fn password_reset_confirm_from(&self, token: &str, password: &str, source: &Source) -> AuthResult<()> {
        let row = mail_tokens::peek(self, MailTokenKind::Reset, token)?;
        let view = self.user_view(&row.user).map_err(|_| invalid_token())?;
        let names = UserNames { email: view.email.as_deref(), username: view.username.as_deref(), name: &view.name };
        self.hasher.check_rules(password, &names)?;
        let phc = Zeroizing::new(self.hasher.hash(password).await?);
        let (token, user, source) = (Zeroizing::new(token.to_string()), row.user, source.clone());
        let ended: Ended = self
            .blocking(move |auth| {
                let service = auth.arc()?;
                let now = auth.timer.now_ms();
                let refusal = Refusal::default();
                let kept = refusal.clone();
                // Before any write (the ruling after Task 22): a disabled user gets no password, and the token stays.
                let first = disabled_check(&refusal, &user);
                let (_, ended) = auth
                    .db
                    .system_write_checked(first, Vec::new(), move |tx| {
                        let used = mail_tokens::consume(tx, MailTokenKind::Reset, &token, now).map_err(|error| kept.refuse(error))?;
                        // A token of R13 went to the user's address of that time: after an email change it is no good,
                        // as in R16 (review 22, item 2). A token of R45 can go to another address (`sendTo`) by design.
                        let email: Option<String> = tx.query_row("SELECT email FROM users WHERE id = ?1", [&user], |row| row.get(0))?;
                        let by_request = used.created_by.as_deref() == Some("system");
                        if used.user != user || (by_request && email.as_deref() != Some(used.sent_to.as_str())) {
                            return Err(kept.refuse(invalid_token()));
                        }
                        // The password of a demo user changes only through its seed (ruling of fix round 2): each token is
                        // refused, a link of R45 made before the marker was set and the user's own R13 request too.
                        crate::package_sessions::demo_password_check_in(tx, &user).map_err(|error| kept.refuse(error))?;
                        set_password_in(tx, &kept, &user, &phc, now)?;
                        mail_tokens::revoke_all(tx, &user)?;
                        // As in R5: a phone that a thief registered must not outlive the take-back of the account.
                        tx.execute("DELETE FROM _push_devices WHERE user = ?1", [&user])?;
                        // The take-back ends the app passwords too (plan dav-1a, ruling 14): each row goes, as a change
                        // that the clients see, and the trigger revokes each secret in this transaction.
                        tx.execute("DELETE FROM app_passwords WHERE user = ?1", [&user])?;
                        let ended = service.end_all_in(tx, &UserId::from(user.clone()), "password_reset", now)?;
                        let fields = EventFields {
                            at: now,
                            user: Some(&user),
                            actor: None,
                            session: None,
                            api_token: None,
                            source: &source,
                            detail: json!({}),
                        };
                        record_in(tx, "password.reset", fields)?;
                        Ok(ended)
                    })
                    .map_err(|error| token_write_error(&refusal, error))?;
                Ok(ended)
            })
            .await?;
        self.after_end(ended);
        if let Some(to) = view.email {
            self.send_mail(self.notice_mail(MailKind::PasswordChanged, &to, Some(&view.name)));
        }
        Ok(())
    }

    /// R45 (spec 15.4): a reset token of the user `user`, made by a manager below whose role the user is (spec 6); a
    /// superuser target needs a superuser actor. The route requires step-up. With `send.send_mail` the mail goes to
    /// `send.send_to`, else to the user's address. The event `password.reset_link` records the actor and `sendTo`. The
    /// checks of the actor and the target run again inside the write (review 20, item 1). An invited user is refused
    /// there too: only R20 makes an invited user active (the ruling after Task 22). A demo user is refused there too (R10).
    ///
    /// # Errors
    ///
    /// `not_found`, `forbidden`, `conflict` (the user is invited), `demo_user_password` (409), `invalid_email`, `session_ended`, `user_disabled`,
    /// `storage`.
    pub fn password_reset_link(&self, actor: &Actor, user: &str, send: SendMail) -> AuthResult<IssuedToken> {
        self.password_reset_link_from(actor, None, user, send, &Source::default())
    }

    /// [`Auth::password_reset_link`] with the source of the request in the event, and `by`, the signed-in user who
    /// causes the write (R45, [`Auth::admin_writer`]).
    pub(crate) fn password_reset_link_from(
        &self,
        actor: &Actor,
        by: Option<ferrobase_data::User>,
        user: &str,
        send: SendMail,
        source: &Source,
    ) -> AuthResult<IssuedToken> {
        let send_to = send.send_to.as_deref().map(names::email).transpose()?;
        self.permit(actor, user, Act::ResetPassword)?;
        let view = self.user_view(user)?;
        let to = match (send.send_mail, send_to.clone()) {
            (false, _) => None,
            (true, Some(to)) => Some(to),
            (true, None) => view.email.clone(),
        };
        let (refusal, check) = checked(self, actor, user, Act::ResetPassword);
        let first = {
            let (kept, id) = (refusal.clone(), user.to_string());
            move |tx: &Transaction<'_>| {
                check(tx)?;
                // Only R20 makes an invited user active (the ruling after Task 22): R14 would set a password.
                if !crate::invite::active(tx, &id)? {
                    return Err(kept.refuse(AuthError::new("conflict", 409, "the user has not accepted the invite")));
                }
                Ok(())
            }
        };
        let kept = refusal.clone();
        let (now, settings, actor, source) = (self.timer.now_ms(), self.settings.clone(), actor.clone(), source.clone());
        let (id, sent_to, send_mail) = (user.to_string(), to.clone().unwrap_or_default(), send.send_mail);
        self.admin_write_step();
        let (_, issued) = self
            .db
            .system_write_checked_by(ferrobase_data::ActorKind::System, by, first, Vec::new(), move |tx| {
                // A reset by a manager is an admin act for a user who may have lost the account, so it changes the
                // trust in the account: each other open mail token goes (review 22, item 1; review 23, item 0), so
                // that an email change of a thief does not outlive it.
                mail_tokens::revoke_all(tx, &id)?;
                let new = NewToken { kind: MailTokenKind::Reset, user: &id, sent_to: &sent_to, new_email: None, created_by: &actor };
                let issued = mail_tokens::issue(tx, new, now, &settings).map_err(|error| kept.refuse(error))?;
                let detail = json!({"sendMail": send_mail, "sendTo": send_to});
                crate::ops::note_from(tx, "password.reset_link", Some(&id), &actor, now, detail, &source)?;
                Ok(issued)
            })
            .map_err(|error| refusal.or(error, storage))?;
        match to {
            Some(to) => {
                let name = self.name_of(user);
                self.send_mail(self.token_mail(MailKind::Reset, &to, name.as_deref(), &issued));
            }
            None if send.send_mail => self.drop_mail(None, MailKind::Reset, crate::mail::DropReason::UnknownTarget),
            None => {}
        }
        Ok(issued)
    }

    /// R15 (spec 15.4): a verification token of the caller's user, by mail to the user's address. A user with no
    /// address gets nothing.
    ///
    /// # Errors
    ///
    /// `session_ended`, `storage`.
    pub fn email_verify_request(&self, caller: &Caller) -> AuthResult<()> {
        let view = self.user_view(caller.user.as_str()).map_err(|_| session_ended())?;
        let Some(to) = view.email else {
            self.drop_mail(None, MailKind::Verify, crate::mail::DropReason::UnknownTarget);
            return Ok(());
        };
        let actor = self.actor_of(&caller.session)?.ok_or_else(session_ended)?;
        let (now, settings, id, sent_to) = (self.timer.now_ms(), self.settings.clone(), caller.user.to_string(), to.clone());
        let (_, issued) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let new = NewToken { kind: MailTokenKind::Verify, user: &id, sent_to: &sent_to, new_email: None, created_by: &actor };
                mail_tokens::issue(tx, new, now, &settings).map_err(|error| WriteError::Storage(error.message))
            })
            .map_err(storage)?;
        self.send_mail(self.token_mail(MailKind::Verify, &to, Some(&view.name), &issued));
        Ok(())
    }

    /// R16 (spec 15.4): `email_verified` of the token's user becomes true, with the event `email.verified`. A token of
    /// an address that is not the user's address now (an email change came between) is `invalid_token`.
    ///
    /// # Errors
    ///
    /// `invalid_token` (400), `storage`.
    pub fn email_verify_confirm(&self, token: &str) -> AuthResult<()> {
        self.email_verify_confirm_from(token, &Source::default())
    }

    /// [`Auth::email_verify_confirm`] with the source of the request in the event.
    pub(crate) fn email_verify_confirm_from(&self, token: &str, source: &Source) -> AuthResult<()> {
        let row = mail_tokens::peek(self, MailTokenKind::Verify, token)?;
        let set: Row = [("email_verified".to_string(), DataValue::Bool(true))].into_iter().collect();
        let (token, user, source, now) = (Zeroizing::new(token.to_string()), row.user.clone(), source.clone(), self.timer.now_ms());
        let refusal = Refusal::default();
        let kept = refusal.clone();
        self.db
            .system_write(vec![Op::Update { collection: crate::ops::users()?, id: row.user.into(), set }], move |tx| {
                let used = mail_tokens::consume(tx, MailTokenKind::Verify, &token, now).map_err(|error| kept.refuse(error))?;
                let email: Option<String> = tx.query_row("SELECT email FROM users WHERE id = ?1", [&user], |row| row.get(0))?;
                if used.user != user || email.as_deref() != Some(used.sent_to.as_str()) {
                    return Err(kept.refuse(invalid_token()));
                }
                let fields = EventFields {
                    at: now,
                    user: Some(&user),
                    actor: None,
                    session: None,
                    api_token: None,
                    source: &source,
                    detail: json!({"address": used.sent_to}),
                };
                record_in(tx, "email.verified", fields)
            })
            .map_err(|error| token_write_error(&refusal, error))?;
        Ok(())
    }

    /// R17 (spec 14.1, 15.4): a change of the caller's address to `email`, with step-up. The token row holds the new
    /// address; the link goes to the new address and a notice to the old one at once. When another account has the new
    /// address, the answer is the same: no token is made, and the mail to that address says that an account exists.
    /// The event `email.change_requested` is the same in both cases. Until R18 the old address stays.
    ///
    /// # Errors
    ///
    /// `reauth_required`, `invalid_email`, `session_ended`, `storage`.
    pub fn email_change_request(&self, caller: &Caller, email: &str) -> AuthResult<()> {
        self.email_change_request_from(caller, email, &Source::default())
    }

    /// [`Auth::email_change_request`] with the source of the request in the event.
    pub(crate) fn email_change_request_from(&self, caller: &Caller, email: &str, source: &Source) -> AuthResult<()> {
        self.require_step_up(caller)?;
        let new = names::email(email)?;
        let view = self.user_view(caller.user.as_str()).map_err(|_| session_ended())?;
        let actor = self.actor_of(&caller.session)?.ok_or_else(session_ended)?;
        let (now, settings, source) = (self.timer.now_ms(), self.settings.clone(), source.clone());
        let (id, session, old, address) = (caller.user.to_string(), caller.session.clone(), view.email.clone(), new.clone());
        let (_, issued) = self
            .db
            .system_write(Vec::new(), move |tx| {
                // The same work for a taken address as for a free one (review 22, item 5): the token is made in a
                // savepoint in both cases, and for a taken address the savepoint is rolled back, so the time of the
                // answer does not show which addresses are taken.
                let taken = address_taken(tx, &address, &id)?;
                tx.execute_batch("SAVEPOINT email_change_token")?;
                let new = NewToken {
                    kind: MailTokenKind::EmailChange,
                    user: &id,
                    sent_to: &address,
                    new_email: Some(&address),
                    created_by: &actor,
                };
                let made = mail_tokens::issue(tx, new, now, &settings).map_err(|error| WriteError::Storage(error.message))?;
                let issued = if taken {
                    tx.execute_batch("ROLLBACK TO email_change_token; RELEASE email_change_token")?;
                    None
                } else {
                    tx.execute_batch("RELEASE email_change_token")?;
                    Some(made)
                };
                let fields = EventFields {
                    at: now,
                    user: Some(&id),
                    actor: Some(&actor),
                    session: Some(&session),
                    api_token: None,
                    source: &source,
                    detail: json!({"old": old, "new": address}),
                };
                record_in(tx, "email.change_requested", fields)?;
                // The name of the holder, for the mail "an account has this address". The read runs for each
                // address, so the time of the answer does not show which addresses are taken.
                let holder: Option<String> = tx
                    .query_row(
                        "SELECT u.name FROM _credentials c JOIN users u ON u.id = c.user WHERE c.email = ?1 AND c.user <> ?2",
                        params![address, id],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok((issued, holder))
            })
            .map_err(storage)?;
        let (issued, holder) = issued;
        match issued {
            // The new address is not verified: it may not be the address of this user, so the mail has no name.
            Some(issued) => self.send_mail(self.token_mail(MailKind::EmailChange, &new, None, &issued)),
            // The reader is the holder of the taken address, never the caller: the name is the holder's.
            None => self.send_mail(self.notice_mail(MailKind::EmailInUse, &new, holder.as_deref())),
        }
        if let Some(old) = view.email {
            self.send_mail(self.notice_mail(MailKind::EmailChangeNotice, &old, Some(&view.name)));
        }
        Ok(())
    }

    /// R18 (spec 15.4): the new address of the token becomes the user's address in `users` and `_credentials`, and
    /// `email_verified` becomes true, with the event `email.changed`. The sessions stay. An address that another
    /// account took in the meantime is `invalid_token`, and nothing changes. A disabled user is refused before any write.
    /// Each other open mail token of the user goes, and the old address gets a notice (review 22, items 1 and 8).
    ///
    /// # Errors
    ///
    /// `invalid_token` (400), `user_disabled` (403), `storage`.
    pub fn email_change_confirm(&self, token: &str) -> AuthResult<()> {
        self.email_change_confirm_from(token, &Source::default())
    }

    /// [`Auth::email_change_confirm`] with the source of the request in the event.
    pub(crate) fn email_change_confirm_from(&self, token: &str, source: &Source) -> AuthResult<()> {
        let row = mail_tokens::peek(self, MailTokenKind::EmailChange, token)?;
        let new = row.new_email.clone().ok_or_else(invalid_token)?;
        let set: Row = [("email".to_string(), DataValue::Text(new.clone())), ("email_verified".to_string(), DataValue::Bool(true))]
            .into_iter()
            .collect();
        let (token, user, source, now) = (Zeroizing::new(token.to_string()), row.user.clone(), source.clone(), self.timer.now_ms());
        let mailed_user = user.clone();
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let first = disabled_check(&refusal, &user);
        let (_, old) = self
            .db
            .system_write_checked(first, vec![Op::Update { collection: crate::ops::users()?, id: row.user.into(), set }], move |tx| {
                let used = mail_tokens::consume(tx, MailTokenKind::EmailChange, &token, now).map_err(|error| kept.refuse(error))?;
                if used.user != user || address_taken(tx, &new, &user)? {
                    return Err(kept.refuse(invalid_token()));
                }
                let old: Option<String> =
                    tx.query_row("SELECT email FROM _credentials WHERE user = ?1", [&user], |row| row.get(0)).optional()?.flatten();
                tx.execute("UPDATE _credentials SET email = ?1 WHERE user = ?2", params![new, user])?;
                // The tokens of the old address go (review 22, items 1 and 2).
                mail_tokens::revoke_all(tx, &user)?;
                let fields = EventFields {
                    at: now,
                    user: Some(&user),
                    actor: None,
                    session: None,
                    api_token: None,
                    source: &source,
                    detail: json!({"old": old, "new": new}),
                };
                record_in(tx, "email.changed", fields)?;
                Ok(old)
            })
            .map_err(|error| token_write_error(&refusal, error))?;
        // The old address learns that the change is done (review 22, item 8).
        if let Some(old) = old {
            let name = self.name_of(&mailed_user);
            self.send_mail(self.notice_mail(MailKind::EmailChanged, &old, name.as_deref()));
        }
        Ok(())
    }
}
