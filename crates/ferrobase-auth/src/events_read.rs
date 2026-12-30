//! The read of the auth event log `_auth_events` by a superuser and by a manager (R48; the server call
//! `ctx.auth.events`). A superuser reads each row. A manager reads the manager view: the kinds of [`MANAGER_EVENTS`]
//! about the own user and about each user that is not a superuser, of any role (spec 23.1 term 2, owner decision
//! 2026-12-23; the act-on rule of spec 6 is narrower and stays for acts), with no row of a superuser time, the request
//! fields of another actor blank, and only the listed detail keys. A role can hold operator groups
//! (`operator.permissions`). Such a role reads the operator events of its groups, of each actor (owner answer S8). It
//! sees only the keys of [`OPERATOR_EVENTS`] (plan G16 PR 2, ruling 13). Each term is in one static SQL statement with
//! bound values. The projection of the detail is in Rust after the read.
use std::sync::Arc;

use ferrobase_data::{AuditReader, AuditReaderCheck};
use rusqlite::{OptionalExtension as _, params};
use serde_json::{Map, Value};

use crate::{
    AuthError, AuthResult,
    account::{EVENTS_PAGE, EventView, EventsPage},
    events::EVENTS,
    manage::is_manager,
    operator::{GroupSet, OPERATOR_EVENTS},
    service::{Actor, Auth},
    sessions::storage,
    settings::AuthSettings,
};

/// The kinds that a manager reads, each with the detail keys that a manager reads. It is an allowlist: a kind that is
/// not here is for a superuser only, and a key that is not here is dropped. No listed key holds a token, a code, a
/// password, a hash or key material.
pub const MANAGER_EVENTS: &[(&str, &[&str])] = &[
    ("sign_in", &["method", "mfa"]),
    ("sign_in.failed", &["method", "purpose", "protocol", "reason"]),
    ("sign_in.failed_suppressed", &["method", "purpose", "protocol", "reason", "count"]),
    ("sign_out", &[]),
    ("sign_out.all", &["apiTokens"]),
    ("session.reuse", &["session", "cause"]),
    ("session.reissue", &["session", "generation", "reissues", "cause"]),
    ("session.late_refresh", &["session", "generation"]),
    ("session.expired", &["reason"]),
    ("password.changed", &[]),
    ("password.reset", &[]),
    ("password.set", &[]),
    ("password.reset_link", &["by", "sendMail", "sendTo"]),
    ("email.change_requested", &["old", "new"]),
    ("email.changed", &["old", "new"]),
    ("email.verified", &["address"]),
    ("mfa.enabled", &[]),
    ("mfa.disabled", &[]),
    ("mfa.reset", &[]),
    ("mfa.recovery_regenerated", &[]),
    ("mfa.recovery_used", &["codesLeft"]),
    ("invite.created", &["role", "sendMail", "again"]),
    ("invite.revoked", &[]),
    ("invite.accepted", &["emailVerified", "provider"]),
    ("user.role_changed", &["old", "new"]),
    ("user.renamed", &["old", "new"]),
    ("user.disabled", &["reason"]),
    ("user.enabled", &[]),
    ("user.deleted", &["email"]),
    ("api_token.created", &["tokenId", "name", "scopes", "expiresAt"]),
    ("api_token.revoked", &["tokenId", "name", "scopes"]),
    ("app_password.created", &["appPasswordId", "name", "scopes"]),
    ("app_password.revoked", &["appPasswordId"]),
    ("basic_signin", &["method", "protocol", "appPassword"]),
    ("identity.linked", &["provider"]),
    ("identity.unlinked", &["provider"]),
    ("impersonation.start", &["actor", "target"]),
    ("impersonation.stop", &["actor", "target", "reason"]),
    ("token.cli", &["session"]),
    ("session.package_start", &["package", "reason", "proof"]),
    ("user.created", &["package", "email"]),
];

/// Who reads the auth event log, read again from the caller's session at the call. Outside this module only
/// [`EventReader::of`] and [`Auth::event_reader_of_user`] make a manager reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventReader {
    /// A superuser: each row, as stored.
    Superuser,
    /// A user that is not a superuser, with a manager role or an operator group. A manager role is a role in
    /// `auth.managerRoles` and in `auth.roles`; it reads the manager view. Each group gives its operator events.
    Manager(ManagerReader),
}

/// A user that reads the auth event log and is not a superuser. Its fields are private: only [`EventReader::of`] and
/// [`Auth::event_reader_of_user`] make one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerReader {
    id: String,
    role: String,
    /// True when the role is a manager role: the reader reads the manager view.
    manager: bool,
    /// The operator groups of the role: the reader reads the operator events of these groups.
    groups: GroupSet,
}

impl ManagerReader {
    /// The user id of the manager.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The role of the manager.
    #[must_use]
    pub fn role(&self) -> &str {
        &self.role
    }

    /// True when the role is a manager role, so the reader reads the manager view.
    #[must_use]
    pub fn manager(&self) -> bool {
        self.manager
    }

    /// The operator groups of the role, whose operator events the reader reads.
    #[must_use]
    pub fn groups(&self) -> &GroupSet {
        &self.groups
    }

    /// True when the reader may read: a manager role, or at least one group.
    fn reads(&self) -> bool {
        self.manager || self.groups.holds_any()
    }
}

fn forbidden() -> AuthError {
    AuthError::new("forbidden", 403, "only a superuser, a manager or a role with an operator group can read the auth event log")
}

/// The reader of the user `id` with `role`. The user is not a superuser. A manager role reads the manager view. The
/// groups of the role (`operator.permissions`) give the operator events. A role with neither is `forbidden`.
fn role_reader(settings: &AuthSettings, id: &str, role: &str) -> AuthResult<EventReader> {
    let reader = ManagerReader {
        id: id.to_string(),
        role: role.to_string(),
        manager: is_manager(settings, role),
        groups: settings.operator_permissions.of_role(role),
    };
    if !reader.reads() {
        return Err(forbidden());
    }
    Ok(EventReader::Manager(reader))
}

impl EventReader {
    /// The reader of `actor`. A superuser is [`EventReader::Superuser`]. A manager (the `manager` term of
    /// [`allow`](crate::manage::allow)) is [`EventReader::Manager`]. A role with an operator group is also
    /// [`EventReader::Manager`]. An API token reads only while its user is a superuser (spec 22). Each other actor, also
    /// the CLI, the system and a package, is `forbidden`: the CLI reads through its own op.
    ///
    /// # Errors
    ///
    /// `forbidden`.
    pub fn of(settings: &AuthSettings, actor: &Actor) -> AuthResult<EventReader> {
        let Actor::User { id, superuser, role, api_token, .. } = actor else { return Err(forbidden()) };
        if *superuser {
            return Ok(EventReader::Superuser);
        }
        if *api_token {
            return Err(forbidden());
        }
        role_reader(settings, id.as_str(), role)
    }

    /// A manager reader with any `role` and no group. It tests the check of [`Auth::read_events`] that refuses a role
    /// that is not a manager role. Only in a build with the feature `test-support`.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn manager_for_tests(id: &str, role: &str) -> EventReader {
        EventReader::Manager(ManagerReader { id: id.to_string(), role: role.to_string(), manager: true, groups: GroupSet::default() })
    }
}

/// The filters and the page of a read of the auth event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventQuery {
    /// Only the rows about this user.
    pub user: Option<String>,
    /// Only the rows of this kind.
    pub event: Option<String>,
    /// Only the rows with `at >= since`, in milliseconds.
    pub since: Option<i64>,
    /// Only the rows with `at < until`, in milliseconds.
    pub until: Option<i64>,
    /// Only the rows with an id below this one: the `next` of the page before.
    pub before: Option<i64>,
    /// The most rows of the page, 1 to [`EVENTS_PAGE`].
    pub limit: u32,
}

impl Default for EventQuery {
    fn default() -> EventQuery {
        EventQuery { user: None, event: None, since: None, until: None, before: None, limit: EVENTS_PAGE }
    }
}

/// The longest `user` of a filter, in bytes.
pub const USER_BYTES: usize = 64;

/// The filters of a read as the caller gave them: the values of the query of R48, or of the filter of the server call
/// `ctx.auth.events`. [`EventFilter::query`] checks them; both paths use it, so the two cannot drift.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
    /// `user`: 1 to [`USER_BYTES`] bytes.
    pub user: Option<String>,
    /// `event`: a name of [`EVENTS`].
    pub event: Option<String>,
    /// `since`: 1 to `i64::MAX`.
    pub since: Option<i64>,
    /// `until`: 1 to `i64::MAX`, after `since`.
    pub until: Option<i64>,
    /// `before`: 1 to `i64::MAX`.
    pub before: Option<i64>,
    /// `limit`: 1 to [`EVENTS_PAGE`]; [`EVENTS_PAGE`] when absent.
    pub limit: Option<i64>,
}

fn invalid(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// `value` when it is absent or from 1 to `max`, else `invalid_request` that names `name`.
fn in_range(value: Option<i64>, name: &str, max: i64) -> AuthResult<Option<i64>> {
    match value {
        Some(number) if !(1..=max).contains(&number) => Err(invalid(format!("{name} must be a whole number from 1 to {max}"))),
        _ => Ok(value),
    }
}

impl EventFilter {
    /// The query of the filter, after the checks of R48: `user` of 1 to [`USER_BYTES`] bytes; `event` in [`EVENTS`];
    /// `since`, `until` and `before` from 1 to `i64::MAX`; `since` before `until`; `limit` from 1 to [`EVENTS_PAGE`].
    ///
    /// # Errors
    ///
    /// `invalid_request`, with a message that names the value.
    pub fn query(self) -> AuthResult<EventQuery> {
        let EventFilter { user, event, since, until, before, limit } = self;
        if user.as_deref().is_some_and(|user| user.is_empty() || user.len() > USER_BYTES) {
            return Err(invalid(format!("user must be a user id of 1 to {USER_BYTES} bytes")));
        }
        if event.as_deref().is_some_and(|event| !EVENTS.contains(&event)) {
            return Err(invalid("event must be the name of an event of the auth event log"));
        }
        let since = in_range(since, "since", i64::MAX)?;
        let until = in_range(until, "until", i64::MAX)?;
        if matches!((since, until), (Some(since), Some(until)) if since >= until) {
            return Err(invalid("since must be before until"));
        }
        let before = in_range(before, "before", i64::MAX)?;
        let limit = in_range(limit, "limit", i64::from(EVENTS_PAGE))?.and_then(|limit| u32::try_from(limit).ok()).unwrap_or(EVENTS_PAGE);
        Ok(EventQuery { user, event, since, until, before, limit })
    }
}

/// The read of a superuser: each row.
const SUPERUSER_READ: &str = "SELECT e.id, e.at, e.event, e.user, e.actor, e.session, e.api_token, e.ip, e.user_agent, e.detail, 0 \
     FROM _auth_events e \
     WHERE (?1 IS NULL OR e.user = ?1) AND (?2 IS NULL OR e.event = ?2) AND (?3 IS NULL OR e.at >= ?3) \
     AND (?4 IS NULL OR e.at < ?4) AND e.id < ?5 \
     ORDER BY e.id DESC LIMIT ?6";

/// The read of a user that is not a superuser (plan G16 PR 2, ruling 13). It has two terms. The manager view applies
/// only when `?12 = 1` (a manager role). `?7` is the JSON list of the kinds of [`MANAGER_EVENTS`]. `?8` is the
/// reader's id, and `?9` is the reader's role.
///
/// The operator term holds each `operator.%` row whose detail `group` passes one of two tests. The group is in `?10`
/// (the exact groups of the reader). Or the group starts with a prefix of `?11` and is longer than it. The prefixes are
/// `settings:` and `secrets:`, for a family with `*`. A group with no section is not a group, so no reader reads it.
/// The writer also refuses it. An operator row is in the term whoever the actor is, also a superuser or the CLI (owner
/// item O3). Thus a `backups` role sees who restored.
///
/// The filters `?1` to `?6` apply to both terms. The statement reads the reader's own users row again. That row must
/// still hold that role, with no superuser flag, not disabled and not deleted. Else the page is empty. So a reader that
/// was read before a change of its user cannot read after the change. In the manager view the role of the subject does
/// not count (owner decision 2026-12-23). Each user with no superuser flag is in the view, also a peer and a higher
/// role.
///
/// The last column is true when the request fields are another actor's. For an operator row, that is an actor other
/// than the reader. For another row, it is an actor other than the subject. A row of an impersonation session is
/// always another actor's. The row keeps its own mark, because the session row can be gone after the trim.
const MANAGER_READ: &str = "SELECT e.id, e.at, e.event, e.user, e.actor, e.session, e.api_token, e.ip, e.user_agent, e.detail, \
     CASE WHEN e.event LIKE 'operator.%' THEN e.actor IS NOT ?8 OR e.impersonation = 1 \
         ELSE (e.actor IS NOT NULL AND e.actor IS NOT e.user) OR e.impersonation = 1 END \
     FROM _auth_events e \
     WHERE EXISTS (SELECT 1 FROM users r WHERE r.id = ?8 AND r.role = ?9 AND r.superuser = 0 AND r.disabled = 0 \
         AND r.deleted = 0) \
     AND (?1 IS NULL OR e.user = ?1) AND (?2 IS NULL OR e.event = ?2) AND (?3 IS NULL OR e.at >= ?3) \
     AND (?4 IS NULL OR e.at < ?4) AND e.id < ?5 \
     AND ((?12 = 1 \
         AND e.event IN (SELECT value FROM json_each(?7)) \
         AND e.user IS NOT NULL \
         AND e.subject_superuser = 0 \
         AND (e.user = ?8 OR EXISTS (SELECT 1 FROM users u WHERE u.id = e.user AND u.superuser = 0 \
             AND NOT (u.deleted = 1 AND EXISTS (SELECT 1 FROM _auth_events x WHERE x.user = u.id AND x.subject_superuser = 1))))) \
       OR (e.event LIKE 'operator.%' \
         AND (json_extract(e.detail, '$.group') IN (SELECT value FROM json_each(?10)) \
           OR EXISTS (SELECT 1 FROM json_each(?11) p \
             WHERE substr(json_extract(e.detail, '$.group'), 1, length(p.value)) = p.value \
               AND length(json_extract(e.detail, '$.group')) > length(p.value))))) \
     ORDER BY e.id DESC LIMIT ?6";

/// The detail keys of `kind` for a reader that is not a superuser. An operator kind has the keys of
/// [`OPERATOR_EVENTS`]. Another kind has the keys of [`MANAGER_EVENTS`]. An unknown kind keeps no key.
fn listed_keys(kind: &str) -> &'static [&'static str] {
    let table = if kind.starts_with("operator.") { OPERATOR_EVENTS } else { MANAGER_EVENTS };
    table.iter().find(|(name, _)| *name == kind).map_or(&[][..], |(_, keys)| *keys)
}

/// The detail of a row of `kind` for a reader that is not a superuser. It keeps only the keys of `listed_keys`. A
/// detail that is not an object keeps no key.
fn projected(kind: &str, detail: Value) -> Value {
    let keys = listed_keys(kind);
    let Value::Object(mut map) = detail else { return Value::Object(Map::new()) };
    Value::Object(keys.iter().filter_map(|key| map.remove(*key).map(|value| ((*key).to_string(), value))).collect())
}

fn json_list<'a>(items: impl Iterator<Item = &'a str>) -> AuthResult<String> {
    serde_json::to_string(&items.collect::<Vec<_>>()).map_err(storage)
}

/// The users row of a reader of the server call: superuser, role, disabled, deleted.
const READER_ROW: &str = "SELECT superuser, role, disabled, deleted FROM users WHERE id = ?1";

/// The users row of the reader `user_id`, read on `conn`: superuser, role, disabled, deleted; `None` when no row has the id.
fn reader_row(conn: &rusqlite::Connection, user_id: &str) -> rusqlite::Result<Option<(bool, String, bool, bool)>> {
    conn.query_row(READER_ROW, [user_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).optional()
}

/// The reader of the user `user_id` whose users row is `row` ([`reader_row`]): the rule of [`Auth::event_reader_of_user`].
fn reader_of_row(settings: &AuthSettings, user_id: &str, row: Option<(bool, String, bool, bool)>) -> AuthResult<EventReader> {
    let Some((superuser, role, disabled, deleted)) = row else { return Err(forbidden()) };
    if disabled || deleted {
        return Err(forbidden());
    }
    if superuser {
        return Ok(EventReader::Superuser);
    }
    role_reader(settings, user_id, &role)
}

/// The check of the reader of a user of the record audit log (`Database::audit_log_as`), with the rule of
/// [`Auth::event_reader_of_user`]: a superuser reads all ([`AuditReader::All`]), a manager reads the manager view
/// ([`AuditReader::Managers`]), and each other user (also a role that only holds operator groups, and a disabled, a deleted
/// and an unknown user) reads nothing. The data
/// layer runs it in the read transaction of the page, so a change of the user counts at once. The auth service attaches
/// it when it opens.
#[must_use]
pub fn audit_reader_check(settings: Arc<AuthSettings>) -> AuditReaderCheck {
    Arc::new(move |conn, user_id| {
        let row = reader_row(conn, user_id)?;
        Ok(match reader_of_row(&settings, user_id, row) {
            Ok(EventReader::Superuser) => Some(AuditReader::All),
            Ok(EventReader::Manager(reader)) => reader.manager().then_some(AuditReader::Managers),
            Err(_) => None,
        })
    })
}

impl Auth {
    /// The reader of the user `user_id`, read again from its users row in one read: the reader of the server call
    /// `ctx.auth.events`, whose caller has no session id for [`Auth::actor_of`]. The rule is the rule of
    /// [`EventReader::of`]. A superuser is [`EventReader::Superuser`]. A manager or a role with an operator group is
    /// [`EventReader::Manager`]. A user that is disabled, deleted or not there, and each other user, is `forbidden`.
    ///
    /// # Errors
    ///
    /// `forbidden`, `storage`.
    pub fn event_reader_of_user(&self, user_id: &str) -> AuthResult<EventReader> {
        let id = user_id.to_string();
        let row = self.db.auth_read(move |conn| reader_row(conn, &id)).map_err(storage)?;
        reader_of_row(&self.settings, user_id, row)
    }

    /// A page of the auth event log for `reader`, newest first by id: at most `query.limit` rows (1 to
    /// [`EVENTS_PAGE`]) that pass the filters. A superuser reads each row as stored. Another reader with a manager
    /// role reads the manager view. Another reader with groups reads the operator events of its groups (see
    /// `MANAGER_READ`). The filters are in the SQL, so a page is full when enough rows pass. A `user` outside the view
    /// is an empty page. The read is one statement in one read transaction. For a [`EventReader::Manager`] that
    /// statement reads the reader's users row again. That row can change after the reader was made: another role,
    /// disabled, deleted, or now a superuser. Then the page is empty.
    ///
    /// # Errors
    ///
    /// `forbidden`: a [`EventReader::Manager`] whose role in the settings is not a manager role and holds no group.
    /// `invalid_request`: `since` at or after `until`. `storage`.
    pub fn read_events(&self, reader: &EventReader, query: EventQuery) -> AuthResult<EventsPage> {
        let EventQuery { user, event, since, until, before, limit } = query;
        if matches!((since, until), (Some(since), Some(until)) if since >= until) {
            return Err(AuthError::new("invalid_request", 400, "since must be before until"));
        }
        let before = before.unwrap_or(i64::MAX);
        let limit = i64::from(limit.clamp(1, EVENTS_PAGE));
        let manager = match reader {
            EventReader::Superuser => None,
            EventReader::Manager(ManagerReader { id, role, manager, groups }) => {
                // The reader keeps only the rights that these settings still give its role. Thus a reader made from
                // other settings cannot read more than these settings allow.
                let manager = *manager && is_manager(&self.settings, role);
                let groups = groups.held_by(&self.settings.operator_permissions.of_role(role));
                if !manager && !groups.holds_any() {
                    return Err(forbidden());
                }
                let kinds = json_list(MANAGER_EVENTS.iter().map(|(name, _)| *name))?;
                let (exact, prefixes) = groups.exact_and_prefixes();
                let exact = json_list(exact.iter().map(String::as_str))?;
                let prefixes = json_list(prefixes.iter().map(String::as_str))?;
                Some((kinds, id.clone(), role.clone(), exact, prefixes, i64::from(manager)))
            }
        };
        let view = manager.is_some();
        let rows: Vec<(EventView, bool)> = self
            .db
            .auth_read(move |conn| {
                let read = |row: &rusqlite::Row<'_>| {
                    let detail: String = row.get(9)?;
                    let event = EventView {
                        id: row.get(0)?,
                        at: row.get(1)?,
                        event: row.get(2)?,
                        user: row.get(3)?,
                        actor: row.get(4)?,
                        session: row.get(5)?,
                        api_token: row.get(6)?,
                        ip: row.get(7)?,
                        user_agent: row.get(8)?,
                        detail: ferrobase_json::from_str(&detail).unwrap_or(Value::Null),
                    };
                    Ok((event, row.get::<_, bool>(10)?))
                };
                match manager {
                    None => conn.prepare(SUPERUSER_READ)?.query_map(params![user, event, since, until, before, limit + 1], read)?.collect(),
                    Some((kinds, id, role, exact, prefixes, manager)) => conn
                        .prepare(MANAGER_READ)?
                        .query_map(params![user, event, since, until, before, limit + 1, kinds, id, role, exact, prefixes, manager], read)?
                        .collect(),
                }
            })
            .map_err(storage)?;
        let mut events: Vec<EventView> = rows
            .into_iter()
            .map(|(mut event, other_request)| {
                if view {
                    event.detail = projected(&event.event, std::mem::take(&mut event.detail));
                    if other_request {
                        event.ip = String::new();
                        event.user_agent = String::new();
                        event.session = None;
                        event.api_token = None;
                    }
                }
                event
            })
            .collect();
        let more = i64::try_from(events.len()).unwrap_or(i64::MAX) > limit;
        events.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let next = if more { events.last().map(|event| event.id) } else { None };
        Ok(EventsPage { events, next })
    }
}
