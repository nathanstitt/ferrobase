//! The step-up grants of API tokens (plan G16 PR 2, rulings 7 to 9). A person in a signed-in session makes a grant.
//! The session must have a fresh step-up proof. A grant is for one group, and for one function when it names one. An
//! API token of the same user then presents the grant to make an operator change.
//!
//! The text is `fb_grant_<id>_<secret>`. The id has 12 characters of `[a-z0-9]` and is public. The secret is 32
//! random bytes in base64url (43 characters). Only the SHA-256 of the text is stored, as for API tokens.
//!
//! A live grant is not revoked, not ended and not expired. A grant of one use is not live after its use. The rule for
//! "ended" is `ended_at IS NOT NULL`. Each end of a session ends its grants, with the same time and reason
//! (`end_session_grants_in`). So sign-out, a reset, a disable and the trim end them. A master key rotation and
//! `reset-secrets` end each grant. The delete triggers delete the rows.
//!
//! A grant never expires after its proof or its session. The create reads the session's `expires_at` in its write.
//! A session's `expires_at` does not change after its start. If a later change lets it grow, the grant keeps its
//! shorter end.
//!
//! The live test also joins `_sessions`: the session must be live. This join is only a second guard against a missed
//! write of `ended_at`. The rule does not depend on it.
use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::WriteError;
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    api_tokens::new_id,
    events::Source,
    operator::{OperatorEvent, OperatorGroup, record_operator_in, record_operator_refusal_in},
    random,
    service::{Actor, Auth, Caller},
};

/// The fixed prefix of a grant text (owner item O5). Secret scanners and scripts use it, so no setting changes it.
pub const GRANT_PREFIX: &str = "fb_grant";

/// The most live grants of one user, as the default limit of API tokens.
pub const MAX_LIVE_GRANTS: i64 = 50;

/// The request header that carries a grant, in the lower case of HTTP/2.
pub const STEP_UP_HEADER: &str = "x-ferrobase-step-up";

/// The most bytes of a function name.
const FUNCTION_BYTES: usize = 64;

const MINUTE_MS: i64 = 60 * 1000;

/// The terms of a live grant `g` at the time `?2`. Each statement that reads live grants uses this one text. Thus the
/// list, the count of the limit and the revoke agree. The `EXISTS` clause is only a second guard (see the module doc).
macro_rules! live_grant {
    () => {
        "g.revoked_at IS NULL AND g.ended_at IS NULL AND g.expires_at > ?2 AND (g.single_use = 0 OR g.used_at IS NULL) \
         AND EXISTS (SELECT 1 FROM _sessions s WHERE s.id = g.session AND s.ended_at IS NULL AND s.expires_at > ?2)"
    };
}

/// The body of `POST operator/grants`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct NewGrant {
    /// The group of the grant, such as `backups` or `settings:api`.
    pub group: String,
    /// The one function that the grant allows; `None` for each function of the group. It matches
    /// `[a-z][a-z0-9_]{0,63}`.
    #[serde(rename = "fn", default)]
    pub function: Option<String>,
    /// True for a grant of one use; the default is false.
    #[serde(default)]
    pub single_use: Option<bool>,
    /// The life in minutes, 1 to `auth.stepUpMinutes`; the default is `auth.stepUpMinutes`.
    #[serde(default)]
    pub minutes: Option<u32>,
}

/// The answer of `POST operator/grants`. `grant` is shown this one time.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedGrant {
    /// The whole text of the grant.
    pub grant: String,
    /// The id.
    pub id: String,
    /// The end, in milliseconds.
    pub expires_at: i64,
}

impl std::fmt::Debug for CreatedGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedGrant").field("id", &self.id).finish_non_exhaustive()
    }
}

/// One live grant in `GET operator/grants`. It never holds the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantView {
    /// The id.
    pub id: String,
    /// The group.
    pub group: String,
    /// The one function that the grant allows; `None` for each function of the group.
    #[serde(rename = "fn")]
    pub function: Option<String>,
    /// True for a grant of one use.
    pub single_use: bool,
    /// When it was made, in milliseconds.
    pub created_at: i64,
    /// The end, in milliseconds.
    pub expires_at: i64,
}

fn invalid_request(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

fn not_allowed(message: &'static str) -> AuthError {
    AuthError::new("not_allowed", 403, message)
}

/// The refusal of a create by a caller that is not a signed-in session of a user.
const CREATE_REFUSED: &str = "only a signed-in session of the user makes a step-up grant";

/// The refusal of a list or a revoke by an impersonation session.
const IMPERSONATION_REFUSED: &str = "an impersonation session cannot read or revoke step-up grants";

/// The refusal of a revoke whose actor is not the user of the caller.
const OTHER_ACTOR_REFUSED: &str = "the actor is not the user of the caller";

fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage(format!("the step-up grants cannot be read or written: {error}"))
}

/// True when `name` has the form of a function name: `[a-z][a-z0-9_]{0,63}`.
fn is_function_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= FUNCTION_BYTES
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// True when `actor` is the user of `caller`. A route reads the actor from the row of the caller's credential. A
/// mismatch is a fault of the route. It must not let one user act for another user.
fn actor_is_caller(actor: &Actor, caller: &Caller) -> bool {
    matches!(actor, Actor::User { id, .. } if *id == caller.user)
}

/// Ends in `tx` each grant of `user` that has not ended, or each grant of each user for `None`. `now` is the time of
/// the auth timer, so a test clock controls it. Returns the count of grants that ended.
///
/// # Errors
///
/// A database error.
pub(crate) fn end_grants_in(tx: &Transaction<'_>, user: Option<&str>, reason: &str, now: i64) -> Result<usize, WriteError> {
    Ok(tx.execute(
        "UPDATE _operator_grants SET ended_at = ?1, ended_reason = ?2 WHERE ended_at IS NULL AND (?3 IS NULL OR user = ?3)",
        params![now, reason, user],
    )?)
}

/// Ends in `tx` each grant that the session `session` made and that has not ended. The end of a session calls it, so
/// each path that ends a session ends its grants with the same time and reason.
///
/// # Errors
///
/// A database error.
pub(crate) fn end_session_grants_in(tx: &Transaction<'_>, session: &str, reason: &str, now: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE _operator_grants SET ended_at = ?1, ended_reason = ?2 WHERE session = ?3 AND ended_at IS NULL",
        params![now, reason, session],
    )
}

/// What the write of a new grant found.
enum Created {
    /// The grant is stored; its end.
    Done(i64),
    TooMany,
    /// The session ended, or ends in this millisecond.
    SessionOver,
}

impl Auth {
    /// `POST operator/grants` (plan G16 PR 2, ruling 8): a new grant of the caller's user, with the event
    /// `operator.grant.created`. Only the session of a user makes a grant. The session needs a valid step-up proof. The
    /// user must hold the group. A grant ends at `now + minutes` or at the end of the proof, whichever is first. The
    /// text is shown in the answer only.
    ///
    /// # Errors
    ///
    /// - `not_allowed`: an API token, an impersonation session, or an actor of another user.
    /// - `invalid_request`: an unknown group, a wrong function name, or minutes out of range.
    /// - `reauth_required`, `session_ended`.
    /// - `forbidden`: the user does not hold the group. This writes a bounded event.
    /// - `too_many_grants`, `storage`.
    pub fn operator_grant_create(&self, caller: &Caller, actor: &Actor, args: NewGrant, source: &Source) -> AuthResult<CreatedGrant> {
        let own_session = matches!(actor, Actor::User { session, api_token: false, .. } if *session == caller.session);
        if caller.kind != SessionKind::User || !actor_is_caller(actor, caller) || !own_session {
            return Err(not_allowed(CREATE_REFUSED));
        }
        let group = OperatorGroup::parse(&args.group).ok_or_else(|| invalid_request("the group is not an operator group"))?;
        let function = match args.function {
            Some(name) if is_function_name(&name) => Some(name),
            Some(_) => return Err(invalid_request("fn has the form [a-z][a-z0-9_]{0,63}")),
            None => None,
        };
        let most = self.settings.step_up_minutes;
        let minutes = args.minutes.unwrap_or(most);
        if !(1..=most).contains(&minutes) {
            return Err(invalid_request(format!("minutes is 1 to {most}")));
        }
        let reauth = || AuthError::new("reauth_required", 403, "a step-up grant needs a proof of the last minutes; call /reauth");
        let proof_until = self.step_up_until(caller)?.ok_or_else(reauth)?;
        let now = self.timer.now_ms();
        let group_name = group.name();
        if !self.operator_groups(actor).holds(&group) {
            self.grant_refused(actor, &group_name, function.as_deref(), source, now);
            return Err(AuthError::new("forbidden", 403, "the user does not hold the operator group"));
        }
        let until = now.saturating_add(i64::from(minutes) * MINUTE_MS).min(proof_until);
        // A proof that ends in this millisecond gives a grant that is never live.
        if until <= now {
            return Err(reauth());
        }
        let single_use = args.single_use.unwrap_or(false);
        let id = new_id()?;
        let secret = Zeroizing::new(random::bytes::<32>()?);
        let grant = Zeroizing::new(format!("{GRANT_PREFIX}_{id}_{}", BASE64URL_NOPAD.encode(secret.as_slice())));
        let hash = random::sha256(&grant);
        let (user, session, actor, source) = (caller.user.to_string(), caller.session.clone(), actor.clone(), source.clone());
        let (row_id, row_group, row_function) = (id.clone(), group_name.clone(), function.clone());
        let (_, created) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<Created, WriteError> {
                // The count is in the write that inserts, so two creates at the same time cannot both pass the limit.
                let live: i64 = tx.query_row(
                    concat!("SELECT count(*) FROM _operator_grants g WHERE g.user = ?1 AND ", live_grant!()),
                    params![user, now],
                    |row| row.get(0),
                )?;
                if live >= MAX_LIVE_GRANTS {
                    return Ok(Created::TooMany);
                }
                // The grant ends no later than its session. Then its own expiry stops it, with no read of the session.
                let session_end: Option<i64> = tx
                    .query_row(
                        "SELECT expires_at FROM _sessions WHERE id = ?1 AND user = ?2 AND ended_at IS NULL",
                        params![session, user],
                        |row| row.get(0),
                    )
                    .optional()?;
                let expires_at = match session_end {
                    Some(end) if end > now => until.min(end),
                    _ => return Ok(Created::SessionOver),
                };
                tx.execute(
                    "INSERT INTO _operator_grants (id, user, hash, group_name, function, single_use, session, created_at, expires_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![row_id, user, hash.as_slice(), row_group, row_function, single_use, session, now, expires_at],
                )?;
                let event = OperatorEvent {
                    at: now,
                    actor: &actor,
                    source: &source,
                    group: &row_group,
                    function: row_function.as_deref(),
                    outcome: "ok",
                    extra: json!({"grantId": row_id, "singleUse": single_use, "expiresAt": expires_at}),
                };
                record_operator_in(tx, "operator.grant.created", event)?;
                Ok(Created::Done(expires_at))
            })
            .map_err(storage)?;
        match created {
            Created::Done(expires_at) => Ok(CreatedGrant { grant: grant.to_string(), id, expires_at }),
            Created::SessionOver => Err(reauth()),
            Created::TooMany => {
                Err(AuthError::new("too_many_grants", 422, format!("a user has at most {MAX_LIVE_GRANTS} live step-up grants")))
            }
        }
    }

    /// The bounded event of a refused create (plan G16 PR 2, ruling 12), in its own write. A failure is a log line: the
    /// refusal stands.
    fn grant_refused(&self, actor: &Actor, group: &str, function: Option<&str>, source: &Source, now: i64) {
        let (actor, group, function, source, bound) =
            (actor.clone(), group.to_string(), function.map(str::to_string), source.clone(), self.failure_bound());
        let written = self.db.system_write(Vec::new(), move |tx| {
            let event = OperatorEvent {
                at: now,
                actor: &actor,
                source: &source,
                group: &group,
                function: function.as_deref(),
                outcome: "forbidden",
                extra: serde_json::Value::Null,
            };
            record_operator_refusal_in(tx, "operator.grant.created", event, bound)
        });
        if let Err(error) = written {
            tracing::warn!(error = %error, "the event of a refused step-up grant was not written");
        }
    }

    /// `GET operator/grants` (plan G16 PR 2): the live grants of the caller's user, in the order of their start. No
    /// secret.
    ///
    /// # Errors
    ///
    /// `not_allowed` (an impersonation session), `storage`.
    pub fn operator_grants(&self, caller: &Caller) -> AuthResult<Vec<GrantView>> {
        if caller.kind == SessionKind::Impersonation {
            return Err(not_allowed(IMPERSONATION_REFUSED));
        }
        let (user, now) = (caller.user.to_string(), self.timer.now_ms());
        self.db
            .auth_read(move |conn| {
                conn.prepare(concat!(
                    "SELECT g.id, g.group_name, g.function, g.single_use, g.created_at, g.expires_at FROM _operator_grants g \
                     WHERE g.user = ?1 AND ",
                    live_grant!(),
                    " ORDER BY g.created_at, g.id"
                ))?
                .query_map(params![user, now], |row| {
                    Ok(GrantView {
                        id: row.get(0)?,
                        group: row.get(1)?,
                        function: row.get(2)?,
                        single_use: row.get(3)?,
                        created_at: row.get(4)?,
                        expires_at: row.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)
    }

    /// `DELETE operator/grants/<id>` (plan G16 PR 2): revokes the live grant `id` of the caller's user, with the event
    /// `operator.grant.revoked`. Returns false for a grant that is unknown, of another user, or not live.
    ///
    /// # Errors
    ///
    /// `not_allowed` (an impersonation session, an actor of another user), `storage`.
    pub fn operator_grant_revoke(&self, caller: &Caller, actor: &Actor, id: &str, source: &Source) -> AuthResult<bool> {
        if caller.kind == SessionKind::Impersonation {
            return Err(not_allowed(IMPERSONATION_REFUSED));
        }
        if !actor_is_caller(actor, caller) {
            return Err(not_allowed(OTHER_ACTOR_REFUSED));
        }
        let (user, id, now, actor, source) = (caller.user.to_string(), id.to_string(), self.timer.now_ms(), actor.clone(), source.clone());
        let (_, revoked) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<bool, WriteError> {
                let found: Option<(String, Option<String>)> = tx
                    .query_row(
                        concat!(
                            "SELECT g.group_name, g.function FROM _operator_grants g WHERE g.user = ?1 AND g.id = ?3 AND ",
                            live_grant!()
                        ),
                        params![user, now, id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((group, function)) = found else { return Ok(false) };
                tx.execute("UPDATE _operator_grants SET revoked_at = ?1 WHERE id = ?2", params![now, id])?;
                let event = OperatorEvent {
                    at: now,
                    actor: &actor,
                    source: &source,
                    group: &group,
                    function: function.as_deref(),
                    outcome: "ok",
                    extra: json!({"grantId": id}),
                };
                record_operator_in(tx, "operator.grant.revoked", event)?;
                Ok(true)
            })
            .map_err(storage)?;
        Ok(revoked)
    }
}
