//! Who manages users (spec 6), and the reads of the admin routes R39 and R48 (spec 12.7). [`allow`] is the one check of
//! an actor on a target; each op of [`ops`](crate::ops) calls it when the actor is a user, and the admin routes call it
//! for the actor alone before they read a target.
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::WriteError;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::Serialize;
use serde_json::Value;

use crate::{
    AuthError, AuthResult,
    account::{EventView, EventsPage},
    service::{Actor, Auth},
    sessions::storage,
    settings::AuthSettings,
};

/// What an actor does to a user (spec 6, 12.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act<'a> {
    /// Reads the private fields (R39).
    Read,
    /// Changes the name, or enables the user (R43).
    Change,
    /// Disables the user (R43 `disabled: true`, a package's disable). A user actor has the rule of [`Act::Change`]; it is
    /// the one act of `Actor::Package` (plan mail-1b, ruling 7).
    Disable,
    /// Gives this role (R43 `role`).
    GiveRole(&'a str),
    /// Changes `superuser` (R43 `superuser`).
    SetSuperuser,
    /// Deletes the user (R44).
    Delete,
    /// Ends each session of the user (R47).
    EndSessions,
    /// Makes a password reset link (R45).
    ResetPassword,
    /// Removes the second factor (R46).
    ResetMfa,
    /// Invites a new user with this role (R40, `user.create` with `invite`).
    Invite {
        /// The role of the new user.
        role: &'a str,
    },
    /// Makes a new invite token of an invited user, or ends it (R41, R42): the rule of an invite with the target's own
    /// role.
    Reinvite,
}

/// The target of an act: the fields of `users` that [`allow`] reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRow {
    /// The id.
    pub id: String,
    /// The role.
    pub role: String,
    /// True for a superuser.
    pub superuser: bool,
}

/// The act of each admin route that names a role or a target, by its id in [`ROUTES`](crate::http::ROUTES).
pub const ACTS_BY_ROUTE: &[(&str, &str)] = &[
    ("R40", "Invite"),
    ("R41", "Reinvite"),
    ("R42", "Reinvite"),
    ("R43", "Change"),
    ("R44", "Delete"),
    ("R45", "ResetPassword"),
    ("R46", "ResetMfa"),
    ("R47", "EndSessions"),
];

fn forbidden() -> AuthError {
    AuthError::new("forbidden", 403, "the caller cannot do this to this user")
}

/// Spec 6: a superuser passes each act, also on a superuser; a manager passes when the target is no superuser and its
/// role is strictly below the own role, and a given role is strictly below the own role; `Actor::Cli` and
/// `Actor::System` pass; `Actor::Package` passes [`Act::Disable`] and no other act (plan mail-1b, ruling 7). A manager is a user whose role is in `auth.managerRoles` and in `auth.roles`; a role that is
/// not in `auth.roles` is below each listed role. A manager reads each user (R39 lists them all).
///
/// The own row: no user changes the own name, `disabled`, role or `superuser` through a route, nor removes the own
/// second factor or makes the own reset link (the own routes R7, R13 and R27 do these with their own checks). The own
/// row may be read, its sessions ended, and, by a superuser, deleted: the last-superuser guard still holds then.
///
/// # Errors
///
/// `forbidden` (403); `not_allowed` (403) for a package actor and an act that is not [`Act::Disable`].
pub fn allow(settings: &AuthSettings, actor: &Actor, target: Option<&UserRow>, act: Act<'_>) -> AuthResult<()> {
    let (id, superuser, role, api_token) = match actor {
        Actor::User { id, superuser, role, api_token, .. } => (id, superuser, role, api_token),
        // The narrow write of a package (plan mail-1b, ruling 7): a disable, and no other act.
        Actor::Package { .. } if act == Act::Disable => return Ok(()),
        Actor::Package { .. } => return Err(AuthError::new("not_allowed", 403, "a package may only disable a user")),
        Actor::Cli { .. } | Actor::System => return Ok(()),
    };
    // The scope `admin` of an API token works only while its user is a superuser (spec 22).
    if *api_token && !*superuser {
        return Err(forbidden());
    }
    let own = target.is_some_and(|target| target.id == id.as_str());
    let rank = settings.role_rank(role);
    let manager = rank < settings.roles.len() && settings.manager_roles.iter().any(|each| each == role);
    let below = |other: &str| settings.role_rank(other) > rank;
    let target_below = target.is_none_or(|target| !target.superuser && below(&target.role));
    let passes = match act {
        Act::Change | Act::Disable | Act::GiveRole(_) | Act::SetSuperuser | Act::ResetPassword | Act::ResetMfa if own => false,
        _ if *superuser => true,
        Act::Read => manager,
        Act::SetSuperuser => false,
        Act::GiveRole(given) | Act::Invite { role: given } => manager && target_below && below(given),
        Act::Change | Act::Disable | Act::Delete | Act::EndSessions | Act::ResetPassword | Act::ResetMfa | Act::Reinvite => {
            manager && target_below
        }
    };
    if passes { Ok(()) } else { Err(forbidden()) }
}

/// The refusal of a check inside a write transaction: the check gives the writer an error, so that the batch rolls
/// back, and keeps its auth error here for the caller.
#[derive(Clone, Default)]
pub(crate) struct Refusal(Arc<Mutex<Option<AuthError>>>);

impl Refusal {
    /// Keeps `error` and gives the writer an error that rolls the batch back.
    pub(crate) fn refuse(&self, error: AuthError) -> WriteError {
        let message = format!("refused: {}", error.code);
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
        WriteError::Storage(message)
    }

    /// The error of a write that failed: the kept refusal, else `other` of the write error.
    pub(crate) fn or(&self, error: WriteError, other: impl FnOnce(WriteError) -> AuthError) -> AuthError {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_else(|| other(error))
    }
}

/// The actor as it is in `tx` at `now` (review 20, item 1): a user actor is read again from its session row, which must
/// not have ended, and from its user row, which must not be disabled. Another actor stays as it is.
///
/// # Errors
///
/// `session_ended`, `invalid_token`, `user_disabled`, `storage`.
pub(crate) fn actor_in(tx: &Connection, actor: &Actor, now: i64) -> AuthResult<Actor> {
    let Actor::User { id, session, api_token, .. } = actor else { return Ok(actor.clone()) };
    let read = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
    let found: Option<(String, bool, bool)> = if *api_token {
        // An API token actor is read again from its token row, which must not be revoked or expired (spec 22; the
        // ruling after Task 28).
        tx.query_row(
            "SELECT u.role, u.superuser, u.disabled FROM _api_tokens t JOIN users u ON u.id = t.user \
             WHERE t.id = ?1 AND t.user = ?2 AND t.kind = 'personal' AND t.revoked_at IS NULL \
             AND (t.expires_at IS NULL OR t.expires_at > ?3)",
            params![session, id.as_str(), now],
            read,
        )
    } else {
        tx.query_row(
            "SELECT u.role, u.superuser, u.disabled FROM _sessions s JOIN users u ON u.id = s.user \
             WHERE s.id = ?1 AND s.user = ?2 AND s.ended_at IS NULL",
            params![session, id.as_str()],
            read,
        )
    }
    .optional()
    .map_err(storage)?;
    match found {
        None if *api_token => Err(AuthError::new("invalid_token", 401, "the API token ended")),
        None => Err(AuthError::new("session_ended", 401, "the session ended")),
        Some((_, _, true)) => Err(AuthError::new("user_disabled", 403, "the user is disabled")),
        Some((role, superuser, false)) => {
            Ok(Actor::User { id: id.clone(), session: session.clone(), superuser, role, api_token: *api_token })
        }
    }
}

/// The target `id` as it is in `tx`. A deleted row is no target (spec 6a, ruling 5): each admin op on it is `not_found`.
///
/// # Errors
///
/// `not_found`, `storage`.
pub(crate) fn target_in(tx: &Connection, id: &str) -> AuthResult<UserRow> {
    tx.query_row("SELECT id, role, superuser FROM users WHERE id = ?1 AND deleted = 0", [id], |row| {
        Ok(UserRow { id: row.get(0)?, role: row.get(1)?, superuser: row.get(2)? })
    })
    .optional()
    .map_err(storage)?
    .ok_or_else(|| AuthError::new("not_found", 404, "no such user"))
}

/// The check of an op of `actor` on the user `target` inside the op's write transaction, before its write (review 20,
/// item 1; the ruling after Task 20): the actor and the target are read again there, so a change of either that
/// commits between the op's first reads and its write cannot slip through. A user actor must still be a manager or a
/// superuser ([`Act::Read`]) and pass each act of `acts` on the target. The target must exist; `None` reads none.
/// `now` is the time of the write: the caller reads its clock inside the write.
///
/// # Errors
///
/// `session_ended`, `invalid_token`, `user_disabled`, `forbidden`, `not_found`, `storage`.
pub(crate) fn check_in(
    settings: &AuthSettings,
    tx: &Connection,
    actor: &Actor,
    target: Option<&str>,
    acts: &[Act<'_>],
    now: i64,
) -> AuthResult<()> {
    let actor = actor_in(tx, actor, now)?;
    let row = target.map(|id| target_in(tx, id)).transpose()?;
    match actor {
        Actor::User { .. } => {
            allow(settings, &actor, None, Act::Read)?;
            for act in acts {
                allow(settings, &actor, row.as_ref(), *act)?;
            }
        }
        // A package passes its one act only (plan mail-1b, ruling 7).
        Actor::Package { .. } => {
            for act in acts {
                allow(settings, &actor, row.as_ref(), *act)?;
            }
        }
        Actor::Cli { .. } | Actor::System => {}
    }
    Ok(())
}

/// The most users of one page of R39, and the count when the request names none.
pub const USERS_PAGE: u32 = 100;

/// One user of R39 (spec 12.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminUserView {
    /// The id.
    pub id: String,
    /// The shown name.
    pub name: String,
    /// The email.
    pub email: Option<String>,
    /// The username.
    pub username: Option<String>,
    /// The role.
    pub role: String,
    /// True for a superuser.
    pub superuser: bool,
    /// True when the user is disabled.
    pub disabled: bool,
    /// True when the email is verified.
    pub email_verified: bool,
    /// `deleted` (spec 6a); `disabled`; `invited` (no password, no provider identity and no mark of a forced provider
    /// remove: the user did not accept the invite, spec 16.1); else `active`.
    pub state: &'static str,
    /// True when the user has a confirmed TOTP enrolment.
    pub mfa_enrolled: bool,
    /// The start of the user's last session that is not a CLI token, in milliseconds.
    pub last_sign_in_at: Option<i64>,
}

/// A page of R39: the users in id order, and the `after` of the next page (`None` at the end).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsersPage {
    /// The users.
    pub users: Vec<AdminUserView>,
    /// The `after` of the next page.
    pub next: Option<String>,
}

impl Auth {
    /// The target of an act: the row of `id`, read as [`target_in`] reads it (a deleted row is `not_found`).
    ///
    /// # Errors
    ///
    /// `not_found`, `storage`.
    pub(crate) fn target_row(&self, id: &str) -> AuthResult<UserRow> {
        let id = id.to_string();
        self.db.auth_read(move |conn| Ok(target_in(conn, &id))).map_err(storage)?
    }

    /// [`allow`] for `actor` on the user `id`. A package actor passes [`Act::Disable`] only, with no read; the CLI and
    /// the system pass with no read.
    ///
    /// # Errors
    ///
    /// `not_found` for a user actor and an unknown target, `forbidden`, `not_allowed` (a package actor), `storage`.
    pub(crate) fn permit(&self, actor: &Actor, id: &str, act: Act<'_>) -> AuthResult<()> {
        match actor {
            Actor::User { .. } => {
                let target = self.target_row(id)?;
                allow(&self.settings, actor, Some(&target), act)
            }
            Actor::Package { .. } => allow(&self.settings, actor, None, act),
            Actor::Cli { .. } | Actor::System => Ok(()),
        }
    }

    /// [`Auth::permit`] for the tests of the package actor. Only in a build with the feature `test-support`: the other
    /// crates never call the check alone, only the writes that run it.
    ///
    /// # Errors
    ///
    /// As [`Auth::permit`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn permit_for_tests(&self, actor: &Actor, id: &str, act: Act<'_>) -> AuthResult<()> {
        self.permit(actor, id, act)
    }

    /// R39: a page of the users in id order, after the id `after`. With `deleted` false the page leaves out the deleted
    /// rows; with `deleted` true it has only them (spec 6a, ruling 9). The caller checks that only a superuser asks for
    /// the deleted rows.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn admin_users(&self, after: Option<String>, limit: u32, deleted: bool) -> AuthResult<UsersPage> {
        let limit = i64::from(limit.clamp(1, USERS_PAGE));
        let mut users: Vec<AdminUserView> = self
            .db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT u.id, u.name, u.email, u.username, u.role, u.superuser, u.disabled, u.email_verified, \
                     coalesce((SELECT password IS NOT NULL OR lost_method_at IS NOT NULL FROM _credentials WHERE user = u.id), 0) \
                       OR EXISTS (SELECT 1 FROM _oauth_identities WHERE user = u.id), \
                     EXISTS (SELECT 1 FROM _totp WHERE user = u.id AND confirmed_at IS NOT NULL), \
                     (SELECT max(created_at) FROM _sessions WHERE user = u.id AND kind = 'user' AND method <> 'cli'), \
                     u.deleted \
                     FROM users u WHERE (?1 IS NULL OR u.id > ?1) AND u.deleted = ?3 ORDER BY u.id LIMIT ?2",
                )?
                .query_map(params![after, limit + 1, deleted], |row| {
                    let disabled: bool = row.get(6)?;
                    let can_sign_in: bool = row.get(8)?;
                    let row_deleted: bool = row.get(11)?;
                    // A deleted row is disabled too: its state comes first (ruling 1).
                    let state = if row_deleted {
                        "deleted"
                    } else if disabled {
                        "disabled"
                    } else if can_sign_in {
                        "active"
                    } else {
                        "invited"
                    };
                    Ok(AdminUserView {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        email: row.get(2)?,
                        username: row.get(3)?,
                        role: row.get(4)?,
                        superuser: row.get(5)?,
                        disabled,
                        email_verified: row.get(7)?,
                        state,
                        mfa_enrolled: row.get(9)?,
                        last_sign_in_at: row.get(10)?,
                    })
                })?
                .collect()
            })
            .map_err(storage)?;
        let more = i64::try_from(users.len()).unwrap_or(i64::MAX) > limit;
        users.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let next = if more { users.last().map(|user| user.id.clone()) } else { None };
        Ok(UsersPage { users, next })
    }

    /// R48: a page of the events of each user, newest first, before the event id `before`, with the filters `user` and
    /// `event`.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn admin_events(&self, user: Option<String>, event: Option<String>, before: Option<i64>, limit: u32) -> AuthResult<EventsPage> {
        let before = before.unwrap_or(i64::MAX);
        let limit = i64::from(limit.clamp(1, crate::account::EVENTS_PAGE));
        let mut events: Vec<EventView> = self
            .db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT id, at, event, actor, session, api_token, ip, user_agent, detail, user FROM _auth_events \
                     WHERE (?1 IS NULL OR user = ?1) AND (?2 IS NULL OR event = ?2) AND id < ?3 ORDER BY id DESC LIMIT ?4",
                )?
                .query_map(params![user, event, before, limit + 1], |row| {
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
}
