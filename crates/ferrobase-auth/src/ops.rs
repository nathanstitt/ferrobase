//! The user, session, key, settings and event operations of spec 26.2 (decision P5): one function for each op, which
//! the control socket and the CLI call with the actor `cli` (and the admin routes of later tasks with a user). Each
//! write of `users` is a system write on the writer, with its event in the same transaction; an abort of the
//! last-superuser trigger is the code `last_superuser` (`map_guard`).
use std::{
    collections::BTreeMap,
    fmt,
    net::Ipv4Addr,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use ferrobase_data::{
    Clock, CollectionName, Database, Op, Row, SeatActor, SeatCause, SeatKind, User, UserId, Value as DataValue, WriteError,
};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    account::{EventView, check_name},
    app_passwords::BasicProtocol,
    events::{EventFields, Source, record_in},
    invite::{InviteAnswer, InviteArgs, SendMail},
    manage::{Act, Refusal, actor_in, allow, check_in},
    names,
    operator::{OperatorEvent, OperatorGroup, record_operator_in},
    operator_settings::{WriteNeed, refuse_limited_session, require},
    package_sessions::demo_role_check_in,
    password::{UserNames, Verified},
    random,
    secrets::{MasterKey, PackageWrapped},
    service::{Actor, Auth, Caller, Request, SessionAnswer, UserView},
    sessions::{Ended, Grant, NewSession, Which, storage, user_row},
    settings::OrgSettings,
};

/// The most events of one answer of `events.list`, and the count when the request names none.
pub const EVENTS_LIMIT: u32 = 1000;

/// The error code of a rotation with `--to-env` that committed, and whose marker in place of `secret.key` cannot be
/// written (review 13, item 3): the data needs the new key, which the caller holds.
pub const KEY_MARKER_FAILED: &str = "key_marker_failed";

/// The fields of `user.create` (spec 26.2). Exactly one of `password`, `passwordHash` and `invite: true`.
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
    /// An invite in place of a password: the user gets an invite token and no password (spec 16.1).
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
    /// The invite token of `invite: true` (spec 26.2): a new user's, or a new one of a user who has not accepted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite: Option<InviteAnswer>,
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

/// `not_found` (404): no such user, or a deleted one (spec 6a, ruling 5).
pub(crate) fn not_found() -> AuthError {
    AuthError::new("not_found", 404, "no such user")
}

fn conflict(message: &str) -> AuthError {
    AuthError::new("conflict", 409, message.to_string())
}

fn invalid_request(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// `not_allowed` (403) for a package actor (plan mail-1b, ruling 7; item M5): a package changes no setting, no key and
/// no provider. Each other actor passes; the op has its own check of a user actor.
pub(crate) fn no_package(actor: &Actor) -> AuthResult<()> {
    match actor {
        Actor::Package { .. } => Err(AuthError::new("not_allowed", 403, "a package cannot do this")),
        Actor::User { .. } | Actor::Cli { .. } | Actor::System => Ok(()),
    }
}

/// `last_owner` (409): the write would leave no enabled, accepted user of the owner role `auth.firstRole`.
pub(crate) fn last_owner() -> AuthError {
    AuthError::new("last_owner", 409, "the last owner cannot be disabled, get another role or be deleted")
}

/// The error of a system write of `users` (spec 6): the abort `last_superuser` of the trigger becomes the code
/// `last_superuser` (409); a row that is not there is `not_found`; a row that exists is `conflict`. The aborts of spec
/// 6a become `user_deleted` (409) and `user_delete_refused` (403). The offboard of a user delete (plan offboard, D3, C3):
/// a refusal of a package is `offboard_refused` (409) with the detail `{package, reason, message}`, a failure is
/// `offboard_failed` (500) with the detail `{package}` and no cause, and a unique clash of the reassign is `conflict` with
/// the detail `{field, index, package}`. A delete whose changes, those of an offboard step too, go over
/// `writes.maxChangeBytes` is `write_too_large` (413; ruling 26, G226). A delete of a `users` row that a relation of
/// `onDelete` restrict blocks is `user_referenced` (409) with the detail `{id}`.
pub(crate) fn map_guard(error: WriteError) -> AuthError {
    // First: the app's message of a seat refusal is free text, which the text matches below must not read.
    if let Some(seat) = seat_error(&error) {
        return seat;
    }
    match &error {
        // Before the matches on the text: the message of a package is its own text.
        WriteError::Offboard { package, refusal: Some((reason, message)) } => AuthError::new("offboard_refused", 409, error.to_string())
            .with_detail(json!({
                "package": package.as_str(),
                "reason": reason,
                "message": message,
            })),
        WriteError::Offboard { package, refusal: None } => {
            AuthError::new("offboard_failed", 500, error.to_string()).with_detail(json!({"package": package.as_str()}))
        }
        WriteError::ReassignConflict { field, index, package } => conflict("a reassign of the user delete clashes with a unique index")
            .with_detail(json!({
                "field": field,
                "index": index,
                "package": package,
            })),
        // SQLite does not name the table or the field of the restrict relation, so the message cannot name them.
        WriteError::Referenced { collection, id } if users().is_ok_and(|users| *collection == users) => AuthError::new(
            "user_referenced",
            409,
            "the user cannot be removed: a row of another collection points to it with a relation of onDelete restrict; delete or change that row first",
        )
        .with_detail(json!({"id": id})),
        WriteError::NotFound { .. } => not_found(),
        WriteError::Conflict { .. } => conflict("a user with this id exists"),
        // A user delete cascades, and its offboard moves rows.
        WriteError::TooLarge { .. } => AuthError::new("write_too_large", 413, error.to_string()),
        _ if error.to_string().contains("last_superuser") => {
            AuthError::new("last_superuser", 409, "the last superuser cannot lose the flag, be disabled or be deleted")
        }
        // The abort of the triggers `users_last_owner_*` (plan mail-1b, ruling R19).
        _ if error.to_string().contains("last_owner") => last_owner(),
        // The aborts of the triggers `users_deleted_final` and `users_no_raw_delete` (spec 6a).
        _ if error.to_string().contains("user_deleted") => {
            AuthError::new("user_deleted", 409, "the user is deleted: only the name of the row can change")
        }
        _ if error.to_string().contains("user_delete_refused") => {
            AuthError::new("user_delete_refused", 403, "a user is deleted only by the delete of auth")
        }
        _ if error.to_string().contains("UNIQUE constraint failed") => conflict("the email or the username is in use"),
        _ => storage(error),
    }
}

/// The auth error of a seat error of the data layer (gap G62), else `None`: `seat_refused` (402) with the app's message,
/// which the data layer caps, and `seat_check_failed` (503) when the seat rule could not be checked.
pub(crate) fn seat_error(error: &WriteError) -> Option<AuthError> {
    match error {
        WriteError::SeatRefused { message } => Some(AuthError::new("seat_refused", 402, message.clone())),
        WriteError::SeatCheckFailed => Some(AuthError::new("seat_check_failed", 503, error.to_string())),
        _ => None,
    }
}

/// The error of a system write that only maps a seat error ([`seat_error`]); each other error is `storage`.
pub(crate) fn storage_or_seat(error: WriteError) -> AuthError {
    seat_error(&error).unwrap_or_else(|| storage(error))
}

/// The cause of the seat check of an update of `users` by `actor`. The data layer gives an update its kind from the
/// change (`enable`, `role`, `superuser`) and ignores the kind of the cause, so the kind here is only a placeholder.
fn update_cause(actor: &Actor) -> SeatCause {
    seat_cause(actor, SeatKind::Create)
}

/// The cause of the seat check of a system write of `users` by `actor`: `kind` is the kind of an insert. An update
/// uses [`update_cause`].
pub(crate) fn seat_cause(actor: &Actor, kind: SeatKind) -> SeatCause {
    let actor = match actor {
        Actor::User { id, .. } => SeatActor::User(id.clone()),
        Actor::Cli { .. } => SeatActor::Cli,
        Actor::System => SeatActor::System,
        // The name of a registered package always parses; the actor only informs the hook, so a name that does not
        // parse is the system and refuses nothing by itself.
        Actor::Package { name } => ferrobase_data::PackageName::parse(name).map_or(SeatActor::System, SeatActor::Package),
    };
    SeatCause { kind, actor }
}

/// The `first` of a seated system write with no check before its ops.
pub(crate) fn no_check(_: &Transaction<'_>) -> Result<(), WriteError> {
    Ok(())
}

/// The check of `act` of `actor` on the user `target` inside a write ([`check_in`], review 20, item 1), for
/// [`Database::system_write_checked`], and the refusal that keeps its error.
pub(crate) fn checked(
    auth: &Auth,
    actor: &Actor,
    target: &str,
    act: Act<'static>,
) -> (Refusal, impl FnOnce(&Transaction<'_>) -> Result<(), WriteError> + Send + 'static) {
    let refusal = Refusal::default();
    let (settings, actor, target, kept) = (auth.settings.clone(), actor.clone(), target.to_string(), refusal.clone());
    let timer = auth.timer.clone();
    // A password that another person sets for a demo user is refused (the package-sessions design, R10).
    let password = matches!(act, Act::ResetPassword);
    let first = move |tx: &Transaction<'_>| {
        check_in(&settings, tx, &actor, Some(&target), &[act], timer.now_ms())
            .and_then(|()| if password { crate::package_sessions::demo_password_check_in(tx, &target) } else { Ok(()) })
            .map_err(|error| kept.refuse(error))
    };
    (refusal, first)
}

/// The code of the refusal of a disable whose target another write disabled first. It never leaves this module: the
/// op answers that it changed nothing.
const ALREADY_DISABLED: &str = "already_disabled";

/// The most characters of the reason of a disable (plan mail-1b, ruling 8).
const REASON_CHARS: usize = 200;

/// The check of a disable of `target` inside its write, before the write: a target that another write disabled after
/// the first read is [`ALREADY_DISABLED`]. The last-owner rule is the trigger `users_last_owner_update` (plan mail-1b,
/// ruling R19), the guard of record on each path; the write maps its abort to `last_owner` ([`map_guard`]).
fn disable_check_in(tx: &Transaction<'_>, target: &str) -> AuthResult<()> {
    let disabled: Option<bool> =
        tx.query_row("SELECT disabled FROM users WHERE id = ?1", [target], |row| row.get(0)).optional().map_err(storage)?;
    match disabled {
        Some(true) => Err(AuthError::new(ALREADY_DISABLED, 409, "the user is disabled already")),
        // No row is `not_found` from the write itself.
        Some(false) | None => Ok(()),
    }
}

/// The format characters of Unicode (general category Cf, Unicode 15.1): the bidirectional controls, the zero-width
/// characters, the soft hyphen, the tags. A reason with one can show other text than it holds (item M6).
const FORMAT_CHARS: &[(char, char)] = &[
    ('\u{00AD}', '\u{00AD}'),
    ('\u{0600}', '\u{0605}'),
    ('\u{061C}', '\u{061C}'),
    ('\u{06DD}', '\u{06DD}'),
    ('\u{070F}', '\u{070F}'),
    ('\u{0890}', '\u{0891}'),
    ('\u{08E2}', '\u{08E2}'),
    ('\u{180E}', '\u{180E}'),
    ('\u{200B}', '\u{200F}'),
    ('\u{202A}', '\u{202E}'),
    ('\u{2060}', '\u{2064}'),
    ('\u{2066}', '\u{206F}'),
    ('\u{FEFF}', '\u{FEFF}'),
    ('\u{FFF9}', '\u{FFFB}'),
    ('\u{110BD}', '\u{110BD}'),
    ('\u{110CD}', '\u{110CD}'),
    ('\u{13430}', '\u{1343F}'),
    ('\u{1BCA0}', '\u{1BCA3}'),
    ('\u{1D173}', '\u{1D17A}'),
    ('\u{E0001}', '\u{E0001}'),
    ('\u{E0020}', '\u{E007F}'),
];

/// True for a control character (Cc) or a format character (Cf).
pub(crate) fn is_control_or_format(c: char) -> bool {
    c.is_control() || FORMAT_CHARS.iter().any(|(first, last)| (*first..=*last).contains(&c))
}

/// The rule of the reason of a disable: 1 to [`REASON_CHARS`] characters, with no control (Cc) or format (Cf) character.
fn check_reason(reason: &str) -> AuthResult<()> {
    let count = reason.chars().count();
    if count == 0 || count > REASON_CHARS || reason.chars().any(is_control_or_format) {
        return Err(invalid_request("a reason is 1 to 200 characters, with no control or format character"));
    }
    Ok(())
}

/// The acts of an R43 patch: `change` for the name or an enable, `disable` for a disable, the role that it gives, and
/// `superuser`.
fn patch_acts(change: bool, disable: bool, role: Option<&str>, superuser: bool) -> Vec<Act<'_>> {
    let mut acts = Vec::new();
    if change {
        acts.push(Act::Change);
    }
    if disable {
        acts.push(Act::Disable);
    }
    if let Some(role) = role {
        acts.push(Act::GiveRole(role));
    }
    if superuser {
        acts.push(Act::SetSuperuser);
    }
    acts
}

/// The rule of a role (spec 5.1): `[a-z][a-z0-9_]*`, at most 32 characters, and one of `auth.roles`. Only a write of a role
/// asks it: a user who holds a role that a later setting removed still signs in and is read (`role_rank` puts it below
/// each listed role), and a change of another field of that user does not name the role.
pub(crate) fn check_role(settings: &crate::settings::AuthSettings, role: &str) -> AuthResult<()> {
    let mut chars = role.chars();
    let first = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    if !first || role.len() > 32 || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return Err(AuthError::new("invalid_role", 422, "a role is a-z, then a-z, 0-9 and '_', at most 32 characters"));
    }
    if !settings.roles.iter().any(|each| each == role) {
        return Err(AuthError::new("invalid_role", 422, format!("{role:?} is not one of auth.roles: {}", settings.roles.join(", "))));
    }
    Ok(())
}

pub(crate) fn users() -> AuthResult<CollectionName> {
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
    note_from(tx, event, user, actor, now, detail, &cli_source())
}

/// [`note`] with the source of a request. A user actor's event also names the actor's session, or its API token.
pub(crate) fn note_from(
    tx: &Transaction<'_>,
    event: &str,
    user: Option<&str>,
    actor: &Actor,
    now: i64,
    detail: Value,
    source: &Source,
) -> Result<(), WriteError> {
    let (session, api_token) = match actor {
        Actor::User { session, api_token: false, .. } => (Some(session.as_str()), None),
        Actor::User { session, api_token: true, .. } => (None, Some(session.as_str())),
        Actor::Cli { .. } | Actor::System | Actor::Package { .. } => (None, None),
    };
    let fields = EventFields { at: now, user, actor: Some(actor), session, api_token, source, detail };
    record_in(tx, event, fields)
}

impl Auth {
    /// The id of the user that `user` names: an id, or an email in any spelling (spec 26.2). A deleted row is not found,
    /// by its id or by an address (spec 6a, ruling 5).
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
                    "SELECT id FROM users WHERE deleted = 0 AND (id = ?1 OR (?2 IS NOT NULL AND email = ?2)) LIMIT 1",
                    params![text, email],
                    |row| row.get(0),
                )
                .optional()
            })
            .map_err(storage)?;
        found.ok_or_else(not_found)
    }

    /// The view of the user `id`.
    ///
    /// # Errors
    ///
    /// `not_found`, `storage`.
    pub fn user_view(&self, id: &str) -> AuthResult<UserView> {
        let id = id.to_string();
        let found = self.db.auth_read(move |conn| user_row(conn, &id)).map_err(storage)?;
        found.map(|(view, _)| view).ok_or_else(not_found)
    }

    /// True when the row `id` is there and in the state "deleted" (spec 6a): the seeds purge such a row before they make
    /// the user again with its id. No row is false. For the seeds only: no route, socket op or CLI command calls it.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn user_is_deleted(&self, id: &str) -> AuthResult<bool> {
        let id = id.to_string();
        let deleted: Option<bool> = self
            .db
            .auth_read(move |conn| conn.query_row("SELECT deleted FROM users WHERE id = ?1", [id], |row| row.get(0)).optional())
            .map_err(storage)?;
        Ok(deleted == Some(true))
    }

    /// Ends each session of `user` and each session that one of them started, and the user's pending steps, in `tx`.
    pub(crate) fn end_all_in(
        &self,
        tx: &Transaction<'_>,
        user: &ferrobase_data::UserId,
        reason: &str,
        now: i64,
    ) -> Result<Ended, WriteError> {
        let mut ended = self.ended_in(tx, Which::AllOf(user), reason, now)?;
        let started: Vec<String> = ended.iter().map(|session| session.id.clone()).collect();
        for id in started {
            ended.extend(self.ended_in(tx, Which::StartedBy(&id), reason, now)?);
        }
        tx.execute("DELETE FROM _pending WHERE user = ?1", [user.as_str()])?;
        Ok(ended)
    }

    /// Ends, in `tx`, the sessions of `user` and the impersonation sessions that `user` started whose session sequence
    /// number is at most `upto`, and each session that one of them started: the sessions that existed at a disable that
    /// is applied after a re-enable (review 16, item 6). A later session of the user stays: the sequence never goes back,
    /// as a row number can (the ruling after Task 17).
    pub(crate) fn end_older_in(
        &self,
        tx: &Transaction<'_>,
        user: &ferrobase_data::UserId,
        upto: i64,
        reason: &str,
        now: i64,
    ) -> Result<Ended, WriteError> {
        let older: Vec<String> = tx
            .prepare(
                "SELECT id FROM _sessions WHERE (user = ?1 OR (actor = ?1 AND kind = 'impersonation')) AND seq <= ?2 \
                 AND ended_at IS NULL",
            )?
            .query_map(rusqlite::params![user.as_str(), upto], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut ended = Vec::new();
        for id in older {
            let now_ended = self.ended_in(tx, Which::One(&id), reason, now)?;
            let started: Vec<String> = now_ended.iter().map(|session| session.id.clone()).collect();
            ended.extend(now_ended);
            for started_id in started {
                ended.extend(self.ended_in(tx, Which::StartedBy(&started_id), reason, now)?);
            }
        }
        Ok(ended)
    }

    /// The change of `patch` to the user `id` (R43 and the CLI ops), in one system write of `users`: the check of the
    /// actor for each field ([`allow`]), then each field that changes, with its event (`old` and
    /// `new` in the detail; none for `disabled`), and the end of the sessions when `disabled` becomes true. A field that
    /// has its value already writes nothing. Returns the view and the count of the sessions that ended.
    ///
    /// A disable of the last enabled user of the owner role `auth.firstRole` is `last_owner` (plan mail-1b, ruling 8),
    /// checked inside the write. An enable, a role change or a superuser grant runs the app's seat check in the write,
    /// with `actor` as the actor: a refusal is `seat_refused` (402), a failed check `seat_check_failed` (503).
    ///
    /// `by` is the signed-in user who causes the write (R43, [`Auth::admin_writer`]): its `after` hooks and its audit
    /// rows name that user. `None` for the CLI and each other path.
    pub(crate) fn update_user(
        &self,
        actor: &Actor,
        by: Option<User>,
        id: &str,
        patch: &UserPatch,
        source: &Source,
    ) -> AuthResult<(UserView, usize)> {
        self.update_user_with(actor, by, id, patch, source, None).map(|(view, ended, _)| (view, ended))
    }

    /// [`Auth::update_user`] with the reason of a disable in the detail of its event (`{"reason"}`), and true when the
    /// write changed a field.
    fn update_user_with(
        &self,
        actor: &Actor,
        by: Option<User>,
        id: &str,
        patch: &UserPatch,
        source: &Source,
        reason: Option<&str>,
    ) -> AuthResult<(UserView, usize, bool)> {
        let others = patch.name.is_some() || patch.role.is_some() || patch.disabled.is_some() || patch.superuser.is_some();
        if let Some(marker) = &patch.demo_package {
            // The marker is its own write with its own events (R10), so a patch with it has no other field.
            if others {
                return Err(invalid_request("demoPackage is the one field of its patch"));
            }
            let package = marker
                .as_deref()
                .map(ferrobase_data::PackageName::parse)
                .transpose()
                .map_err(|_| invalid_request("demoPackage is a package name or null"))?;
            let ended = self.set_demo_package_from(actor, id, package.as_ref(), source)?;
            return Ok((self.user_view(id)?, ended.unwrap_or(0), ended.is_some()));
        }
        if !others {
            return Err(invalid_request("give at least one of name, role, disabled, superuser and demoPackage"));
        }
        if let Some(name) = &patch.name {
            check_name(name)?;
        }
        if let Some(role) = &patch.role {
            check_role(&self.settings, role)?;
        }
        // The acts of the patch, checked here and again inside the write (review 20, item 1).
        let given_role = patch.role.clone();
        let change = patch.name.is_some() || patch.disabled == Some(false);
        let (disabling, set_superuser) = (patch.disabled == Some(true), patch.superuser.is_some());
        let granting_superuser = patch.superuser == Some(true);
        // For each actor: a deleted row is `not_found` (spec 6a, ruling 5), also for a patch that would change nothing,
        // such as a disable of the row that a delete disabled.
        let target = self.target_row(id)?;
        match actor {
            Actor::User { .. } => {
                for act in patch_acts(change, disabling, given_role.as_deref(), set_superuser) {
                    allow(&self.settings, actor, Some(&target), act)?;
                }
            }
            Actor::Package { .. } => {
                for act in patch_acts(change, disabling, given_role.as_deref(), set_superuser) {
                    allow(&self.settings, actor, None, act)?;
                }
            }
            Actor::Cli { .. } | Actor::System => {}
        }
        let auth = self.arc()?;
        let (old, old_disabled) = {
            let id = id.to_string();
            self.db.auth_read(move |conn| user_row(conn, &id)).map_err(storage)?.ok_or_else(not_found)?
        };
        let mut set = Row::new();
        let mut notes: Vec<(&'static str, Value)> = Vec::new();
        if let Some(name) = patch.name.as_ref().filter(|name| **name != old.name) {
            set.insert("name".into(), DataValue::Text(name.clone()));
            notes.push(("user.renamed", json!({"old": old.name, "new": name})));
        }
        if let Some(role) = patch.role.as_ref().filter(|role| **role != old.role) {
            set.insert("role".into(), DataValue::Text(role.clone()));
            notes.push(("user.role_changed", json!({"old": old.role, "new": role})));
        }
        if let Some(on) = patch.superuser.filter(|on| *on != old.superuser) {
            set.insert("superuser".into(), DataValue::Bool(on));
            notes.push(("user.superuser_changed", json!({"old": old.superuser, "new": on})));
        }
        // A role change, a superuser removal and a disable change the trust in the account: their triggers delete each
        // open mail token and the OTP code (review 23, item 1) in this transaction, so no token works after the answer.
        let superuser_removed = patch.superuser == Some(false) && old.superuser;
        let disable = patch.disabled.filter(|on| *on != old_disabled);
        if let Some(on) = disable {
            set.insert("disabled".into(), DataValue::Bool(on));
            let detail = match reason {
                Some(reason) if on => json!({"reason": reason}),
                _ => json!({}),
            };
            notes.push((if on { "user.disabled" } else { "user.enabled" }, detail));
        }
        if set.is_empty() {
            return Ok((old, 0, false));
        }
        // Only a write whose one change is the disable may answer "changed nothing" when another write disabled the
        // user first (item M4): any other field of the patch would be lost.
        let disable_only = set.len() == 1 && disable == Some(true);
        self.admin_write_step();
        let (now, actor, target, source) = (self.timer.now_ms(), actor.clone(), id.to_string(), source.clone());
        let refusal = Refusal::default();
        let first = {
            let (settings, actor, target, refusal) = (self.settings.clone(), actor.clone(), target.clone(), refusal.clone());
            let timer = self.timer.clone();
            move |tx: &Transaction<'_>| {
                let acts = patch_acts(change, disabling, given_role.as_deref(), set_superuser);
                check_in(&settings, tx, &actor, Some(&target), &acts, timer.now_ms()).map_err(|error| refusal.refuse(error))?;
                if disable == Some(true) {
                    disable_check_in(tx, &target).map_err(|error| refusal.refuse(error))?;
                }
                demo_role_check_in(&settings, tx, &target, given_role.as_deref(), granting_superuser)
                    .map_err(|error| refusal.refuse(error))?;
                Ok(())
            }
        };
        // The seated write records the audit kind of the actor of its cause (`cli` for the control socket).
        let cause = update_cause(&actor);
        let op = Op::Update { collection: users()?, id: target.clone().into(), set };
        let ended = self
            .db
            .system_write_seated_by(cause, by, first, vec![op], move |tx| {
                let target_id = ferrobase_data::UserId::from(target.clone());
                let mut ended = match disable {
                    Some(true) => auth.end_all_in(tx, &target_id, "disabled", now)?,
                    _ => Vec::new(),
                };
                // A disable, or the loss of `superuser`, ends each impersonation session that the user started, in this
                // transaction (spec 21, 29a); the change row of the trigger does the same for each other path.
                if disable == Some(true) || superuser_removed {
                    let reason = if disable == Some(true) { "disabled" } else { "superuser_removed" };
                    ended.extend(auth.ended_in(tx, Which::ImpersonationBy(&target_id), reason, now)?);
                }
                for (event, detail) in notes {
                    note_from(tx, event, Some(&target), &actor, now, detail, &source)?;
                }
                Ok(ended)
            })
            .map_err(|error| refusal.or(error, map_guard));
        let ended = match ended {
            Ok((_, ended)) => ended,
            // Another write disabled the user after the first read: a disable-only write changed nothing; a write with
            // other fields is a conflict, and none of its fields changed.
            Err(error) if error.code == ALREADY_DISABLED && disable_only => return Ok((self.user_view(id)?, 0, false)),
            Err(error) if error.code == ALREADY_DISABLED => {
                return Err(conflict("another write disabled the user: nothing changed, send the patch again"));
            }
            Err(error) => return Err(error),
        };
        let count = ended.len();
        self.after_end(ended);
        Ok((self.user_view(id)?, count, true))
    }

    /// The CLI form of [`Auth::update_user`]: `user` is an id or an email.
    fn change_user(&self, actor: &Actor, user: &str, patch: &UserPatch) -> AuthResult<(UserView, usize)> {
        let id = self.resolve_user(user)?;
        self.update_user(actor, None, &id, patch, &cli_source())
    }
}

/// The fields of R43 (`PATCH /admin/users/:id`). An absent field does not change.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserPatch {
    /// The shown name.
    #[serde(default)]
    pub name: Option<String>,
    /// The role.
    #[serde(default)]
    pub role: Option<String>,
    /// True to disable the user, false to enable.
    #[serde(default)]
    pub disabled: Option<bool>,
    /// The flag `superuser`.
    #[serde(default)]
    pub superuser: Option<bool>,
    /// The demo marker (the package-sessions design, R10): absent does not change it, `null` clears it, a package name
    /// sets it. A superuser only, with step-up; it is the one field of its patch.
    #[serde(default, deserialize_with = "present")]
    pub demo_package: Option<Option<String>>,
}

/// A field that is in the JSON, also as `null`: `Some` of its value. An absent field takes the `default` (`None`).
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// `user.create` (spec 26.2, 26.3): a user with a password (hashed here) or an imported Argon2id PHC text. It is
/// idempotent (N7): a user with this email and the same values is success with `created: false`; other values are
/// `conflict`, with no change. The first superuser writes `setup.completed`. The seat check of the app runs with the kind
/// `create` (`invite` for `invite: true`).
///
/// # Errors
///
/// `invalid_request` (no or two password fields, `invite`, an id that is not a ULID, a hash that fails its check, a
/// bad name), `invalid_email`, `invalid_username`, `invalid_role`, `weak_password`, `conflict`, `seat_refused`,
/// `seat_check_failed`, `busy`, `storage`.
pub async fn user_create(auth: &Auth, actor: &Actor, args: UserCreate) -> AuthResult<UserCreated> {
    user_create_as(auth, actor, args, SeatKind::Create).await
}

/// [`user_create`] with the seat kind `kind` of the insert of a password user: a seed gives `seed`. An invite keeps the
/// kind `invite`.
///
/// # Errors
///
/// As [`user_create`].
pub async fn user_create_as(auth: &Auth, actor: &Actor, args: UserCreate, kind: SeatKind) -> AuthResult<UserCreated> {
    let email = names::email(&args.email)?;
    let username = args.username.as_deref().map(names::username).transpose()?;
    if let Some(name) = &args.name {
        check_name(name)?;
    }
    check_role(&auth.settings, &args.role)?;
    allow(&auth.settings, actor, None, Act::Invite { role: &args.role })?;
    if args.superuser {
        allow(&auth.settings, actor, None, Act::SetSuperuser)?;
    }
    let invite = args.invite == Some(true);
    let secrets = usize::from(args.password.is_some()) + usize::from(args.password_hash.is_some()) + usize::from(invite);
    if secrets != 1 {
        return Err(invalid_request("give exactly one of password, passwordHash and invite: true"));
    }
    if invite && args.superuser {
        return Err(invalid_request("a superuser gets a password: give password or passwordHash, not invite"));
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
        if !same {
            return Err(conflict("a user with this email or id has other values"));
        }
        // An invite again of a user who has not accepted: a new token, and the older one ends (as R41).
        let invite = if invite && !auth.is_active(&id)? {
            let (actor, again) = (actor.clone(), id.clone());
            Some(auth.blocking(move |auth| auth.invite_again(&actor, &again, SendMail::default())).await?.into())
        } else {
            None
        };
        return Ok(UserCreated { user: view, created: false, invite });
    }
    if invite {
        let now = auth.timer.now_ms();
        let id = match &args.id {
            Some(id) => id.clone(),
            None => random::ulid(now)?,
        };
        let new = InviteArgs {
            id,
            email: args.email.clone(),
            name: args.name.clone(),
            username: args.username.clone(),
            role: args.role.clone(),
            send_mail: false,
        };
        let actor = actor.clone();
        let invited = auth.blocking(move |auth| auth.invite(&actor, new)).await?;
        return Ok(UserCreated { user: invited.user, created: true, invite: Some(invited.invite) });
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
    let (cause, actor, superuser, target) = (seat_cause(actor, kind), actor.clone(), args.superuser, id.clone());
    auth.blocking(move |auth| {
        let ops = vec![Op::Insert { collection: users()?, row }];
        auth.db
            .system_write_seated(cause, no_check, ops, move |tx| {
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
    Ok(UserCreated { user: auth.user_view(&id)?, created: true, invite: None })
}

/// The values a seed gives a user (plan 4d, ruling 35). Its `Debug` shows no password.
pub struct SeedUserValues {
    /// The email address.
    pub email: String,
    /// The shown name; `None` keeps the name of the user.
    pub name: Option<String>,
    /// The username; `None` keeps the username, and a different one is `conflict`.
    pub username: Option<String>,
    /// The role.
    pub role: String,
    /// True for a superuser.
    pub superuser: bool,
    /// The password; zeroed at its drop. `None` (a demo user of a seed, the package-sessions design) keeps the
    /// credential as it is.
    pub password: Option<Zeroizing<String>>,
}

impl fmt::Debug for SeedUserValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeedUserValues")
            .field("email", &self.email)
            .field("name", &self.name)
            .field("username", &self.username)
            .field("role", &self.role)
            .field("superuser", &self.superuser)
            .finish_non_exhaustive()
    }
}

/// The answer of [`seed_user_reset`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeedUserReset {
    /// The user after the reset.
    pub user: UserView,
    /// True when the password was set again, which ended the sessions of the user.
    pub password_set: bool,
}

/// Sets the user `id` back to `values` (`Actor::System`): email, name, role, superuser, `disabled: false`, the MFA reset,
/// and the password only when [`crate::password::Hasher::verify`] does not accept it (that ends the user's sessions). A
/// different username is `conflict`.
///
/// # Errors
///
/// `not_found`, `conflict`, `weak_password`, `invalid_email`, `seat_refused` and `seat_check_failed` (an enable, a role
/// change or a superuser grant that the app's seat check refuses), `busy`, `storage`.
pub async fn seed_user_reset(auth: &Auth, id: &str, values: SeedUserValues) -> AuthResult<SeedUserReset> {
    let email = names::email(&values.email)?;
    let username = values.username.as_deref().map(names::username).transpose()?;
    if let Some(name) = &values.name {
        check_name(name)?;
    }
    check_role(&auth.settings, &values.role)?;
    let old = auth.user_view(id)?;
    if username.as_ref().is_some_and(|wanted| old.username.as_ref() != Some(wanted)) {
        return Err(conflict("no operation changes a username: the user has another one"));
    }
    let read_id = id.to_string();
    let (disabled, phc, has_mfa): (bool, Option<String>, bool) = auth
        .db
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT u.disabled, (SELECT password FROM _credentials WHERE user = u.id), \
                 EXISTS (SELECT 1 FROM _totp WHERE user = u.id) OR EXISTS (SELECT 1 FROM _recovery_codes WHERE user = u.id) \
                 FROM users u WHERE u.id = ?1",
                [read_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
        })
        .map_err(storage)?
        .ok_or_else(not_found)?;
    let name = values.name.clone().unwrap_or_else(|| old.name.clone());
    let new_phc = match &values.password {
        None => None,
        Some(password) if matches!(auth.hasher.verify(password, phc.as_deref()).await?, Verified::Right { .. }) => None,
        Some(password) => {
            let names = UserNames { email: Some(&email), username: old.username.as_deref(), name: &name };
            auth.hasher.check_rules(password, &names)?;
            Some(auth.hasher.hash(password).await?)
        }
    };
    let mut set = Row::new();
    let mut notes: Vec<(&'static str, Value)> = Vec::new();
    if old.email.as_deref() != Some(email.as_str()) {
        set.insert("email".into(), DataValue::Text(email.clone()));
        notes.push(("email.changed", json!({"old": old.email, "new": email})));
    }
    if name != old.name {
        set.insert("name".into(), DataValue::Text(name.clone()));
        notes.push(("user.renamed", json!({"old": old.name, "new": name})));
    }
    if values.role != old.role {
        set.insert("role".into(), DataValue::Text(values.role.clone()));
        notes.push(("user.role_changed", json!({"old": old.role, "new": values.role})));
    }
    if values.superuser != old.superuser {
        set.insert("superuser".into(), DataValue::Bool(values.superuser));
        notes.push(("user.superuser_changed", json!({"old": old.superuser, "new": values.superuser})));
    }
    if disabled {
        set.insert("disabled".into(), DataValue::Bool(false));
        notes.push(("user.enabled", json!({})));
    }
    let password_set = new_phc.is_some();
    if set.is_empty() && !password_set && !has_mfa {
        return Ok(SeedUserReset { user: old, password_set: false });
    }
    // A change of the address, the role or the flag of a superuser changes the trust in the account: each open mail token goes.
    let trust_changed = set.contains_key("email") || set.contains_key("role") || set.contains_key("superuser");
    let ops = if set.is_empty() { Vec::new() } else { vec![Op::Update { collection: users()?, id: id.to_string().into(), set }] };
    let (service, target, now) = (auth.arc()?, id.to_string(), auth.timer.now_ms());
    let email_changed = notes.iter().any(|(event, _)| *event == "email.changed");
    // A seed that gives a demo user a manager role, the first role or the flag of a superuser is `demo_user_role`, as
    // R43 is (the package-sessions design, R10).
    let refusal = Refusal::default();
    let first = {
        let (settings, target, kept) = (auth.settings.clone(), id.to_string(), refusal.clone());
        let (role, superuser) = (values.role.clone(), values.superuser);
        move |tx: &Transaction<'_>| demo_role_check_in(&settings, tx, &target, Some(&role), superuser).map_err(|error| kept.refuse(error))
    };
    let ended = auth
        .blocking(move |auth| {
            auth.admin_write_step();
            let cause = update_cause(&Actor::System);
            let (_, ended) = auth
                .db
                .system_write_seated(cause, first, ops, move |tx| {
                    let user = ferrobase_data::UserId::from(target.clone());
                    let mut ended = Vec::new();
                    if email_changed {
                        tx.execute("UPDATE _credentials SET email = ?1 WHERE user = ?2", params![email, target])?;
                    }
                    if let Some(phc) = &new_phc {
                        tx.execute(
                            "INSERT INTO _credentials (user, email, username, password, password_at) VALUES (?1, ?2, ?3, ?4, ?5) \
                             ON CONFLICT (user) DO UPDATE SET password = excluded.password, password_at = excluded.password_at",
                            params![target, email, username, phc, now],
                        )?;
                        // As in `user_set_password`: a phone that another person registered must not outlive the reset.
                        tx.execute("DELETE FROM _push_devices WHERE user = ?1", [&target])?;
                        ended.extend(service.end_all_in(tx, &user, "password_set", now)?);
                        note(tx, "password.set", Some(&target), &Actor::System, now, json!({}))?;
                    }
                    if has_mfa {
                        tx.execute("DELETE FROM _totp WHERE user = ?1", [&target])?;
                        tx.execute("DELETE FROM _recovery_codes WHERE user = ?1", [&target])?;
                        ended.extend(service.end_all_in(tx, &user, "mfa_reset", now)?);
                        note(tx, "mfa.reset", Some(&target), &Actor::System, now, json!({}))?;
                    }
                    if trust_changed {
                        crate::mail_tokens::revoke_all(tx, &target)?;
                    }
                    for (event, detail) in notes {
                        note(tx, event, Some(&target), &Actor::System, now, detail)?;
                    }
                    Ok(ended)
                })
                .map_err(|error| refusal.or(error, map_guard))?;
            Ok(ended)
        })
        .await?;
    auth.after_end(ended);
    Ok(SeedUserReset { user: auth.user_view(id)?, password_set })
}

/// The values of a demo user that a seed makes with no password (the package-sessions design, R10; controller ruling).
#[derive(Debug, Clone)]
pub struct SeedDemoUser {
    /// The id (a ULID).
    pub id: String,
    /// The email address.
    pub email: String,
    /// The shown name.
    pub name: Option<String>,
    /// The username.
    pub username: Option<String>,
    /// The role: not a manager role and not `auth.firstRole`.
    pub role: String,
}

/// A new demo user of the seed of `package`, with no password: the `users` row with the demo marker `package`, and a
/// `_credentials` row with no password and the mark `package_made_at`, so the user is no pending invite. The seat check of
/// the app sees the kind `seed` and the package as the actor (ruling 7 of the seat refusal). The event is
/// `user.demo_set` with the actor `system`.
///
/// # Errors
///
/// `invalid_request` (an id that is not a ULID, a bad name), `invalid_email`, `invalid_username`, `invalid_role`,
/// `invalid_target` (a manager role or the first role), `conflict`, `seat_refused`, `seat_check_failed`, `busy`, `storage`.
pub async fn seed_demo_user_create(auth: &Auth, package: &ferrobase_data::PackageName, user: SeedDemoUser) -> AuthResult<UserView> {
    let email = names::email(&user.email)?;
    let username = user.username.as_deref().map(names::username).transpose()?;
    if let Some(name) = &user.name {
        check_name(name)?;
    }
    check_role(&auth.settings, &user.role)?;
    auth.check_demo_target(&user.role, false)?;
    if !ferrobase_data::is_ulid(&user.id) {
        return Err(invalid_request("id must be a ULID"));
    }
    let mut row: Row = [
        ("id".to_string(), DataValue::Text(user.id.clone())),
        ("email".to_string(), DataValue::Text(email.clone())),
        ("username".to_string(), username.clone().map_or(DataValue::Null, DataValue::Text)),
        ("role".to_string(), DataValue::Text(user.role.clone())),
        ("superuser".to_string(), DataValue::Bool(false)),
        ("disabled".to_string(), DataValue::Bool(false)),
        ("demo_package".to_string(), DataValue::Text(package.as_str().to_string())),
    ]
    .into_iter()
    .collect();
    if let Some(name) = &user.name {
        row.insert("name".to_string(), DataValue::Text(name.clone()));
    }
    let cause = SeatCause { kind: SeatKind::Seed, actor: SeatActor::Package(package.clone()) };
    let (now, target, marker) = (auth.timer.now_ms(), user.id.clone(), package.as_str().to_string());
    auth.blocking(move |auth| {
        let ops = vec![Op::Insert { collection: users()?, row }];
        auth.db
            .system_write_seated(cause, no_check, ops, move |tx| {
                // `password_at` is 0 for no password, as for an invite.
                tx.execute(
                    "INSERT INTO _credentials (user, email, username, password, password_at, package_made_at) \
                     VALUES (?1, ?2, ?3, NULL, 0, ?4)",
                    params![target, email, username, now],
                )?;
                note(tx, "user.demo_set", Some(&target), &Actor::System, now, json!({"package": marker}))
            })
            .map_err(map_guard)?;
        Ok(())
    })
    .await?;
    auth.user_view(&user.id)
}

/// `user.set_password`: the password rules, a new hash, the end of each session and pending step of the user, and the
/// delete of each app password of the user, with the event `password.set`. Returns the count of the sessions that ended.
/// A demo user is refused inside the write (R10).
///
/// # Errors
///
/// `not_found`, `weak_password`, `invalid_request`, `demo_user_password` (409), `busy`, `storage`.
pub async fn user_set_password(auth: &Auth, actor: &Actor, user: &str, password: &str) -> AuthResult<usize> {
    let id = auth.resolve_user(user)?;
    auth.permit(actor, &id, Act::ResetPassword)?;
    let view = auth.user_view(&id)?;
    let names = UserNames { email: view.email.as_deref(), username: view.username.as_deref(), name: &view.name };
    auth.hasher.check_rules(password, &names)?;
    let phc = auth.hasher.hash(password).await?;
    let actor = actor.clone();
    let ended = auth
        .blocking(move |auth| {
            let service = auth.arc()?;
            let now = auth.timer.now_ms();
            auth.admin_write_step();
            let (refusal, first) = checked(auth, &actor, &id, Act::ResetPassword);
            let kept = refusal.clone();
            let (_, ended) = auth
                .db
                .system_write_checked_as(actor.audit_kind(), first, Vec::new(), move |tx| {
                    // A deleted user never gains a credential (spec 6a, Q2). The check is in the write: a delete after
                    // the first read must not get the old address back into `_credentials`.
                    let deleted: Option<bool> =
                        tx.query_row("SELECT deleted FROM users WHERE id = ?1", [&id], |row| row.get(0)).optional()?;
                    if deleted != Some(false) {
                        return Err(kept.refuse(not_found()));
                    }
                    tx.execute(
                        "INSERT INTO _credentials (user, email, username, password, password_at) VALUES (?1, ?2, ?3, ?4, ?5) \
                         ON CONFLICT (user) DO UPDATE SET password = excluded.password, password_at = excluded.password_at",
                        params![id, view.email, view.username, phc, now],
                    )?;
                    // As in R14: a phone that a thief registered must not outlive the take-back of the account.
                    tx.execute("DELETE FROM _push_devices WHERE user = ?1", [&id])?;
                    // As in R14 (plan dav-1a, ruling 14): the app passwords go too; the trigger revokes each secret.
                    tx.execute("DELETE FROM app_passwords WHERE user = ?1", [&id])?;
                    let ended = service.end_all_in(tx, &ferrobase_data::UserId::from(id.clone()), "password_set", now)?;
                    // Each open mail token goes (review 22, item 1).
                    crate::mail_tokens::revoke_all(tx, &id)?;
                    note(tx, "password.set", Some(&id), &actor, now, json!({}))?;
                    Ok(ended)
                })
                .map_err(|error| refusal.or(error, map_guard))?;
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
    check_role(&auth.settings, role)?;
    let patch = UserPatch { role: Some(role.to_string()), ..UserPatch::default() };
    auth.change_user(actor, user, &patch).map(|(view, _)| view)
}

/// `user.set_superuser`, with the event `user.superuser_changed`.
///
/// # Errors
///
/// `not_found`, `last_superuser`, `storage`.
pub fn user_set_superuser(auth: &Auth, actor: &Actor, user: &str, on: bool) -> AuthResult<UserView> {
    let patch = UserPatch { superuser: Some(on), ..UserPatch::default() };
    auth.change_user(actor, user, &patch).map(|(view, _)| view)
}

/// `user.set_demo` (the package-sessions design, R10): sets the demo marker of `user` (an id or an email) to `package`,
/// or clears it with `None`, with the events `user.demo_set` and `user.demo_cleared`.
///
/// # Errors
///
/// `invalid_request` (not a package name), `not_found`, `invalid_target`, `forbidden`, `conflict`, `storage`.
pub fn user_set_demo(auth: &Auth, actor: &Actor, user: &str, package: Option<&str>) -> AuthResult<UserView> {
    let package =
        package.map(ferrobase_data::PackageName::parse).transpose().map_err(|_| invalid_request("package is a package name or null"))?;
    let id = auth.resolve_user(user)?;
    auth.set_demo_package(actor, &id, package.as_ref())?;
    auth.user_view(&id)
}

/// `user.disable` and `user.enable`: a disable ends each session and pending step of the user (spec 29a). Returns the
/// view and the count of the sessions that ended.
///
/// # Errors
///
/// `not_found`, `last_superuser`, `storage`.
pub fn user_set_disabled(auth: &Auth, actor: &Actor, user: &str, disabled: bool) -> AuthResult<(UserView, usize)> {
    let patch = UserPatch { disabled: Some(disabled), ..UserPatch::default() };
    auth.change_user(actor, user, &patch)
}

impl Auth {
    /// A disable of the user `id` by `actor`, with `reason` in the detail of the event `user.disabled` (plan mail-1b,
    /// ruling 8; the users handle of a Rust package calls it with `Actor::Package`). True when it disabled the user,
    /// false when the user was disabled already (no write, no event). It never enables, deletes or changes a role. The
    /// sessions of the user end, as for each disable.
    ///
    /// # Errors
    ///
    /// `invalid_request` (a reason that is empty, longer than 200 characters or has a control character (Cc) or a format
    /// character (Cf)), `not_found`,
    /// `not_allowed` / `forbidden` (the actor may not disable this user), `last_owner` (the last enabled user of the role
    /// `auth.firstRole`), `last_superuser`, `storage`.
    pub async fn disable_with_reason(&self, actor: &Actor, id: &str, reason: &str) -> AuthResult<bool> {
        check_reason(reason)?;
        let (actor, id, reason) = (actor.clone(), id.to_string(), reason.to_string());
        self.blocking(move |auth| {
            let patch = UserPatch { disabled: Some(true), ..UserPatch::default() };
            auth.update_user_with(&actor, None, &id, &patch, &cli_source(), Some(&reason)).map(|(_, _, changed)| changed)
        })
        .await
    }

    /// The ids of the enabled users whose role is in `auth.managerRoles`, by id (plan mail-1b, ruling 9). The empty
    /// default of the setting gives an empty list.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub async fn manager_ids(&self) -> AuthResult<Vec<String>> {
        let roles = serde_json::to_string(&self.settings.manager_roles).map_err(|error| AuthError::storage(error.to_string()))?;
        self.blocking(move |auth| {
            auth.db
                .auth_read(move |conn| {
                    conn.prepare("SELECT id FROM users WHERE disabled = 0 AND role IN (SELECT value FROM json_each(?1)) ORDER BY id")?
                        .query_map([roles], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()
                })
                .map_err(storage)
        })
        .await
    }
}

/// `user.delete`: the state "deleted" of the `users` row (spec 6a). The row stays with its id and its name; it loses its
/// power, its address and its sign-in name. The trigger `users_auth_change_deleted` takes the private rows and the
/// refresh secrets; this op deletes the user's rows of `group_members` and `app_passwords` and ends the sessions in the
/// same transaction, so each access token of the user fails at once (spec 29a).
///
/// # Errors
///
/// `not_found`, `forbidden` (a user actor, spec 6), `last_superuser`, `last_owner`, `offboard_unavailable`,
/// `server_busy`, `offboard_refused`, `offboard_failed`, `write_too_large`, `storage`.
pub fn user_delete(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<()> {
    user_delete_to(auth, actor, user, &DeleteRequest::default()).map(drop)
}

/// The most bytes of the options of a user delete, as JSON text (plan offboard, ruling C1).
pub const DELETE_OPTIONS_BYTES: usize = 4096;

/// What a user delete does besides the delete (plan offboard, D1, D4 and rulings C1, C5).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeleteRequest {
    /// The new owner of the declared rows of the leaver: a user id (R44, server code), or an id or an email (the
    /// control socket and the CLI). `None` keeps the rows (Keep mode).
    pub transfer_to: Option<String>,
    /// The options for the offboard steps of the packages. Core does not read them.
    pub options: serde_json::Map<String, Value>,
    /// True for a dry run: all of the delete runs, then it rolls back.
    pub dry_run: bool,
}

impl DeleteRequest {
    /// The options of a request: no value and `null` are none; else one JSON object of at most
    /// [`DELETE_OPTIONS_BYTES`] bytes as JSON text.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a value that is not an object, or a longer one.
    pub fn options_of(value: Option<Value>) -> AuthResult<serde_json::Map<String, Value>> {
        let options = match value {
            None | Some(Value::Null) => return Ok(serde_json::Map::new()),
            Some(Value::Object(options)) => options,
            Some(_) => return Err(invalid_request("options must be a JSON object")),
        };
        let bytes = serde_json::to_vec(&options).map_err(|error| AuthError::storage(error.to_string()))?.len();
        if bytes > DELETE_OPTIONS_BYTES {
            return Err(invalid_request(format!("options must be at most {DELETE_OPTIONS_BYTES} bytes of JSON")));
        }
        Ok(options)
    }
}

/// The answer of a user delete (plan offboard, ruling C2): the count of the rewritten rows of each declared field, keyed
/// by its collection address and field (`<package>/<collection>.<field>`), and the counts of each package. A dry run
/// gives the counts of the write that it rolled back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteAnswer {
    /// The counts of the core reassign; a field with no rewritten row has no key.
    pub reassigned: BTreeMap<String, u64>,
    /// The counts of each package; a package with no counts has no key.
    pub packages: BTreeMap<String, ferrobase_data::OffboardCounts>,
    /// True for a dry run.
    pub dry_run: bool,
}

/// `transfer_target_invalid` (400): the new owner is not a live user who is not the leaver (D4).
fn transfer_target_invalid(message: &str) -> AuthError {
    AuthError::new("transfer_target_invalid", 400, message.to_string())
}

/// `not_allowed` (403) of a delete that server code asks for (ruling C4) or of a self-delete (ruling C6).
fn delete_not_allowed(message: &str) -> AuthError {
    AuthError::new("not_allowed", 403, message.to_string())
}

/// [`user_delete`] with a request: `user` and the new owner are each an id or an email.
///
/// # Errors
///
/// As [`user_delete`]; `transfer_target_invalid` for a new owner that is unknown, deleted, disabled or the leaver;
/// `conflict` (with the detail `{field, index, package}`) for a unique clash of the reassign.
pub fn user_delete_to(auth: &Auth, actor: &Actor, user: &str, request: &DeleteRequest) -> AuthResult<DeleteAnswer> {
    let id = auth.resolve_user(user)?;
    let transfer_to = match &request.transfer_to {
        // The write checks the found row again: here it is only the id of an address.
        Some(to) => Some(auth.resolve_user(to).map_err(|error| match error.code {
            "not_found" => transfer_target_invalid("the transfer target is not a live user"),
            _ => error,
        })?),
        None => None,
    };
    let request = DeleteRequest { transfer_to, ..request.clone() };
    user_delete_from(auth, actor, None, &id, &request, &cli_source())
}

/// `auth.admin.remove` of server code (plan offboard, ruling C4): the delete of the user `id` as `caller`, the user of
/// the calling route. The caller must be a manager or a superuser with the right of spec 6 on the target (a manager:
/// a target that is no superuser and whose role is strictly below its own; never the own row). No step-up: the route
/// owns the confirmation. The event names the caller as the actor and the package in `via`.
///
/// # Errors
///
/// `not_allowed` with no caller, a caller that is not of a live sign-in session (an API token, an impersonation
/// session), or a caller with no right; else as [`user_delete_to`].
pub fn user_delete_as_server(
    auth: &Auth,
    caller: Option<&Caller>,
    package: &str,
    id: &str,
    request: &DeleteRequest,
) -> AuthResult<DeleteAnswer> {
    let caller = caller.ok_or_else(|| delete_not_allowed("a user delete of server code needs the user of the calling route"))?;
    sign_in_only(caller)?;
    server_rights(auth, &caller.user, id)?;
    let deleter = Deleter::Server { user: caller.user.clone(), session: caller.session.clone(), package: package.to_string() };
    delete_with(auth, &deleter, id, request, &cli_source())
}

/// The read-only check of the rights of the route user before the write, as R44 runs [`Auth::permit`] first: a member
/// or a guest gets `not_allowed` before the plan leases a runtime of the server code and the writer. The check in the
/// write ([`deleter_in`]) stays the authority, because the role can change between the two.
fn server_rights(auth: &Auth, user: &UserId, id: &str) -> AuthResult<()> {
    let refused = || delete_not_allowed("the user of the route cannot delete users");
    let caller = user.as_str().to_string();
    let found: Option<(String, bool)> = auth
        .db
        .auth_read(move |conn| {
            conn.query_row("SELECT role, superuser FROM users WHERE id = ?1 AND deleted = 0 AND disabled = 0", [caller], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()
        })
        .map_err(storage)?;
    let (role, superuser) = found.ok_or_else(refused)?;
    let actor = Actor::User { id: user.clone(), session: String::new(), superuser, role, api_token: false };
    allow(&auth.settings, &actor, None, Act::Read).map_err(|_| refused())?;
    let row = auth.target_row(id)?;
    allow(&auth.settings, &actor, Some(&row), Act::Delete).map_err(|_| delete_not_allowed("the user of the route cannot delete this user"))
}

/// Refuses a caller that is not of a sign-in session: an API token and an impersonation session cannot delete a user,
/// as R44 and R57 refuse them (rulings C4, C6).
fn sign_in_only(caller: &Caller) -> AuthResult<()> {
    if caller.kind != SessionKind::User || caller.scopes.is_some() {
        return Err(delete_not_allowed("an impersonation session or an API token cannot delete a user"));
    }
    Ok(())
}

/// R57 `DELETE /api/auth/me`: the user deletes the own account (plan offboard, ruling C6). Keep mode only. The session
/// needs a fresh proof (step-up); an impersonation session and an API token are refused. The last-owner and the
/// last-superuser triggers hold. The event has `self: true`.
///
/// # Errors
///
/// `not_allowed` (impersonation, an API token), `invalid_request` (a new owner), `reauth_required`, `session_ended`,
/// `last_owner`, `last_superuser`, and the errors of the offboard as [`user_delete`].
pub fn account_delete(auth: &Auth, caller: &Caller, request: &DeleteRequest, source: &Source) -> AuthResult<DeleteAnswer> {
    own_delete(auth, caller, None, request, source)
}

/// `auth.removeSelf` of server code (ruling C6): the self-delete of the user of the calling route, which needs the fresh
/// step-up proof of the calling session. The event names the package in `via`.
///
/// # Errors
///
/// `not_allowed` with no caller; else as [`account_delete`].
pub fn account_delete_as_server(auth: &Auth, caller: Option<&Caller>, package: &str, request: &DeleteRequest) -> AuthResult<DeleteAnswer> {
    let caller = caller.ok_or_else(|| delete_not_allowed("a self-delete of server code needs the user of the calling route"))?;
    own_delete(auth, caller, Some(package), request, &cli_source())
}

fn own_delete(auth: &Auth, caller: &Caller, via: Option<&str>, request: &DeleteRequest, source: &Source) -> AuthResult<DeleteAnswer> {
    sign_in_only(caller)?;
    if request.transfer_to.is_some() {
        return Err(invalid_request("a self-delete keeps the rows: it takes no transferTo"));
    }
    auth.require_step_up(caller)?;
    // The check in the write reads the role and the flag again from the session row.
    let actor =
        Actor::User { id: caller.user.clone(), session: caller.session.clone(), superuser: false, role: String::new(), api_token: false };
    let deleter = Deleter::Own { actor, via: via.map(ToString::to_string) };
    delete_with(auth, &deleter, caller.user.as_str(), request, source)
}

/// Who deletes a user, and so which check the write runs.
#[derive(Clone)]
enum Deleter {
    /// An admin op (R44, the control socket, the CLI, the seeds): [`check_in`] with [`Act::Delete`]. The second value
    /// is the signed-in user of R44 ([`Auth::admin_writer`]); `None` for each other path.
    Admin(Actor, Option<User>),
    /// Server code of `package`, as the user of its route (ruling C4).
    Server {
        /// The user of the route.
        user: UserId,
        /// The session of the route caller: the write checks that it is a live sign-in session of `user`.
        session: String,
        /// The package of the server code.
        package: String,
    },
    /// The user deletes the own account (ruling C6); `via` names the package of server code that asked.
    Own {
        /// The user, with the session of the request.
        actor: Actor,
        /// The package of server code, if one asked.
        via: Option<String>,
    },
}

/// The user value of `actor` for the offboard steps: the kind and the second factor of its session. `None` for the CLI,
/// the system and a package.
fn actor_user(tx: &Transaction<'_>, actor: &Actor) -> AuthResult<Option<ferrobase_data::User>> {
    let Actor::User { id, session, role, api_token, .. } = actor else { return Ok(None) };
    if *api_token {
        return Ok(Some(ferrobase_sync::auth::session_user(id.clone(), role.clone(), SessionKind::ApiToken, false, None, None)));
    }
    let found: Option<(String, bool, Option<String>, Option<String>)> = tx
        .query_row("SELECT kind, mfa_at IS NOT NULL, package, reason FROM _sessions WHERE id = ?1", [session], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()
        .map_err(storage)?;
    let (kind, mfa, package, reason) = found.ok_or_else(|| AuthError::new("session_ended", 401, "the session ended"))?;
    // An unknown kind text fails closed: the steps never see a caller of a kind that the server does not know.
    let kind = SessionKind::parse(&kind).ok_or_else(|| AuthError::new("session_ended", 401, "the session ended"))?;
    Ok(Some(ferrobase_sync::auth::session_user(id.clone(), role.clone(), kind, mfa, package, reason)))
}

/// The check of the deleter in the write, in the auth scope, before any write of the delete: the deleter is read again
/// there (review 20, item 1). Gives the user value of the actor for the offboard steps.
fn deleter_in(
    settings: &crate::settings::AuthSettings,
    tx: &Transaction<'_>,
    deleter: &Deleter,
    target: &str,
    now: i64,
) -> AuthResult<Option<ferrobase_data::User>> {
    match deleter {
        Deleter::Admin(actor, _) => {
            check_in(settings, tx, actor, Some(target), &[Act::Delete], now)?;
            actor_user(tx, &crate::manage::actor_in(tx, actor, now)?)
        }
        Deleter::Server { user, session, .. } => {
            if !sign_in_session_in(tx, session, user.as_str())? {
                return Err(delete_not_allowed("only a sign-in session of the route user can delete users"));
            }
            let found: Option<(String, bool)> = tx
                .query_row("SELECT role, superuser FROM users WHERE id = ?1 AND deleted = 0 AND disabled = 0", [user.as_str()], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()
                .map_err(storage)?;
            let (role, superuser) = found.ok_or_else(|| delete_not_allowed("the user of the route cannot delete users"))?;
            let actor = Actor::User { id: user.clone(), session: String::new(), superuser, role: role.clone(), api_token: false };
            // The right comes first: a caller with none learns nothing of the target.
            allow(settings, &actor, None, Act::Read).map_err(|_| delete_not_allowed("the user of the route cannot delete users"))?;
            let row = crate::manage::target_in(tx, target)?;
            if row.id == user.as_str() {
                return Err(delete_not_allowed("server code cannot delete the user of its route; use the self-delete"));
            }
            allow(settings, &actor, Some(&row), Act::Delete)
                .map_err(|_| delete_not_allowed("the user of the route cannot delete this user"))?;
            Ok(Some(ferrobase_data::User::server(user.clone(), role)))
        }
        Deleter::Own { actor, .. } => {
            let fresh = crate::manage::actor_in(tx, actor, now)?;
            let Actor::User { id, session, api_token: false, .. } = &fresh else {
                return Err(delete_not_allowed("only a sign-in session can delete the own account"));
            };
            if !sign_in_session_in(tx, session, id.as_str())? {
                return Err(delete_not_allowed("an impersonation session cannot delete the own account"));
            }
            crate::manage::target_in(tx, target)?;
            actor_user(tx, &fresh)
        }
    }
}

/// True when `session` is a live sign-in session of `user`. The kind comes from the session row, not from the caller
/// value, so an impersonation session that claims the kind user cannot delete.
fn sign_in_session_in(tx: &Transaction<'_>, session: &str, user: &str) -> AuthResult<bool> {
    let kind: Option<String> = tx
        .query_row("SELECT kind FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL", [session, user], |row| row.get(0))
        .optional()
        .map_err(storage)?;
    Ok(kind.as_deref() == Some(SessionKind::User.as_str()))
}

/// The leaver as its live row is in `tx`.
fn leaver_in(tx: &Transaction<'_>, id: &str) -> AuthResult<ferrobase_data::OffboardUser> {
    tx.query_row("SELECT name, email, username, role FROM users WHERE id = ?1 AND deleted = 0", [id], |row| {
        Ok(ferrobase_data::OffboardUser {
            id: UserId::from(id.to_string()),
            name: row.get(0)?,
            email: row.get(1)?,
            username: row.get(2)?,
            role: row.get(3)?,
        })
    })
    .optional()
    .map_err(storage)?
    .ok_or_else(not_found)
}

/// The new owner `to` as its row is in `tx` (D4): it must exist, not be deleted or disabled, and not be the leaver. In
/// the write, so a delete or a disable of the target that commits first is seen.
fn transfer_target_in(tx: &Transaction<'_>, to: &str, leaver: &str) -> AuthResult<ferrobase_data::OffboardTarget> {
    if to == leaver {
        return Err(transfer_target_invalid("the transfer target is the user who is deleted"));
    }
    let found: Option<(String, String, bool, bool)> = tx
        .query_row("SELECT name, role, deleted, disabled FROM users WHERE id = ?1", [to], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()
        .map_err(storage)?;
    match found {
        None => Err(transfer_target_invalid("the transfer target is not a user")),
        Some((_, _, true, _)) => Err(transfer_target_invalid("the transfer target is deleted")),
        Some((_, _, false, true)) => Err(transfer_target_invalid("the transfer target is disabled")),
        Some((name, role, false, false)) => Ok(ferrobase_data::OffboardTarget { id: UserId::from(to.to_string()), name, role }),
    }
}

/// The event `user.deleted` (D5, rulings C1, C2, C4, C6) in the write: it commits with the delete or not at all.
fn deleted_event(
    tx: &Transaction<'_>,
    deleter: &Deleter,
    parties: &ferrobase_data::OffboardParties,
    answer: &DeleteAnswer,
    now: i64,
    source: &Source,
) -> Result<(), WriteError> {
    let target = parties.leaver.id.as_str();
    let mut detail = json!({
        "email": parties.leaver.email,
        "transfer_to": parties.to.as_ref().map(|to| to.id.as_str()),
        "options": parties.options,
        "reassigned": answer.reassigned,
        "packages": answer.packages,
    });
    match deleter {
        Deleter::Admin(actor, _) => note_from(tx, "user.deleted", Some(target), actor, now, detail, source),
        Deleter::Own { actor, via } => {
            detail["self"] = Value::Bool(true);
            if let Some(via) = via {
                detail["via"] = Value::from(via.as_str());
            }
            note_from(tx, "user.deleted", Some(target), actor, now, detail, source)
        }
        Deleter::Server { user, package, .. } => {
            detail["via"] = Value::from(package.as_str());
            // The actor is the user of the route; server code has no session of its own to name.
            let actor = Actor::User { id: user.clone(), session: String::new(), superuser: false, role: String::new(), api_token: false };
            let fields = EventFields { at: now, user: Some(target), actor: Some(&actor), session: None, api_token: None, source, detail };
            record_in(tx, "user.deleted", fields)
        }
    }
}

/// The delete of the user `id` by `deleter`, with its offboard (plan offboard, D2-D5): one writer transaction runs the
/// check of the deleter and of the new owner (in the auth scope), then the offboard steps and the core reassign (outside
/// it), then the state "deleted", the clean-up, the end of the sessions and the event (in it again). A refusal or a
/// failure of any part rolls all of it back. A dry run runs all of it, rolls it back and ends no session.
fn delete_with(auth: &Auth, deleter: &Deleter, id: &str, request: &DeleteRequest, source: &Source) -> AuthResult<DeleteAnswer> {
    let service = auth.arc()?;
    auth.admin_write_step();
    // After the reads and the hold: a plan can hold a runtime of the server code until the write ends.
    let plan = auth.offboard_plan()?;
    let now = auth.timer.now_ms();
    let refusal = Refusal::default();
    let slot: Arc<Mutex<Option<ferrobase_data::OffboardParties>>> = Arc::default();
    let first = {
        let (settings, deleter, target, kept, slot) =
            (auth.settings.clone(), deleter.clone(), id.to_string(), refusal.clone(), slot.clone());
        let (transfer_to, options, dry_run, timer) =
            (request.transfer_to.clone(), request.options.clone(), request.dry_run, auth.timer.clone());
        move |tx: &Transaction<'_>| {
            let found = (|| -> AuthResult<ferrobase_data::OffboardParties> {
                let actor = deleter_in(&settings, tx, &deleter, &target, timer.now_ms())?;
                let leaver = leaver_in(tx, &target)?;
                let to = transfer_to.as_deref().map(|to| transfer_target_in(tx, to, &target)).transpose()?;
                let self_delete = matches!(deleter, Deleter::Own { .. });
                Ok(ferrobase_data::OffboardParties { leaver, to, actor, options, dry_run, self_delete })
            })();
            let parties = found.map_err(|error| kept.refuse(error))?;
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(parties.clone());
            Ok(parties)
        }
    };
    let op = Op::Update { collection: users()?, id: id.to_string().into(), set: deleted_state() };
    let also = {
        let (deleter, target, source, dry_run) = (deleter.clone(), id.to_string(), source.clone(), request.dry_run);
        move |tx: &Transaction<'_>, report: &ferrobase_data::OffboardReport| {
            let parties = slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .ok_or_else(|| WriteError::Storage("the check of the user delete gave no parties".into()))?;
            // In the write, so a membership or an app password that came after the first read goes too. The change
            // capture takes both deletes, so subscribers get them; `app_passwords_revoke` revokes each secret.
            tx.execute("DELETE FROM group_members WHERE user = ?1", [&target])?;
            tx.execute("DELETE FROM app_passwords WHERE user = ?1", [&target])?;
            let ended = service.end_all_in(tx, &UserId::from(target.clone()), "deleted", now)?;
            let packages = report.packages.iter().map(|(package, counts)| (package.to_string(), counts.clone())).collect();
            let answer = DeleteAnswer { reassigned: report.reassigned.clone(), packages, dry_run };
            deleted_event(tx, &deleter, &parties, &answer, now, &source)?;
            Ok((ended, answer))
        }
    };
    // The caller of the commit: the `after` hooks of R44 see its signed-in user (plan small-fixes-6, Task 3).
    let by = match deleter {
        Deleter::Admin(_, by) => by.clone(),
        Deleter::Server { .. } | Deleter::Own { .. } => None,
    };
    let (seq, (ended, answer)) = auth
        .db
        .offboard_write_by(audit_actor(deleter, id), by, first, plan, vec![op], also)
        .map_err(|error| refusal.or(error, map_guard))?;
    // A dry run rolled the end of the sessions back: no socket closes.
    if seq.is_some() {
        auth.after_end(ended);
    }
    Ok(answer)
}

/// The actor of the audit rows of the delete of `leaver` by `deleter`. An admin op records its kind (`cli` for the control
/// socket), as the other admin writes do; R44 records its signed-in user. A delete that a user started names that user:
/// - Server code: the user of the route, named, so the commit checks that it is an enabled, not-deleted user.
/// - A self-delete: the leaver, not named. The commit makes the leaver deleted before its audit rows, so the check of a
///   named actor would refuse it. The check of the deleter in the write (`deleter_in`) has read the session of the
///   leaver in this transaction, as a client write has its caller, which the commit also records with no check.
fn audit_actor(deleter: &Deleter, leaver: &str) -> ferrobase_data::AuditActor {
    use ferrobase_data::{ActorKind, AuditActor};
    match deleter {
        // R44 of a signed-in user (plan small-fixes-6, Task 3): that user, not named, as the other admin routes record it
        // through the caller of their origin.
        Deleter::Admin(_, Some(by)) => AuditActor { kind: ActorKind::User, user: Some(by.id.as_str().to_string()), named: false },
        Deleter::Admin(actor, None) => AuditActor { kind: actor.audit_kind(), user: None, named: false },
        Deleter::Server { user, .. } => AuditActor { kind: ActorKind::User, user: Some(user.as_str().to_string()), named: true },
        Deleter::Own { .. } => AuditActor { kind: ActorKind::User, user: Some(leaver.to_string()), named: false },
    }
}

/// The fields of the state "deleted" (spec 6a): `deleted` and `disabled` true, no power (`superuser` false, `role` the
/// empty text, which `check_role` never gives), and no address or sign-in name, so both are free at once (Q2).
fn deleted_state() -> Row {
    [
        ("deleted", DataValue::Bool(true)),
        ("disabled", DataValue::Bool(true)),
        ("superuser", DataValue::Bool(false)),
        ("role", DataValue::Text(String::new())),
        ("email", DataValue::Null),
        ("username", DataValue::Null),
        ("email_verified", DataValue::Bool(false)),
    ]
    .into_iter()
    .map(|(field, value)| (field.to_string(), value))
    .collect()
}

/// [`user_delete_to`] of the user `id` (the new owner an id), with the source of the request in the event (R44). `by` is
/// the signed-in user who causes the write ([`Auth::admin_writer`]); `None` for the CLI and each other path.
pub(crate) fn user_delete_from(
    auth: &Auth,
    actor: &Actor,
    by: Option<User>,
    id: &str,
    request: &DeleteRequest,
    source: &Source,
) -> AuthResult<DeleteAnswer> {
    auth.permit(actor, id, Act::Delete)?;
    delete_with(auth, &Deleter::Admin(actor.clone(), by), id, request, source)
}

/// `not_deleted` (409): the purge of a row that is not deleted.
fn not_deleted() -> AuthError {
    AuthError::new("not_deleted", 409, "only a deleted user can be purged")
}

/// `user.purge` (spec 6a): removes the `users` row `id` in the auth scope, only when it is in the state "deleted". Only
/// the seeds call it (a rerun makes the user again with the same id); no route, socket op or CLI command purges a user
/// (Q4). The foreign keys of the app then act, and `users_auth_change_delete` finds no private row left.
///
/// # Errors
///
/// `not_found`, `not_deleted`, `user_referenced` (a relation of `onDelete` restrict points to the row), `storage`.
pub fn user_purge(auth: &Auth, id: &str) -> AuthResult<()> {
    let refusal = Refusal::default();
    let first = {
        let (kept, target) = (refusal.clone(), id.to_string());
        move |tx: &Transaction<'_>| {
            let deleted: Option<bool> = tx.query_row("SELECT deleted FROM users WHERE id = ?1", [&target], |row| row.get(0)).optional()?;
            // No row: the delete op is `not_found` (`map_guard`).
            if deleted == Some(false) { Err(kept.refuse(not_deleted())) } else { Ok(()) }
        }
    };
    let op = Op::Delete { collection: users()?, id: id.to_string().into() };
    auth.db.system_write_checked(first, vec![op], |_| Ok::<(), WriteError>(())).map_err(|error| refusal.or(error, map_guard))?;
    Ok(())
}

/// `user.end_sessions`: each session and pending step of the user ends, with the event `sign_out.all`. Returns the
/// count.
///
/// # Errors
///
/// `not_found`, `forbidden` (a user actor, spec 6), `storage`.
pub fn user_end_sessions(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<usize> {
    let id = auth.resolve_user(user)?;
    user_end_sessions_from(auth, actor, None, &id, &cli_source())
}

/// [`user_end_sessions`] of the user `id`, with the source of the request in the event (R47). `by` is the signed-in
/// user who causes the write ([`Auth::admin_writer`]).
pub(crate) fn user_end_sessions_from(auth: &Auth, actor: &Actor, by: Option<User>, id: &str, source: &Source) -> AuthResult<usize> {
    auth.permit(actor, id, Act::EndSessions)?;
    let service = auth.arc()?;
    auth.admin_write_step();
    let (now, actor, id, source) = (auth.timer.now_ms(), actor.clone(), id.to_string(), source.clone());
    let (refusal, first) = checked(auth, &actor, &id, Act::EndSessions);
    let (_, ended) = auth
        .db
        .system_write_checked_by(actor.audit_kind(), by, first, Vec::new(), move |tx| {
            let ended = service.end_all_in(tx, &ferrobase_data::UserId::from(id.clone()), "sign_out_all", now)?;
            // Each open mail token goes, as in R5 (review 23, item 1).
            crate::mail_tokens::revoke_all(tx, &id)?;
            // As in R5: the push devices of the user go with its sessions.
            tx.execute("DELETE FROM _push_devices WHERE user = ?1", [&id])?;
            note_from(tx, "sign_out.all", Some(&id), &actor, now, json!({"apiTokens": false}), &source)?;
            Ok(ended)
        })
        .map_err(|error| refusal.or(error, storage))?;
    let count = ended.len();
    auth.after_end(ended);
    Ok(count)
}

/// One row of `app_password.list` (plan dav-1a, ruling 13). No secret: the keyed hash stays in `_api_tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPasswordView {
    /// The id of the collection row (and of its secret row).
    pub id: String,
    /// The name.
    pub name: String,
    /// The protocols, in the order `dav`, `mail`.
    pub scopes: Vec<&'static str>,
    /// When it was made, in milliseconds.
    pub created: i64,
    /// When it was last used, in milliseconds.
    pub last_used: Option<i64>,
}

/// `app_password.list` (`ferrobase auth app-password list --user`): the collection rows of `app_passwords` of a user,
/// oldest first. The permit is the one of `user.end_sessions`.
///
/// # Errors
///
/// `not_found`, `forbidden` (a user actor, spec 6), `storage`.
pub fn app_password_list(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<Vec<AppPasswordView>> {
    let id = auth.resolve_user(user)?;
    auth.permit(actor, &id, Act::EndSessions)?;
    auth.db
        .auth_read(move |conn| {
            conn.prepare("SELECT id, name, scopes, created, last_used FROM app_passwords WHERE user = ?1 ORDER BY created, id")?
                .query_map([id], |row| {
                    let scopes: String = row.get(2)?;
                    Ok(AppPasswordView {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        scopes: scopes.split(' ').filter_map(BasicProtocol::parse).map(BasicProtocol::as_str).collect(),
                        created: row.get(3)?,
                        last_used: row.get(4)?,
                    })
                })?
                .collect()
        })
        .map_err(storage)
}

/// `app_password.revoke` (`ferrobase auth app-password revoke`): deletes the row `id` of `app_passwords` of a user, or
/// each row of the user when `id` is `None`, with full authority. The trigger `app_passwords_revoke` revokes each
/// secret in the same transaction, and the transaction writes the time of each secret and one event
/// `app_password.revoked` with the operator as actor, so the change worker writes none (ruling 11). Returns
/// the count of the deleted rows.
///
/// # Errors
///
/// `not_found`, `forbidden` (a user actor, spec 6), `storage`.
pub fn app_password_revoke(auth: &Auth, actor: &Actor, user: &str, id: Option<&str>) -> AuthResult<usize> {
    let target = auth.resolve_user(user)?;
    auth.permit(actor, &target, Act::EndSessions)?;
    auth.admin_write_step();
    let (refusal, first) = checked(auth, actor, &target, Act::EndSessions);
    let row = id.map(ToString::to_string);
    let (now, actor) = (auth.timer.now_ms(), actor.clone());
    let source = cli_source();
    let (_, revoked) = auth
        .db
        .system_write_checked_as(actor.audit_kind(), first, Vec::new(), move |tx| {
            let ids: Vec<String> = match &row {
                Some(row) => tx
                    .prepare("SELECT id FROM app_passwords WHERE user = ?1 AND id = ?2 ORDER BY id")?
                    .query_map(params![target, row], |found| found.get(0))?
                    .collect::<rusqlite::Result<_>>()?,
                None => tx
                    .prepare("SELECT id FROM app_passwords WHERE user = ?1 ORDER BY id")?
                    .query_map([&target], |found| found.get(0))?
                    .collect::<rusqlite::Result<_>>()?,
            };
            // A delete of the collection row: the clients see it, and the trigger marks the secret.
            let deleted = match row {
                Some(row) => tx.execute("DELETE FROM app_passwords WHERE user = ?1 AND id = ?2", params![target, row])?,
                None => tx.execute("DELETE FROM app_passwords WHERE user = ?1", [&target])?,
            };
            // The operator's revoke writes the time and the event of the operator here, so the change worker, which
            // writes only the secrets that are still marked, writes no second event with the actor `System`.
            for id in ids {
                let stamped = tx.execute(
                    "UPDATE _api_tokens SET revoked_at = ?1 WHERE id = ?2 AND kind = 'app_password' AND revoked_at = ?3",
                    params![now, id, crate::schema::DISABLE_REVOKED],
                )?;
                if stamped > 0 {
                    note_from(tx, "app_password.revoked", Some(&target), &actor, now, json!({"appPasswordId": id}), &source)?;
                }
            }
            Ok(deleted)
        })
        .map_err(|error| refusal.or(error, storage))?;
    Ok(revoked)
}

/// `api_token.create` (`ferrobase auth api-token create`, remote-cli ruling 18): a new API token of a user that the
/// operator makes, for the actor `cli` only. The answer holds the token text this one time.
///
/// # Errors
///
/// `not_allowed` (an actor that is not `cli`), `not_found`, `invalid_request`, `invalid_scope`, `too_many_tokens`,
/// `storage`.
pub fn api_token_create(
    auth: &Auth,
    actor: &Actor,
    user: &str,
    args: crate::api_tokens::CliNewToken,
) -> AuthResult<crate::api_tokens::CreatedApiToken> {
    crate::api_tokens::cli_only(actor)?;
    let id = ferrobase_data::UserId::from(auth.resolve_user(user)?);
    auth.api_token_create_by(actor, &id, args)
}

/// `api_token.list` (`ferrobase auth api-token list`): the live API tokens of a user, oldest first, with no secret. For
/// the actor `cli` only.
///
/// # Errors
///
/// `not_allowed` (an actor that is not `cli`), `not_found`, `storage`.
pub fn api_token_list(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<Vec<crate::api_tokens::ApiTokenView>> {
    crate::api_tokens::cli_only(actor)?;
    let id = ferrobase_data::UserId::from(auth.resolve_user(user)?);
    auth.api_tokens(&id)
}

/// `api_token.revoke` (`ferrobase auth api-token revoke`): revokes the API token `id` of a user, or each one when `id`
/// is `None`, each with the event `api_token.revoked` of the actor; their sockets close. For the actor `cli` only.
/// Returns the count; 0 for an id that is unknown, of another user, or revoked already.
///
/// # Errors
///
/// `not_allowed` (an actor that is not `cli`), `not_found`, `storage`.
pub fn api_token_revoke(auth: &Auth, actor: &Actor, user: &str, id: Option<&str>) -> AuthResult<usize> {
    crate::api_tokens::cli_only(actor)?;
    let target = ferrobase_data::UserId::from(auth.resolve_user(user)?);
    let which = id.map_or(crate::api_tokens::WhichToken::All, crate::api_tokens::WhichToken::One);
    auth.api_token_revoke(&target, which, actor)
}

/// `user.password_reset_link` (plan 9-2, owner answer Q1): a reset token of the user, as R45 makes it, with no mail.
/// The answer `{token, link, expiresAt}` is the only copy of the token; `link` is `None` when the app set no URL
/// template of the kind. An invited user is refused: only the invite makes an invited user active.
///
/// # Errors
///
/// `not_found`, `forbidden` (a user actor, spec 6), `conflict` (the user is invited), `user_disabled`, `storage`.
pub fn user_password_reset_link(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<InviteAnswer> {
    let id = auth.resolve_user(user)?;
    let issued = auth.password_reset_link_from(actor, None, &id, SendMail::default(), &cli_source())?;
    Ok(InviteAnswer::from(issued))
}

/// `user.reset_mfa` (`ferrobase auth reset-mfa`, spec 19.4): the TOTP enrolment and the recovery codes of the user go,
/// each session and pending step ends, each open mail token goes, with the event `mfa.reset` of the actor and the notice
/// mail `MfaReset` to the user. The CLI may do it to each user, a superuser too. Returns the count of the sessions that
/// ended.
///
/// # Errors
///
/// `not_found`, `forbidden` (a user actor, spec 6 and 19.4), `storage`.
pub fn user_reset_mfa(auth: &Auth, actor: &Actor, user: &str) -> AuthResult<usize> {
    let id = auth.resolve_user(user)?;
    user_reset_mfa_from(auth, actor, None, &id, &cli_source())
}

/// [`user_reset_mfa`] of the user `id`, with the source of the request in the event (R46). The route checks step-up.
/// `by` is the signed-in user who causes the write ([`Auth::admin_writer`]).
pub(crate) fn user_reset_mfa_from(auth: &Auth, actor: &Actor, by: Option<User>, id: &str, source: &Source) -> AuthResult<usize> {
    auth.permit(actor, id, Act::ResetMfa)?;
    let service = auth.arc()?;
    auth.admin_write_step();
    let (now, actor, target, source) = (auth.timer.now_ms(), actor.clone(), id.to_string(), source.clone());
    let (refusal, first) = checked(auth, &actor, &target, Act::ResetMfa);
    let (_, ended) = auth
        .db
        .system_write_checked_by(actor.audit_kind(), by, first, Vec::new(), move |tx| {
            let ended = service.end_all_in(tx, &ferrobase_data::UserId::from(target.clone()), "mfa_reset", now)?;
            // As in R14: the account is taken back, so the push devices go with the sessions.
            tx.execute("DELETE FROM _push_devices WHERE user = ?1", [&target])?;
            tx.execute("DELETE FROM _totp WHERE user = ?1", [&target])?;
            tx.execute("DELETE FROM _recovery_codes WHERE user = ?1", [&target])?;
            // A change of trust (spec 15.3; plan Correction 29).
            crate::mail_tokens::revoke_all(tx, &target)?;
            note_from(tx, "mfa.reset", Some(&target), &actor, now, json!({}), &source)?;
            Ok(ended)
        })
        .map_err(|error| refusal.or(error, storage))?;
    let count = ended.len();
    auth.after_end(ended);
    if let Ok(view) = auth.user_view(id)
        && let Some(email) = &view.email
    {
        auth.send_mail(auth.notice_mail(crate::mail::MailKind::MfaReset, email, Some(&view.name)));
    }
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
    let new =
        NewSession { user: &id, kind: SessionKind::User, method: "cli", mfa: false, request: &request, actor: Some(actor), package: None };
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
/// `not_allowed` (a package actor), `storage`.
pub fn key_rotate(auth: &Auth, actor: &Actor) -> AuthResult<String> {
    no_package(actor)?;
    // One key op at a time: a master key rotation must not run between the seal of the new key and its commit.
    let _one = auth.key_ops.lock().unwrap_or_else(PoisonError::into_inner);
    let kid = auth.keys.rotate(&auth.db, &auth.master())?;
    let (now, kind, actor, detail) = (auth.timer.now_ms(), actor.audit_kind(), actor.clone(), json!({"kid": kid}));
    auth.db.system_write_as(kind, Vec::new(), move |tx| note(tx, "key.rotated", None, &actor, now, detail)).map_err(storage)?;
    Ok(kid)
}

/// The answer of `key.rotate_master`. It never holds a key (review 12, item 1).
#[derive(Debug)]
pub struct MasterRotated {
    /// The count of the wrapped values that were sealed again.
    pub rewrapped: usize,
}

/// `key.rotate_master` (spec 10): a new master key, while the server runs. With `env_key` (`--to-env`) the new key is
/// the caller's: the CLI made it and wrote it to its `--key-out` file before it sent the op, so a lost answer loses no
/// key (review 12, item 1); with `None` the server makes it. The order:
///
/// 1. Without `env_key`, `<data>/secret.key` must hold the key of the server (else the next start would not read the
///    new key), and the new key goes to `<data>/secret.key.new` (mode 0600, synced).
/// 2. One write transaction: each value of [`WRAPPED`](crate::secrets::WRAPPED) is opened with the old key and sealed
///    with the new one (the family keys of the sessions too, so reuse detection holds over the rotation); the grace pairs
///    of the sessions are erased (they are not sealed again); the check value becomes the one of the new key; the event
///    `key.master_rotated`. A value that does not open rolls it all back. At the end of the transaction, on the writer, the server takes the new key in memory: each write after
///    the commit seals with the new key, and each one before it sealed with the old key.
/// 3. After the commit, the new file takes the name `secret.key`. With `env_key`, `secret.key` becomes a marker that
///    names `FERROBASE_SECRET_KEY` (review 12, item 5): a start without the variable then says where the key is.
///
/// With `env_key` no key file is written. Sessions, access tokens and the signing keys stay; each app password is
/// deleted in the transaction of step 2 (its MAC needs the old key). On an error nothing
/// changes: no row, no file, and the key in memory.
///
/// # Errors
///
/// `not_allowed` (a package actor); `invalid_request` when the key file does not hold the key of the server and
/// `env_key` is `None`; `storage` when a value does not open or a file cannot be written; [`KEY_MARKER_FAILED`] when the
/// rotation with `env_key` committed and only the marker cannot be written (the only failure after the commit: the data
/// needs the new key now).
pub fn key_rotate_master(auth: &Auth, actor: &Actor, env_key: Option<Zeroizing<[u8; 32]>>) -> AuthResult<MasterRotated> {
    no_package(actor)?;
    let _one = auth.key_ops.lock().unwrap_or_else(PoisonError::into_inner);
    let to_env = env_key.is_some();
    let (data, before) = (auth.data_dir().to_path_buf(), auth.master());
    if !to_env && !crate::secrets::key_file_holds(&data, &before)? {
        return Err(invalid_request(
            "the key file of the data directory does not hold the key of this server (its key comes from \
             FERROBASE_SECRET_KEY): rotate with --to-env",
        ));
    }
    let bytes = match env_key {
        Some(key) => key,
        None => Zeroizing::new(random::bytes::<32>()?),
    };
    let new = Arc::new(MasterKey::from_bytes(&bytes)?);
    if to_env {
        // Before the commit: a failure of the marker after the commit then loses no state (review 14, item 2).
        crate::secrets::write_pending_env(&data)?;
    } else {
        crate::secrets::write_new_key_file(&data, &bytes)?;
    }
    let (service, now, actor) = (auth.arc()?, auth.timer.now_ms(), actor.clone());
    let (old, sealed_by) = (before.clone(), new.clone());
    let committed = auth.db.system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
        let failed = |error: AuthError| WriteError::Storage(error.message);
        if !Arc::ptr_eq(&service.master(), &old) {
            return Err(WriteError::Storage("the master key changed during the rotation".into()));
        }
        let rewrapped = crate::secrets::rewrap_all(tx, &old, &sealed_by, &service.package_wrapped()).map_err(failed)?;
        tx.execute("UPDATE _sessions SET grace_pair = NULL WHERE grace_pair IS NOT NULL", [])?;
        // The sub-key of the app passwords changes, so no stored MAC can match again (plan dav-1a, ruling 14): each row
        // goes, as a change that the clients see, and the trigger revokes each secret. A silent refusal of each device
        // would look like a wrong password.
        tx.execute("DELETE FROM app_passwords", [])?;
        crate::secrets::rebind(tx, &old, &sealed_by).map_err(|error| WriteError::Storage(error.to_string()))?;
        // A rotation is a response to a key that someone may know. So each step-up grant ends with it (plan G16 PR 2,
        // owner item O6). The end is in this transaction, so no grant is used after the commit.
        crate::operator_grants::end_grants_in(tx, "key_rotated", now)?;
        note(tx, "key.master_rotated", None, &actor, now, json!({"rewrapped": rewrapped, "toEnv": to_env}))?;
        // The last step on the writer: a write after the commit seals with the new key.
        service.replace_master(sealed_by);
        Ok(rewrapped)
    });
    let rewrapped = match committed {
        Ok((_, rewrapped)) => {
            // The keys and the keyed hashes of the credential cache are of the old key (plan dav-1a, ruling 2).
            auth.clear_basic_cache();
            rewrapped
        }
        Err(error) => {
            // A commit that failed after the swap: the old key comes back.
            if Arc::ptr_eq(&auth.master(), &new) {
                auth.replace_master(before);
            }
            if to_env {
                if let Err(failure) = crate::secrets::remove_pending_env(&data) {
                    tracing::warn!(error = %failure.message, "the pending file of a rotation that did not commit stays; the next start removes it");
                }
            } else {
                crate::secrets::remove_new_key_file(&data);
            }
            // Not the wrapper of the sessions: the message can name the `_secrets` row that stopped the rotation.
            return Err(AuthError::storage(format!("the master key rotation did not commit: {error}")));
        }
    };
    if to_env {
        // Its own code, so the CLI does not say that the --key-out file was not used (review 13, item 3). The pending
        // file stays then: a start and `reset-secrets` read it.
        crate::secrets::write_env_marker(&data).map_err(|error| AuthError::new(KEY_MARKER_FAILED, 500, error.message))?;
        if let Err(failure) = crate::secrets::remove_pending_env(&data) {
            tracing::warn!(error = %failure.message, "the pending file of a committed rotation stays; the next start with the key removes it");
        }
    } else {
        crate::secrets::install_new_key_file(&data)?;
    }
    tracing::info!(rewrapped, to_env, "rotated the master key");
    Ok(MasterRotated { rewrapped })
}

/// `ferrobase auth reset-secrets` (spec 10), for a lost master key, with no server: the caller holds the lock of the
/// data directory and opened `db` with `install`. A new master key and a new signing key; the rows of each keyed table
/// (TOTP enrolments, provider secrets, stored configuration secrets, open provider flows, pending steps, OTP codes), each recovery code and each
/// app password are deleted; each live session ends (`secrets_reset`), and the secrets of each session row are erased; the event
/// `secrets.reset`. The key file is written with the order of a rotation: `secret.key.new`, the commit, the rename.
///
/// # Errors
///
/// `invalid_request` when `secret.key` holds a key that fits the check value (review 12, item 8: the key is not lost),
/// or holds the marker of a rotation with `--to-env` (review 13, item 2: the key is in `FERROBASE_SECRET_KEY`);
/// `storage` when the database or a file cannot be written. Nothing changes then.
pub fn reset_secrets(data: &Path, db: &Database, clock: &dyn Clock, packages: &[PackageWrapped]) -> AuthResult<Vec<String>> {
    if crate::secrets::key_file_is_env_marker(data) {
        return Err(invalid_request(
            "secret.key holds the marker of a rotation with --to-env: the master key is not lost, it is in the variable \
             FERROBASE_SECRET_KEY (the --key-out file of that rotation holds it). Nothing was changed; start the server \
             with that variable set",
        ));
    }
    if crate::secrets::key_file_fits(data, db)? {
        return Err(invalid_request(
            "the master key in secret.key fits this database: it is not lost, and a reset would only delete the TOTP \
             enrolments, recovery codes and provider secrets and end each session. Nothing was changed; to replace a key \
             that is fine, use rotate-master-key",
        ));
    }
    let bytes = Zeroizing::new(random::bytes::<32>()?);
    let new = Arc::new(MasterKey::from_bytes(&bytes)?);
    crate::secrets::write_new_key_file(data, &bytes)?;
    let (now, sealed_by) = (clock.now_ms(), new.clone());
    let actor = Actor::Cli { uid: crate::control::own_uid() };
    let packages = packages.to_vec();
    let committed = db.system_write(Vec::new(), move |tx| {
        let failed = |error: AuthError| WriteError::Storage(error.message);
        // The keys only, never a value; read in this transaction, before the delete.
        let keys: Vec<String> =
            tx.prepare("SELECT key FROM _secrets ORDER BY key")?.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        for table in crate::secrets::KEYED_TABLES {
            // The table name is a constant of the secrets module.
            tx.execute(&format!("DELETE FROM \"{table}\""), [])?;
        }
        // The sealed values of the Rust packages (ruling 5 of plan mail-1b): each `reset` of a decl, under its layer.
        crate::secrets::reset_packages(tx, &packages).map_err(failed)?;
        tx.execute("DELETE FROM _recovery_codes", [])?;
        // As in a master key rotation (plan dav-1a, ruling 14): no stored MAC of an app password can match the new key.
        // The trigger revokes each secret now; its change rows wait for the next start, which writes the events.
        tx.execute("DELETE FROM app_passwords", [])?;
        let kid = crate::keys::insert_new(tx, &sealed_by, now).map_err(failed)?;
        let ended = tx.execute("UPDATE _sessions SET ended_at = ?1, ended_reason = 'secrets_reset' WHERE ended_at IS NULL", [now])?;
        // This end does not go through `end_one_in`, so it ends the step-up grants itself (plan G16 PR 2, ruling 9).
        crate::operator_grants::end_grants_in(tx, "secrets_reset", now)?;
        tx.execute("UPDATE _sessions SET grace_pair = NULL, family_key = NULL WHERE grace_pair IS NOT NULL OR family_key IS NOT NULL", [])?;
        // The devices of the ended sessions go. A device of an API token stays: the reset does not revoke the token.
        tx.execute("DELETE FROM _push_devices WHERE session IN (SELECT id FROM _sessions WHERE ended_at IS NOT NULL)", [])?;
        // And their dead pairs, as at each session end (G114 spec 4.3).
        tx.execute("DELETE FROM _session_dead_pairs WHERE session IN (SELECT id FROM _sessions WHERE ended_at IS NOT NULL)", [])?;
        tx.execute("DELETE FROM _meta WHERE key = 'auth_key_check'", [])?;
        sealed_by.binding().write(tx).map_err(|error| WriteError::Storage(error.to_string()))?;
        note(tx, "secrets.reset", None, &actor, now, json!({"kid": kid, "sessionsEnded": ended, "secretsDeleted": keys}))?;
        Ok(keys)
    });
    let deleted = match committed {
        Ok((_, keys)) => keys,
        Err(error) => {
            crate::secrets::remove_new_key_file(data);
            return Err(storage(error));
        }
    };
    crate::secrets::install_new_key_file(data)?;
    tracing::info!(secrets = deleted.len(), "reset the secrets: a new master key and a new signing key");
    Ok(deleted)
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
                "SELECT id, at, event, actor, session, api_token, ip, user_agent, detail, user FROM _auth_events \
                 WHERE (?1 IS NULL OR user = ?1) AND (?2 IS NULL OR event = ?2) AND (?3 IS NULL OR at >= ?3) \
                 ORDER BY id DESC LIMIT ?4",
            )?
            .query_map(params![user, event, since, i64::from(limit)], |row| {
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
/// `not_allowed` (a package actor); `shard_level_key` in an org of a shard for a key of the shard or a key that the
/// supervisor set (plan 9-1, ruling 3); `invalid_request` for an unknown key or a value of another type, `storage`.
pub fn settings_set(auth: &Auth, actor: &Actor, key: &str, value: Value) -> AuthResult<Value> {
    org_setting_write(auth, actor, key, value, None)
}

/// The check of [`operator_mfa_set`] that a dry run also needs: `requireMfa` is not a held key of an org of a shard.
/// The caller checks the group of the actor first.
///
/// # Errors
///
/// `shard_level_key`.
pub fn operator_mfa_check(auth: &Auth) -> AuthResult<()> {
    auth.refuse_held_key("requireMfa")
}

/// `requireMfa` by an operator (the settings screen of an app): [`settings_set`] for a user who holds the group `mfa`,
/// read again in the write, with the event `operator.mfa.set` beside `mfa.required_changed`.
///
/// # Errors
///
/// - `not_allowed`: an impersonation or package session, or a package actor.
/// - `forbidden`: the actor does not hold `mfa`, before the write or in it; with the bounded refusal event.
/// - `shard_level_key`: as [`settings_set`].
/// - `session_ended`, `invalid_token`, `user_disabled`: the session or the token of the actor ended, or the user is
///   disabled.
/// - `storage`, `read_only`.
pub fn operator_mfa_set(auth: &Auth, actor: &Actor, kind: SessionKind, value: bool, source: &Source) -> AuthResult<Value> {
    refuse_limited_session(kind)?;
    let need = WriteNeed::Groups(vec![OperatorGroup::Mfa]);
    let refused = |error: AuthError| {
        if error.code == "forbidden" {
            auth.operator_refused(actor, MFA_EVENT, Some(&OperatorGroup::Mfa), Some("set"), source);
        }
        error
    };
    // Before the check of the held keys, so that a user who may not write learns nothing of them.
    require(&need, actor, kind, &auth.operator_groups(actor)).map_err(refused)?;
    let operator = OperatorWrite { need, kind, source: source.clone() };
    org_setting_write(auth, actor, "requireMfa", Value::Bool(value), Some(operator)).map_err(refused)
}

/// The event of [`operator_mfa_set`].
const MFA_EVENT: &str = "operator.mfa.set";

/// What the operator path adds to a write of an org setting.
struct OperatorWrite {
    need: WriteNeed,
    kind: SessionKind,
    source: Source,
}

/// The write of [`settings_set`] and of [`operator_mfa_set`].
fn org_setting_write(auth: &Auth, actor: &Actor, key: &str, value: Value, operator: Option<OperatorWrite>) -> AuthResult<Value> {
    no_package(actor)?;
    auth.refuse_held_key(key)?;
    if key != "requireMfa" {
        return Err(invalid_request("the org settings are: requireMfa"));
    }
    if !value.is_boolean() {
        return Err(invalid_request("requireMfa is true or false"));
    }
    let service = auth.arc()?;
    let refusal = Refusal::default();
    let kept = refusal.clone();
    let (now, acting, stored) = (auth.timer.now_ms(), actor.clone(), value.clone());
    auth.db
        .system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
            let actor = match &operator {
                Some(operator) => {
                    let actor = actor_in(tx, &acting, now).map_err(|error| kept.refuse(error))?;
                    require(&operator.need, &actor, operator.kind, &service.operator_groups(&actor)).map_err(|error| kept.refuse(error))?;
                    actor
                }
                None => acting,
            };
            OrgSettings::set(tx, "requireMfa", &stored, now).map_err(|error| WriteError::Storage(error.message))?;
            let from = operator.as_ref().map_or_else(cli_source, |operator| operator.source.clone());
            note_from(tx, "mfa.required_changed", None, &actor, now, json!({"value": stored}), &from)?;
            if operator.is_some() {
                let group = OperatorGroup::Mfa.name();
                let event = OperatorEvent {
                    at: now,
                    actor: &actor,
                    source: &from,
                    group: &group,
                    function: Some("set"),
                    outcome: "ok",
                    extra: json!({"value": stored}),
                };
                record_operator_in(tx, MFA_EVENT, event)?;
            }
            Ok(())
        })
        .map_err(|error| refusal.or(error, storage))?;
    Ok(json!({"key": key, "value": value}))
}

#[cfg(test)]
mod tests {
    use ferrobase_data::WriteError;

    use super::map_guard;

    /// Spec 6a: the aborts of the triggers `users_deleted_final` and `users_no_raw_delete` become codes of the same
    /// names; the codes of spec 6 stay.
    #[test]
    fn map_guard_names_each_abort_of_the_user_triggers() {
        for (abort, code, status) in [
            ("user_deleted", "user_deleted", 409),
            ("user_delete_refused", "user_delete_refused", 403),
            ("last_superuser", "last_superuser", 409),
            ("last_owner", "last_owner", 409),
            ("disk I/O error", "storage", 500),
        ] {
            let error = map_guard(WriteError::Storage(abort.to_string()));
            assert_eq!((error.code, error.status), (code, status), "{abort}");
        }
    }

    /// Gap G62: a seat refusal keeps the app's message and the code `seat_refused` (402), also when the message holds the
    /// name of an abort; a failed seat check is `seat_check_failed` (503).
    #[test]
    fn map_guard_keeps_the_seat_errors() {
        let message = "last_owner: UNIQUE constraint failed: the plan is full";
        let refused = map_guard(WriteError::SeatRefused { message: message.to_string() });
        assert_eq!((refused.code, refused.status, refused.message.as_str()), ("seat_refused", 402, message));
        let failed = map_guard(WriteError::SeatCheckFailed);
        assert_eq!((failed.code, failed.status), ("seat_check_failed", 503));
    }

    /// A restrict relation that blocks the delete of a `users` row is `user_referenced` (409) with the detail `{id}`; a
    /// blocked delete of another collection stays `storage`.
    #[test]
    fn map_guard_names_a_restrict_relation_on_a_user() {
        let referenced = |collection: &str| WriteError::Referenced {
            collection: ferrobase_data::CollectionName::parse(collection).expect("a name"),
            id: "u1".into(),
        };
        let user = map_guard(referenced("users"));
        assert_eq!((user.code, user.status), ("user_referenced", 409));
        assert_eq!(user.detail.as_deref(), Some(&serde_json::json!({"id": "u1"})));
        let note = map_guard(referenced("notes"));
        assert_eq!((note.code, note.status), ("storage", 500));
    }
}
