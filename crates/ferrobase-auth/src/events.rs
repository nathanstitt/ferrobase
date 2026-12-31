//! The auth event log (spec 23): one row of `_auth_events` for each event, written in the transaction of the change
//! that it records. A row never holds a token, a code, a password, a secret or a full unknown sign-in name.
use ferrobase_data::WriteError;
use rusqlite::{Transaction, params};
use serde_json::Value;

use crate::{AuthError, AuthResult, service::Actor};

/// The names of the events of spec 23, and the events of app passwords (the spec of the DAV package, section 8.1).
pub const EVENTS: &[&str] = &[
    "sign_in",
    "sign_in.failed",
    "sign_in.failed_suppressed",
    "sign_out",
    "sign_out.all",
    "session.reuse",
    // The refresh of a lost answer (G114): a new candidate, and a late copy of an anchor.
    "session.reissue",
    "session.late_refresh",
    "session.expired",
    "password.changed",
    "password.reset",
    "password.reset_link",
    "password.set",
    "email.change_requested",
    "email.changed",
    "email.verified",
    "mfa.enabled",
    "mfa.disabled",
    "mfa.reset",
    "mfa.recovery_used",
    "mfa.recovery_regenerated",
    "mfa.required_changed",
    "invite.created",
    "invite.revoked",
    "invite.accepted",
    "user.role_changed",
    "user.disabled",
    "user.enabled",
    "user.superuser_changed",
    "user.deleted",
    "user.renamed",
    "api_token.created",
    "api_token.revoked",
    // The spec of the DAV package, section 8.1 (plan dav-1a).
    "app_password.created",
    "app_password.revoked",
    "basic_signin",
    "identity.linked",
    "identity.unlinked",
    "provider.changed",
    "provider.removed",
    "impersonation.start",
    "impersonation.stop",
    "key.rotated",
    "key.master_rotated",
    "secrets.reset",
    "secret.set",
    "secret.removed",
    "setup.completed",
    "setup.locked",
    "token.cli",
    "mail.failed",
    "mail.dropped",
    // The step-up grants of the operator functions (plan G16 PR 2, ruling 11). `operator::OPERATOR_EVENTS` lists the
    // detail keys of each.
    "operator.grant.created",
    "operator.grant.used",
    "operator.grant.revoked",
    // The writes of stored settings and secrets, of `requireMfa`, and the automatic upgrades.
    "operator.settings.set",
    "operator.settings.removed",
    "operator.settings.api_token_step_up",
    "operator.secrets.set",
    "operator.secrets.removed",
    "operator.mfa.set",
    "operator.packages.auto_upgrade",
    // A session from the route of a package (the package-sessions design).
    "session.package_start",
    // A user that `ctx.auth.users.ensure` of a package made (the package-sessions design, R12).
    "user.created",
    // The demo marker of a user (the package-sessions design, R10). Only a superuser reads them (D10).
    "user.demo_set",
    "user.demo_cleared",
];

/// Where a request came from, as a row keeps it: the cut address (spec 4, D8) and the user agent (at most 256
/// characters). An event with no request (the trim) takes the values of the session row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    /// The cut address, such as `a.b.c.0/24`; empty when unknown.
    pub ip: String,
    /// The user agent; empty when unknown.
    pub user_agent: String,
}

/// The fields of one row of `_auth_events`.
#[derive(Debug, Clone)]
pub struct EventFields<'a> {
    /// The time, in milliseconds.
    pub at: i64,
    /// The user that the event is about.
    pub user: Option<&'a str>,
    /// Who did it. A user is stored as the user id, the CLI as `cli` (with its uid in the detail), the server as
    /// `system`.
    pub actor: Option<&'a Actor>,
    /// The session.
    pub session: Option<&'a str>,
    /// The API token id.
    pub api_token: Option<&'a str>,
    /// The address and the user agent.
    pub source: &'a Source,
    /// The detail of spec 23: a JSON object. It never holds a secret.
    pub detail: Value,
}

/// Writes one row of `_auth_events` in `tx` (spec 23).
///
/// # Errors
///
/// `storage` for a name that is not in [`EVENTS`], a detail that is not an object, or a database error.
pub fn record(tx: &Transaction<'_>, event: &str, fields: EventFields<'_>) -> AuthResult<()> {
    if !EVENTS.contains(&event) {
        return Err(AuthError::storage(format!("{event:?} is not an event of spec 23")));
    }
    let mut detail = match fields.detail {
        Value::Object(map) => map,
        Value::Null => serde_json::Map::new(),
        _ => return Err(AuthError::storage("the detail of an event must be a JSON object")),
    };
    let actor = match fields.actor {
        Some(Actor::User { id, .. }) => Some(id.as_str().to_string()),
        Some(Actor::Cli { uid }) => {
            detail.insert("uid".into(), Value::from(*uid));
            Some("cli".to_string())
        }
        Some(Actor::System) => Some("system".to_string()),
        Some(Actor::Package { name }) => Some(format!("package:{name}")),
        None => None,
    };
    let detail = Value::Object(detail).to_string();
    // `subject_superuser` is read in this transaction. A demotion or a delete of a superuser updates `users` before it
    // writes its event, and the trigger `users_auth_change_superuser` writes `superuser_removed` to `_auth_changes`
    // in the same transaction; the writer empties that table only after the commit. A change row that is not yet
    // drained can mark a later row too: that hides a row from a manager, never shows one.
    // `impersonation` is 1 when the session of the row is an impersonation session. The row keeps the mark: the trim
    // deletes an ended session row long before the row of the event goes, and a manager must not read the address of
    // the superuser then. The start inserts the session before its event, and the stop ends it, so both are marked.
    tx.execute(
        "INSERT INTO _auth_events (at, event, user, actor, session, api_token, ip, user_agent, detail, subject_superuser, \
         impersonation) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, \
         CASE WHEN ?3 IS NOT NULL AND (EXISTS (SELECT 1 FROM users WHERE id = ?3 AND superuser = 1) \
         OR EXISTS (SELECT 1 FROM _auth_changes WHERE user = ?3 AND kind = 'superuser_removed')) THEN 1 ELSE 0 END, \
         CASE WHEN ?5 IS NOT NULL AND EXISTS (SELECT 1 FROM _sessions WHERE id = ?5 AND kind = 'impersonation') THEN 1 ELSE 0 END)",
        params![fields.at, event, fields.user, actor, fields.session, fields.api_token, fields.source.ip, fields.source.user_agent, detail],
    )
    .map_err(|error| AuthError::storage(format!("the event {event} cannot be written: {error}")))?;
    Ok(())
}

/// [`record`] inside a writer closure: its error is the error of the write, which then rolls back.
///
/// # Errors
///
/// The errors of [`record`], as [`WriteError::Storage`].
pub(crate) fn record_in(tx: &Transaction<'_>, event: &str, fields: EventFields<'_>) -> Result<(), WriteError> {
    record(tx, event, fields).map_err(|error| WriteError::Storage(error.message))
}
