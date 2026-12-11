//! The user, session, key, settings and event operations of spec 26.2 (decision P5): one function for each op, which
//! the control socket and the CLI call with the actor `cli` (and the admin routes of later tasks with a user). Each
//! write of `users` is a system write on the writer, with its event in the same transaction; an abort of the
//! last-superuser trigger is the code `last_superuser` ([`map_guard`]).
use std::{fmt, net::Ipv4Addr};

use ferrobase_data::{CollectionName, Op, Row, Value as DataValue, WriteError};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    account::{EventView, check_name},
    events::{EventFields, Source, record_in},
    names,
    password::UserNames,
    random,
    service::{Actor, Auth, Request, SessionAnswer, UserView},
    sessions::{Ended, Grant, NewSession, Which, storage, user_row},
    settings::OrgSettings,
};

/// The most events of one answer of `events.list`, and the count when the request names none.
pub const EVENTS_LIMIT: u32 = 1000;

/// The fields of `user.create` (spec 26.2). Exactly one of `password` and `passwordHash`; `invite` comes in Task 21.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserCreate {
    /// The id (a ULID); a new one when absent.
    #[serde(default)]
    pub id: Option<String>,
    /// The email.
    pub email: String,
    /// The shown name.
    #[serde(default)]
    pub name: Option<String>,
    /// The username.
    #[serde(default)]
    pub username: Option<String>,
    /// The role.
    pub role: String,
    /// True for a superuser.
    #[serde(default)]
    pub superuser: bool,
    /// The password, which the server hashes.
    #[serde(default)]
    pub password: Option<String>,
    /// An Argon2id PHC text, stored as it is after its check.
    #[serde(default)]
    pub password_hash: Option<String>,
    /// An invite in place of a password (Task 21).
    #[serde(default)]
    pub invite: Option<bool>,
}

impl fmt::Debug for UserCreate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserCreate").field("email", &self.email).field("role", &self.role).finish_non_exhaustive()
    }
}

impl Drop for UserCreate {
    fn drop(&mut self) {
        if let Some(password) = self.password.take() {
            drop(Zeroizing::new(password));
        }
    }
}

/// The answer of `user.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserCreated {
    /// The user.
    pub user: UserView,
    /// False when a user with this email and the same values existed already (N7).
    pub created: bool,
}

/// The filter of `events.list`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventFilter {
    /// The user: an id or an email.
    #[serde(default)]
    pub user: Option<String>,
    /// The event name.
    #[serde(default)]
    pub event: Option<String>,
    /// The earliest time, in milliseconds.
    #[serde(default)]
    pub since: Option<i64>,
    /// The most events (1 to [`EVENTS_LIMIT`]); the default is [`EVENTS_LIMIT`].
    #[serde(default)]
    pub limit: Option<u32>,
}

fn not_found() -> AuthError {
    AuthError::new("not_found", 404, "no such user")
}

fn conflict(message: &str) -> AuthError {
    AuthError::new("conflict", 409, message.to_string())
}

fn invalid_request(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// The error of a system write of `users` (spec 6): the abort `last_superuser` of the trigger becomes the code
/// `last_superuser` (409); a row that is not there is `not_found`; a row that exists is `conflict`.
pub(crate) fn map_guard(error: WriteError) -> AuthError {
    match &error {
        WriteError::NotFound { .. } => not_found(),
        WriteError::Conflict { .. } => conflict("a user with this id exists"),
        _ if error.to_string().contains("last_superuser") => {
            AuthError::new("last_superuser", 409, "the last superuser cannot lose the flag, be disabled or be deleted")
        }
        _ if error.to_string().contains("UNIQUE constraint failed") => conflict("the email or the username is in use"),
        _ => storage(error),
    }
}

/// The rule of a role (spec 5.1): `[a-z][a-z0-9_]*`, at most 32 characters.
fn check_role(role: &str) -> AuthResult<()> {
    let mut chars = role.chars();
    let first = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    if !first || role.len() > 32 || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return Err(AuthError::new("invalid_role", 422, "a role is a-z, then a-z, 0-9 and '_', at most 32 characters"));
    }
    Ok(())
}

fn users() -> AuthResult<CollectionName> {
    CollectionName::parse("users").map_err(|error| AuthError::storage(error.to_string()))
}

/// The source of an event of the CLI: no address and no user agent.
fn cli_source() -> Source {
    Source::default()
}

/// The request of a session that the CLI starts.
fn cli_request() -> Request<'static> {
    Request { ip: Ipv4Addr::LOCALHOST.into(), user_agent: "ferrobase-cli", browser: false }
}

/// Writes one event of `actor` about `user` in `tx`.
fn note(tx: &Transaction<'_>, event: &str, user: Option<&str>, actor: &Actor, now: i64, detail: Value) -> Result<(), WriteError> {
    let source = cli_source();
    let fields = EventFields { at: now, user, actor: Some(actor), session: None, api_token: None, source: &source, detail };
    record_in(tx, event, fields)
}

impl Auth {
    /// The id of the user that `user` names: an id, or an email in any spelling (spec 26.2).
    ///
    /// # Errors
    ///
    /// `not_found`, `storage`.
    pub fn resolve_user(&self, user: &str) -> AuthResult<String> {
        let (text, email) = (user.to_string(), names::email(user).ok());
        let found: Option<String> = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT id FROM users WHERE id = ?1 OR (?2 IS NOT NULL AND email = ?2) LIMIT 1",
                    params![text, email],
                    |row| row.get(0),
                )
                .optional()
            })
            .map_err(storage)?;
        found.ok_or_else(not_found)
    }

    /// The view of the user `id`.
    fn user_view(&self, id: &str) -> AuthResult<UserView> {
        let id = id.to_string();
        let found = self.db.auth_read(move |conn| user_row(conn, &id)).map_err(storage)?;
        found.map(|(view, _)| view).ok_or_else(not_found)
    }

    /// Ends each session of `user` and each session that one of them started, and the user's pending steps, in `tx`.
    fn end_all_in(&self, tx: &Transaction<'_>, user: &ferrobase_data::UserId, reason: &str, now: i64) -> Result<Ended, WriteError> {
        let mut ended = self.ended_in(tx, Which::AllOf(user), reason, now)?;
        let started: Vec<String> = ended.iter().map(|session| session.id.clone()).collect();
        for id in started {
            ended.extend(self.ended_in(tx, Which::StartedBy(&id), reason, now)?);
        }
        tx.execute("DELETE FROM _pending WHERE user = ?1", [user.as_str()])?;
        Ok(ended)
    }

    /// One change of `field` of `users` to `value`, with its event (`old` and `new` in the detail), and the end of the
    /// sessions when `end` is a reason. Returns the view and the count of the sessions that ended.
    fn change_user(
        &self,
        actor: &Actor,
        user: &str,
        field: &'static str,
        value: DataValue,
        event: &'static str,
        end: Option<&'static str>,
    ) -> AuthResult<(UserView, usize)> {
        let auth = self.arc()?;
        let id = self.resolve_user(user)?;
        let old = {
            let id = id.clone();
            let sql = match field {
                "role" => "SELECT json_quote(role) FROM users WHERE id = ?1",
                "superuser" => "SELECT json(CASE superuser WHEN 1 THEN 'true' ELSE 'false' END) FROM users WHERE id = ?1",
                _ => "SELECT json(CASE disabled WHEN 1 THEN 'true' ELSE 'false' END) FROM users WHERE id = ?1",
            };
            let text: String = self.db.auth_read(move |conn| conn.query_row(sql, [id], |row| row.get(0))).map_err(storage)?;
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null)
        };
        let new = match &value {
            DataValue::Text(text) => Value::from(text.clone()),
            DataValue::Bool(on) => Value::from(*on),
            _ => Value::Null,
        };
        let set: Row = [(field.to_string(), value)].into_iter().collect();
        let (now, actor, target) = (self.timer.now_ms(), actor.clone(), id.clone());
        let (_, ended) = self
            .db
            .system_write(vec![Op::Update { collection: users()?, id: id.clone().into(), set }], move |tx| {
                let ended = match end {
                    Some(reason) => auth.end_all_in(tx, &ferrobase_data::UserId::from(target.clone()), reason, now)?,
                    None => Vec::new(),
                };
                let detail = if event == "user.disabled" || event == "user.enabled" { json!({}) } else { json!({"old": old, "new": new}) };
                note(tx, event, Some(&target), &actor, now, detail)?;
                Ok(ended)
            })
            .map_err(map_guard)?;
        let count = ended.len();
        self.after_end(ended);
        Ok((self.user_view(&id)?, count))
    }
}

/// `user.create` (spec 26.2, 26.3): a user with a password (hashed here) or an imported Argon2id PHC text. It is
/// idempotent (N7): a user with this email and the same values is success with `created: false`; other values are
/// `conflict`, with no change. The first superuser writes `setup.completed`.
///
/// # Errors
///
/// `invalid_request` (no or two password fields, `invite`, an id that is not a ULID, a hash that fails its check, a
/// bad name), `invalid_email`, `invalid_username`, `invalid_role`, `weak_password`, `conflict`, `busy`, `storage`.
pub async fn user_create(auth: &Auth, actor: &Actor, args: UserCreate) -> AuthResult<UserCreated> {
    let email = names::email(&args.email)?;
    let username = args.username.as_deref().map(names::username).transpose()?;
    if let Some(name) = &args.name {
        check_name(name)?;
    }
    check_role(&args.role)?;
    if args.invite.is_some() {
        return Err(invalid_request("an invite comes with a later version: give password or passwordHash"));
    }
    if let Some(id) = &args.id
        && !ferrobase_data::is_ulid(id)
    {
        return Err(invalid_request("id must be a ULID"));
    }
    // N7: the same values again is success, other values are `conflict`.
    let existing: Option<(String, String, Option<String>, String, bool)> = {
        let (email, id) = (email.clone(), args.id.clone());
        auth.db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT id, name, username, role, superuser FROM users WHERE email = ?1 OR id IS ?2 ORDER BY email = ?1 DESC LIMIT 1",
                    params![email, id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
                .optional()
            })
            .map_err(storage)?
    };
    if let Some((id, name, found_username, role, superuser)) = existing {
        let view = auth.user_view(&id)?;
        let same = view.email.as_deref() == Some(email.as_str())
            && args.id.as_ref().is_none_or(|given| *given == id)
            && args.name.as_ref().is_none_or(|given| *given == name)
            && username == found_username
            && args.role == role
            && args.superuser == superuser;
        if same {
            return Ok(UserCreated { user: view, created: false });
        }
        return Err(conflict("a user with this email or id has other values"));
    }
    let phc = match (args.password.as_deref(), args.password_hash.as_deref()) {
        (Some(password), None) => {
            let names = UserNames { email: Some(&email), username: username.as_deref(), name: args.name.as_deref().unwrap_or("") };
            auth.hasher.check_rules(password, &names)?;
            auth.hasher.hash(password).await?
        }
        (None, Some(phc)) => {
            auth.hasher.check_phc(phc)?;
            phc.to_string()
        }
        _ => return Err(invalid_request("give exactly one of password and passwordHash")),
    };
    let now = auth.timer.now_ms();
    let id = match &args.id {
        Some(id) => id.clone(),
        None => random::ulid(now)?,
    };
    let mut row: Row = [
        ("id".to_string(), DataValue::Text(id.clone())),
        ("email".to_string(), DataValue::Text(email.clone())),
        ("username".to_string(), username.clone().map_or(DataValue::Null, DataValue::Text)),
        ("role".to_string(), DataValue::Text(args.role.clone())),
        ("superuser".to_string(), DataValue::Bool(args.superuser)),
        ("disabled".to_string(), DataValue::Bool(false)),
    ]
    .into_iter()
    .collect();
    if let Some(name) = &args.name {
        row.insert("name".to_string(), DataValue::Text(name.clone()));
    }
    let (actor, superuser, target) = (actor.clone(), args.superuser, id.clone());
    auth.blocking(move |auth| {
        auth.db
            .system_write(vec![Op::Insert { collection: users()?, row }], move |tx| {
                tx.execute(
                    "INSERT INTO _credentials (user, email, username, password, password_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![target, email, username, phc, now],
                )?;
                note(tx, "password.set", Some(&target), &actor, now, json!({}))?;
                if superuser {
                    let others: i64 =
                        tx.query_row("SELECT count(*) FROM users WHERE superuser = 1 AND id <> ?1", [&target], |row| row.get(0))?;
                    if others == 0 {
                        note(tx, "setup.completed", Some(&target), &actor, now, json!({"path": "cli"}))?;
                    }
                }
                Ok(())
            })
            .map_err(map_guard)?;
        Ok(())
    })
    .await?;
    Ok(UserCreated { user: auth.user_view(&id)?, created: true })
}

/// `user.set_password`: the password rules, a new hash, and the end of each session and pending step of the user, with
/// the event `password.set`. Returns the count of the sessions that ended.
///
/// # Errors
///
/// `not_found`, `weak_password`, `invalid_request`, `busy`, `storage`.
pub async fn user_set_password(auth: &Auth, actor: &Actor, user: &str, password: &str) -> AuthResult<usize> {
    let id = auth.resolve_user(user)?;
    let view = auth.user_view(&id)?;
    let names = UserNames { email: view.email.as_deref(), username: view.username.as_deref(), name: &view.name };
    auth.hasher.check_rules(password, &names)?;
    let phc = auth.hasher.hash(password).await?;
    let actor = actor.clone();
    let ended = auth
        .blocking(move |auth| {
            let service = auth.arc()?;
            let now = auth.timer.now_ms();
            let (_, ended) = auth
                .db
                .system_write(Vec::new(), move |tx| {
                    tx.execute(
                        "INSERT INTO _credentials (user, email, username, password, password_at) VALUES (?1, ?2, ?3, ?4, ?5) \
                         ON CONFLICT (user) DO UPDATE SET password = excluded.password, password_at = excluded.password_at",
                        params![id, view.email, view.username, phc, now],
                    )?;
                    let ended = service.end_all_in(tx, &ferrobase_data::UserId::from(id.clone()), "password_set", now)?;
                    note(tx, "password.set", Some(&id), &actor, now, json!({}))?;
                    Ok(ended)
                })
                .map_err(map_guard)?;
            Ok(ended)
        })
        .await?;
    let count = ended.len();
    auth.after_end(ended);
    Ok(count)
}

/// `user.set_role`, with the event `user.role_changed`. The sessions stay (spec 29a).
///
/// # Errors
///
/// `invalid_role`, `not_found`, `storage`.
pub fn user_set_role(auth: &Auth, actor: &Actor, user: &str, role: &str) -> AuthResult<UserView> {
    check_role(role)?;
    auth.change_user(actor, user, "role", DataValue::Text(role.to_string()), "user.role_changed", None).map(|(view, _)| view)
}

/// `user.set_superuser`, with the event `user.superuser_changed`.
///
/// # Errors
///
/// `not_found`, `last_superuser`, `storage`.
pub fn user_set_superuser(auth: &Auth, actor: &Actor, user: &str, on: bool) -> AuthResult<UserView> {
    auth.change_user(actor, user, "superuser", DataValue::Bool(on), "user.superuser_changed", None).map(|(view, _)| view)
}

/// `user.disable` and `user.enable`: a disable ends each session and pending step of the user (spec 29a). Returns the
/// view and the count of the sessions that ended.
///
/// # Errors
///
/// `not_found`, `last_superuser`, `storage`.
pub fn user_set_disabled(auth: &Auth, actor: &Actor, user: &str, disabled: bool) -> AuthResult<(UserView, usize)> {
    if disabled {
        auth.change_user(actor, user, "disabled", DataValue::Bool(true), "user.disabled", Some("disabled"))
    } else {
        auth.change_user(actor, user, "disabled", DataValue::Bool(false), "user.enabled", None)
    }
}

/// `user.delete`: a system delete of the `users` row. The trigger takes the private rows and the refresh secrets; this
/// op ends the sessions in the same transaction, so each access token of the user fails at once (spec 29a).
///
/// # Errors
///
/// `not_found`, `last_superuser`, `storage`.
pub fn user_delete(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<()> {
    let service = auth.arc()?;
    let id = auth.resolve_user(user)?;
    let email = auth.user_view(&id)?.email;
    let (now, actor, target) = (auth.timer.now_ms(), actor.clone(), id.clone());
    let (_, ended) = auth
        .db
        .system_write(vec![Op::Delete { collection: users()?, id: id.into() }], move |tx| {
            let ended = service.end_all_in(tx, &ferrobase_data::UserId::from(target.clone()), "deleted", now)?;
            note(tx, "user.deleted", Some(&target), &actor, now, json!({"email": email}))?;
            Ok(ended)
        })
        .map_err(map_guard)?;
    auth.after_end(ended);
    Ok(())
}

/// `user.end_sessions`: each session and pending step of the user ends, with the event `sign_out.all`. Returns the
/// count.
///
/// # Errors
///
/// `not_found`, `storage`.
pub fn user_end_sessions(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<usize> {
    let service = auth.arc()?;
    let id = auth.resolve_user(user)?;
    let (now, actor) = (auth.timer.now_ms(), actor.clone());
    let (_, ended) = auth
        .db
        .system_write(Vec::new(), move |tx| {
            let ended = service.end_all_in(tx, &ferrobase_data::UserId::from(id.clone()), "sign_out_all", now)?;
            note(tx, "sign_out.all", Some(&id), &actor, now, json!({"apiTokens": false}))?;
            Ok(ended)
        })
        .map_err(storage)?;
    let count = ended.len();
    auth.after_end(ended);
    Ok(count)
}

/// `session.token` (`ferrobase auth token`): a session with the method `cli` and the event `token.cli`. The answer
/// has the refresh token only with `refresh`.
///
/// # Errors
///
/// `not_found`, `user_disabled`, `storage`.
pub fn session_token(auth: &Auth, actor: &Actor, user: &str, refresh: bool) -> AuthResult<SessionAnswer> {
    let id = ferrobase_data::UserId::from(auth.resolve_user(user)?);
    let request = cli_request();
    let new = NewSession { user: &id, kind: SessionKind::User, method: "cli", mfa: false, request: &request, actor: Some(actor) };
    let mut answer =
        auth.start_session(Grant::Cli, new).map_err(|error| if error.code == "invalid_credentials" { not_found() } else { error })?;
    if !refresh {
        answer.refresh_token = None;
    }
    Ok(answer)
}

/// `key.rotate`: a new signing key (spec 10), with the event `key.rotated`. Returns the new `kid`.
///
/// # Errors
///
/// `storage`.
pub fn key_rotate(auth: &Auth, actor: &Actor) -> AuthResult<String> {
    let kid = auth.keys.rotate(&auth.db, &auth.master)?;
    let (now, actor, detail) = (auth.timer.now_ms(), actor.clone(), json!({"kid": kid}));
    auth.db.system_write(Vec::new(), move |tx| note(tx, "key.rotated", None, &actor, now, detail)).map_err(storage)?;
    Ok(kid)
}

/// `events.list`: the rows of `_auth_events` that the filter takes, newest first.
///
/// # Errors
///
/// `invalid_request` for a limit out of range, `storage`.
pub fn events_list(auth: &Auth, filter: EventFilter) -> AuthResult<Vec<EventView>> {
    let limit = filter.limit.unwrap_or(EVENTS_LIMIT);
    if !(1..=EVENTS_LIMIT).contains(&limit) {
        return Err(invalid_request(format!("limit must be 1 to {EVENTS_LIMIT}")));
    }
    // A user that is gone keeps its events: its id is taken as it is.
    let user = filter.user.map(|user| auth.resolve_user(&user).unwrap_or(user));
    let (event, since) = (filter.event, filter.since);
    auth.db
        .auth_read(move |conn| {
            conn.prepare(
                "SELECT id, at, event, actor, session, api_token, ip, user_agent, detail FROM _auth_events \
                 WHERE (?1 IS NULL OR user = ?1) AND (?2 IS NULL OR event = ?2) AND (?3 IS NULL OR at >= ?3) \
                 ORDER BY id DESC LIMIT ?4",
            )?
            .query_map(params![user, event, since, i64::from(limit)], |row| {
                let detail: String = row.get(8)?;
                Ok(EventView {
                    id: row.get(0)?,
                    at: row.get(1)?,
                    event: row.get(2)?,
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
        .map_err(storage)
}

/// `settings.get`: the org settings (spec 24.2).
///
/// # Errors
///
/// `storage`.
pub fn settings_get(auth: &Auth) -> AuthResult<Value> {
    Ok(json!({"requireMfa": OrgSettings::require_mfa(&auth.db)?}))
}

/// `settings.set`: one org setting, with its event (`mfa.required_changed` for `requireMfa`). It has effect at once.
///
/// # Errors
///
/// `invalid_request` for an unknown key or a value of another type, `storage`.
pub fn settings_set(auth: &Auth, actor: &Actor, key: &str, value: Value) -> AuthResult<Value> {
    if key != "requireMfa" {
        return Err(invalid_request("the org settings are: requireMfa"));
    }
    if !value.is_boolean() {
        return Err(invalid_request("requireMfa is true or false"));
    }
    let (now, actor, stored) = (auth.timer.now_ms(), actor.clone(), value.clone());
    auth.db
        .system_write(Vec::new(), move |tx| {
            OrgSettings::set(tx, "requireMfa", &stored, now).map_err(|error| WriteError::Storage(error.message))?;
            note(tx, "mfa.required_changed", None, &actor, now, json!({"value": stored}))
        })
        .map_err(storage)?;
    Ok(json!({"key": key, "value": value}))
}
