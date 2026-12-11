//! The account routes of spec 12.1 that act on the caller's own user: R5 (sign-out everywhere), R6 and R7 (the own
//! profile), R9 and R10 (the own sessions) and R11 (the own events).
use ferrobase_data::{CollectionName, Op, Row, Value as DataValue};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    AuthError, AuthResult,
    events::{EventFields, record_in},
    service::{Actor, Auth, Caller, Request, SessionView, UserView},
    sessions::{Which, source_of, storage, user_row},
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
    /// The subject of the identity at its provider.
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
    /// `user` or `impersonation`.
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
        let (user, session) = (caller.user.to_string(), caller.session.clone());
        let found = self
            .db
            .auth_read(move |conn| {
                let Some((user_view, _)) = user_row(conn, &user)? else { return Ok(None) };
                let Some((kind, mfa, proved_at)) = conn
                    .query_row(
                        "SELECT kind, mfa_at IS NOT NULL, proved_at FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL",
                        params![session, user],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?, row.get::<_, i64>(2)?)),
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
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
                    .prepare("SELECT subject, provider, created_at FROM _oauth_identities WHERE user = ?1 ORDER BY created_at, subject")?
                    .query_map([&user], |row| Ok(IdentityView { id: row.get(0)?, provider: row.get(1)?, created_at: row.get(2)? }))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let kind = if kind == SessionKind::Impersonation.as_str() { SessionKind::Impersonation } else { SessionKind::User };
                Ok(Some(MeView {
                    user: user_view,
                    session: SessionView { id: session, kind: kind.as_str(), mfa, proved_at },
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
            .map_err(storage)?;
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
                    "SELECT id, kind, method, created_at, last_used_at, user_agent, ip, mfa_at IS NOT NULL, expires_at FROM _sessions \
                     WHERE user = ?1 AND ended_at IS NULL ORDER BY created_at DESC, id",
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
                        },
                        row.get(8)?,
                    ))
                })?
                .collect()
            })
            .map_err(storage)?;
        // An impersonation session sees only its own row (spec 21; review 10, item 6).
        let own_only = caller.kind == SessionKind::Impersonation;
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
        if self.sign_out_session(session, &actor, request)? == 0 {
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
                        detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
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
                let mut revoked = Vec::new();
                if api_tokens {
                    let tokens: Vec<(String, String, String)> = tx
                        .prepare("SELECT id, name, scopes FROM _api_tokens WHERE user = ?1 AND revoked_at IS NULL ORDER BY id")?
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
