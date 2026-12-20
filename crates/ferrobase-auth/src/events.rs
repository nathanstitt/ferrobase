//! The audit log (spec 23): one row of `_auth_events` for each event, written in the transaction of the change that it
//! records. A row never holds a token, a code, a password, a secret or a full unknown sign-in name.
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
    tx.execute(
        "INSERT INTO _auth_events (at, event, user, actor, session, api_token, ip, user_agent, detail) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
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
