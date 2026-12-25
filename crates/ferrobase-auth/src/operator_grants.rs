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
//!
//! [`Auth::operator_step_up`] is the step-up check of each operator change (ruling 10). An API token presents its grant
//! there. The check and the use of the grant are one write. The check also reads the users row at the time of the use.
//! A disabled user, a deleted user or a user who is not a superuser now cannot use a grant.
use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::WriteError;
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult, api_tokens,
    api_tokens::new_id,
    events::Source,
    operator::{GroupSet, OperatorEvent, OperatorGroup, TokenStepUp, record_operator_in, record_operator_refusal_in},
    random,
    service::{Actor, Auth, Caller},
    sessions::FailureBound,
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
const LIMITED_REFUSED: &str = "an impersonation or package session cannot read or revoke step-up grants";

/// The refusal of a revoke whose actor is not the user of the caller.
const OTHER_ACTOR_REFUSED: &str = "the actor is not the user of the caller";

fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage(format!("the step-up grants cannot be read or written: {error}"))
}

/// True when `name` has the form of a function name: `[a-z][a-z0-9_]{0,63}`. A grant matches its function by this
/// text, so each route that names a function checks it here.
#[must_use]
pub fn is_function_name(name: &str) -> bool {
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

/// Ends in `tx` each grant of each user that has not ended. `now` is the time of the auth timer, so a test clock
/// controls it. Returns the count of grants that ended.
///
/// # Errors
///
/// A database error.
pub(crate) fn end_grants_in(tx: &Transaction<'_>, reason: &str, now: i64) -> Result<usize, WriteError> {
    Ok(tx.execute("UPDATE _operator_grants SET ended_at = ?1, ended_reason = ?2 WHERE ended_at IS NULL", params![now, reason])?)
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
    /// - `not_allowed`: an API token, an impersonation or package session, or an actor of another user.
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
            self.operator_refused(actor, "operator.grant.created", Some(&group), function.as_deref(), source);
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

    /// Writes the bounded event `kind` of a refused change (plan G16 PR 2, ruling 12), in its own write. The outcome is
    /// `forbidden`. `group` is `None` when the route refused before it read the body that names the group. Then the
    /// row has no group. The bound is the bound of a refused use of a grant: past it, a flood adds no rows. A failure
    /// is a log line: the refusal stands.
    pub fn operator_refused(&self, actor: &Actor, kind: &str, group: Option<&OperatorGroup>, function: Option<&str>, source: &Source) {
        let now = self.timer.now_ms();
        let (actor, event_kind, group, function, source, bound) = (
            actor.clone(),
            kind.to_string(),
            group.map_or_default(OperatorGroup::name),
            function.map(str::to_string),
            source.clone(),
            self.failure_bound(),
        );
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
            record_operator_refusal_in(tx, &event_kind, event, bound)
        });
        if let Err(error) = written {
            tracing::warn!(error = %error, kind, "the event of a refused operator change was not written");
        }
    }

    /// `GET operator/grants` (plan G16 PR 2): the live grants of the caller's user, in the order of their start. No
    /// secret.
    ///
    /// # Errors
    ///
    /// `not_allowed` (an impersonation or package session), `storage`.
    pub fn operator_grants(&self, caller: &Caller) -> AuthResult<Vec<GrantView>> {
        if matches!(caller.kind, SessionKind::Impersonation | SessionKind::Package) {
            return Err(not_allowed(LIMITED_REFUSED));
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
    /// `not_allowed` (an impersonation or package session, an actor of another user), `storage`.
    pub fn operator_grant_revoke(&self, caller: &Caller, actor: &Actor, id: &str, source: &Source) -> AuthResult<bool> {
        if matches!(caller.kind, SessionKind::Impersonation | SessionKind::Package) {
            return Err(not_allowed(LIMITED_REFUSED));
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

/// What a change asks of the step-up check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepUpNeed {
    /// A session proof, or a grant for an API token.
    Grantable,
    /// A session proof only. No API token passes, with or without a grant.
    SessionOnly,
}

/// One operator change for the step-up check.
#[derive(Debug, Clone, Copy)]
pub struct OperatorCall<'a> {
    /// The group that the change needs.
    pub group: &'a OperatorGroup,
    /// The function of the change.
    pub function: &'a str,
    /// What the change asks of the check.
    pub need: StepUpNeed,
}

/// What let a change pass the step-up check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepUpProof {
    /// The fresh step-up proof of the caller's session.
    Session,
    /// The grant `id`, now used for this change.
    Grant {
        /// The id of the grant.
        id: String,
    },
    /// An API token with `api.tokenStepUp = off` and no grant.
    NotRequired,
}

/// Why a grant, or the lack of one, did not pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantReason {
    /// An API token made a change with no grant.
    Missing,
    /// The text is not a grant of this server.
    Unknown,
    /// The grant is of another user.
    OtherUser,
    /// The grant is of another group or function.
    OtherScope,
    /// The grant expired.
    Expired,
    /// The grant was of one use, and it was used.
    Used,
    /// The grant was revoked.
    Revoked,
    /// The grant ended, its session ended, or its user is disabled.
    Ended,
    /// The change needs a session proof. An API token cannot make it.
    SessionOnly,
}

impl GrantReason {
    /// The code of the reason, as the answer and the event give it.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            GrantReason::Missing => "grant_missing",
            GrantReason::Unknown => "grant_unknown",
            GrantReason::OtherUser => "grant_other_user",
            GrantReason::OtherScope => "grant_other_scope",
            GrantReason::Expired => "grant_expired",
            GrantReason::Used => "grant_used",
            GrantReason::Revoked => "grant_revoked",
            GrantReason::Ended => "grant_ended",
            GrantReason::SessionOnly => "session_only",
        }
    }
}

/// A refusal of the step-up check: the error, and the reason when a grant caused it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorRefusal {
    /// The error of the answer.
    pub error: AuthError,
    /// The reason of a `reauth_required` that a grant (or no grant) caused. `None` for each other refusal.
    pub reason: Option<GrantReason>,
}

impl OperatorRefusal {
    fn plain(error: AuthError) -> OperatorRefusal {
        OperatorRefusal { error, reason: None }
    }

    /// The `reauth_required` of `reason`. The message names the reason only, never the text of a grant.
    fn reauth(reason: GrantReason) -> OperatorRefusal {
        let message = match reason {
            GrantReason::Missing => "an API token needs a step-up grant in the header X-Ferrobase-Step-Up".to_string(),
            GrantReason::SessionOnly => "this change needs the step-up proof of a signed-in session".to_string(),
            other => format!("the step-up grant does not pass: {}", other.code()),
        };
        OperatorRefusal { error: AuthError::new("reauth_required", 403, message), reason: Some(reason) }
    }

    fn not_superuser() -> OperatorRefusal {
        OperatorRefusal::plain(AuthError::new("forbidden", 403, "the scope admin works only while the user is a superuser"))
    }
}

/// The refusal of the step-up check for an impersonation session.
const LIMITED_STEP_UP: &str = "an impersonation or package session cannot make an operator change";

/// Why the checks of a grant refused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GrantFault {
    /// A refusal with a reason (`reauth_required`).
    Reason(GrantReason),
    /// The user of the grant is not a superuser now (`forbidden`).
    NotSuperuser,
}

impl GrantFault {
    fn refusal(self) -> OperatorRefusal {
        match self {
            GrantFault::Reason(reason) => OperatorRefusal::reauth(reason),
            GrantFault::NotSuperuser => OperatorRefusal::not_superuser(),
        }
    }
}

/// The group and the function of a change, for the scope check of a grant.
struct CallScope<'a> {
    group: &'a OperatorGroup,
    function: &'a str,
}

/// The checks of the grant `id` for `user` at `now` (plan G16 PR 2, ruling 10). `hash` is the hash of the text.
/// `scope` is the change, or `None` for a read of the scope only. A use calls it in its write, so no other write comes
/// between the checks and the use.
///
/// The order of the checks: the row and its hash, the user of the grant, a disabled user, the superuser flag, the scope,
/// revoked, ended (also a session that is not live), expired, used.
fn check_grant(
    conn: &rusqlite::Connection,
    id: &str,
    hash: &[u8],
    user: &str,
    now: i64,
    scope: Option<CallScope<'_>>,
) -> rusqlite::Result<Result<GrantView, GrantFault>> {
    type Row = (Vec<u8>, String, GrantView, Option<i64>, Option<i64>, Option<i64>, bool, Option<bool>, Option<bool>);
    let found: Option<Row> = conn
        .query_row(
            "SELECT g.hash, g.user, g.group_name, g.function, g.single_use, g.created_at, g.expires_at, g.used_at, \
             g.revoked_at, g.ended_at, \
             EXISTS (SELECT 1 FROM _sessions s WHERE s.id = g.session AND s.ended_at IS NULL AND s.expires_at > ?2), \
             u.disabled, u.superuser \
             FROM _operator_grants g LEFT JOIN users u ON u.id = g.user WHERE g.id = ?1",
            params![id, now],
            |row| {
                let view = GrantView {
                    id: id.to_string(),
                    group: row.get(2)?,
                    function: row.get(3)?,
                    single_use: row.get(4)?,
                    created_at: row.get(5)?,
                    expires_at: row.get(6)?,
                };
                Ok((row.get(0)?, row.get(1)?, view, row.get(7)?, row.get(8)?, row.get(9)?, row.get(10)?, row.get(11)?, row.get(12)?))
            },
        )
        .optional()?;
    let fault = |reason| Ok(Err(GrantFault::Reason(reason)));
    let Some((stored, owner, view, used_at, revoked_at, ended_at, session_live, disabled, superuser)) = found else {
        return fault(GrantReason::Unknown);
    };
    if !bool::from(stored.as_slice().ct_eq(hash)) {
        return fault(GrantReason::Unknown);
    }
    if owner != user {
        return fault(GrantReason::OtherUser);
    }
    // Fail closed on the users row now, whatever `ended_at` says: a missed end write cannot let a grant pass.
    if disabled.is_none_or(|disabled| disabled) {
        return fault(GrantReason::Ended);
    }
    if superuser != Some(true) {
        return Ok(Err(GrantFault::NotSuperuser));
    }
    if let Some(call) = scope {
        // A stored group that does not parse holds nothing.
        let mut held = GroupSet::default();
        if let Some(group) = OperatorGroup::parse(&view.group) {
            held.insert(group);
        }
        let other_function = view.function.as_deref().is_some_and(|function| function != call.function);
        if !held.holds(call.group) || other_function {
            return fault(GrantReason::OtherScope);
        }
    }
    if revoked_at.is_some() {
        return fault(GrantReason::Revoked);
    }
    if ended_at.is_some() || !session_live {
        return fault(GrantReason::Ended);
    }
    if view.expires_at <= now {
        return fault(GrantReason::Expired);
    }
    if view.single_use && used_at.is_some() {
        return fault(GrantReason::Used);
    }
    Ok(Ok(view))
}

/// The event of a refused use of a presented grant, in `tx`: bounded per user (plan G16 PR 2, ruling 12).
fn record_use_refusal_in(
    tx: &Transaction<'_>,
    mut event: OperatorEvent<'_>,
    grant_id: Option<&str>,
    fault: GrantFault,
    bound: FailureBound,
) -> Result<(), WriteError> {
    let mut extra = serde_json::Map::new();
    if let Some(id) = grant_id {
        extra.insert("grantId".into(), json!(id));
    }
    match fault {
        GrantFault::Reason(reason) => {
            event.outcome = "reauth_required";
            extra.insert("reason".into(), json!(reason.code()));
        }
        GrantFault::NotSuperuser => event.outcome = "forbidden",
    }
    event.extra = serde_json::Value::Object(extra);
    record_operator_refusal_in(tx, "operator.grant.used", event, bound)
}

impl Auth {
    /// The step-up check of an operator change (plan G16 PR 2, ruling 10). A route calls it after its group check and
    /// before the change runs.
    ///
    /// - An impersonation session: `not_allowed`.
    /// - A session of a user: [`Auth::require_step_up`]. A grant header is not read: the session proof rules.
    /// - An API token with no scope `admin`: `insufficient_scope`. An API token of a user who is not a superuser:
    ///   `forbidden`.
    /// - An API token and [`StepUpNeed::SessionOnly`]: `reauth_required` (`session_only`).
    /// - An API token with `grant`: the grant is checked and used in one write, also when `api.tokenStepUp` is `off`.
    /// - An API token with no `grant`: [`StepUpProof::NotRequired`] when `api.tokenStepUp` is `off`, else
    ///   `reauth_required` (`grant_missing`).
    ///
    /// A use writes the event `operator.grant.used` in the same write. A refused use of a presented grant writes a
    /// bounded refusal event. A single-use grant passes at most one time, also for two uses at the same time. A change
    /// that fails after this check does not give the use back.
    ///
    /// # Errors
    ///
    /// - `not_allowed`: an impersonation or package session, or an actor of another user.
    /// - `reauth_required`: no fresh session proof (no reason), or a grant that does not pass (with a reason).
    /// - `insufficient_scope`: an API token with no scope `admin`.
    /// - `forbidden`: the user of the token or of the grant is not a superuser now.
    /// - `session_ended`, `storage`, `read_only`.
    pub fn operator_step_up(
        &self,
        caller: &Caller,
        actor: &Actor,
        call: OperatorCall<'_>,
        grant: Option<&str>,
        source: &Source,
    ) -> Result<StepUpProof, OperatorRefusal> {
        match caller.kind {
            SessionKind::Impersonation | SessionKind::Package => return Err(OperatorRefusal::plain(not_allowed(LIMITED_STEP_UP))),
            _ if !actor_is_caller(actor, caller) => return Err(OperatorRefusal::plain(not_allowed(OTHER_ACTOR_REFUSED))),
            SessionKind::User => {
                self.require_step_up(caller).map_err(OperatorRefusal::plain)?;
                return Ok(StepUpProof::Session);
            }
            SessionKind::ApiToken => {}
        }
        // The route checks these first (ruling 3). They repeat here so a route that skips them cannot pass with `off`.
        if !caller.scopes.is_some_and(|scopes| scopes.admin) {
            return Err(OperatorRefusal::plain(AuthError::new("insufficient_scope", 403, "the token has no scope admin")));
        }
        if !matches!(actor, Actor::User { superuser: true, .. }) {
            return Err(OperatorRefusal::not_superuser());
        }
        if call.need == StepUpNeed::SessionOnly {
            return Err(OperatorRefusal::reauth(GrantReason::SessionOnly));
        }
        match (grant, self.settings.api_token_step_up) {
            (Some(text), _) => self.use_grant(caller, actor, call, text, source),
            (None, TokenStepUp::Off) => Ok(StepUpProof::NotRequired),
            (None, TokenStepUp::Required) => Err(OperatorRefusal::reauth(GrantReason::Missing)),
        }
    }

    /// The check and the use of the grant `text` of an API token, in one write.
    fn use_grant(
        &self,
        caller: &Caller,
        actor: &Actor,
        call: OperatorCall<'_>,
        text: &str,
        source: &Source,
    ) -> Result<StepUpProof, OperatorRefusal> {
        let now = self.timer.now_ms();
        let bound = self.failure_bound();
        let (actor, source, group, function) = (actor.clone(), source.clone(), call.group.clone(), call.function.to_string());
        let group_name = group.name();
        // A text of another form is unknown with no read of the table. Its event names no id: the text is not a grant.
        let Some((id, _)) = api_tokens::parse(GRANT_PREFIX, text) else {
            let written = self.db.system_write(Vec::new(), move |tx| {
                let event = OperatorEvent {
                    at: now,
                    actor: &actor,
                    source: &source,
                    group: &group_name,
                    function: Some(&function),
                    outcome: "reauth_required",
                    extra: serde_json::Value::Null,
                };
                record_use_refusal_in(tx, event, None, GrantFault::Reason(GrantReason::Unknown), bound)
            });
            if let Err(error) = written {
                tracing::warn!(error = %error, "the event of a refused step-up grant was not written");
            }
            return Err(OperatorRefusal::reauth(GrantReason::Unknown));
        };
        let (id, hash, user) = (id.to_string(), random::sha256(text), caller.user.to_string());
        let (_, verdict) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<Result<String, GrantFault>, WriteError> {
                let scope = CallScope { group: &group, function: &function };
                let mut verdict = check_grant(tx, &id, hash.as_slice(), &user, now, Some(scope))?.map(|view| view.single_use);
                // The guard `used_at IS NULL` in the write that checked makes the use of a single-use grant happen once.
                if verdict == Ok(true) {
                    let changed =
                        tx.execute("UPDATE _operator_grants SET used_at = ?1 WHERE id = ?2 AND used_at IS NULL", params![now, id])?;
                    // The serial writer makes this unreachable now. It stays as a second guard if writes ever overlap.
                    if changed == 0 {
                        verdict = Err(GrantFault::Reason(GrantReason::Used));
                    }
                }
                let event = OperatorEvent {
                    at: now,
                    actor: &actor,
                    source: &source,
                    group: &group_name,
                    function: Some(&function),
                    outcome: "ok",
                    extra: json!({"grantId": id}),
                };
                // A refusal changes no grant, so its event commits in this same write.
                match verdict {
                    Ok(_) => record_operator_in(tx, "operator.grant.used", event)?,
                    Err(fault) => record_use_refusal_in(tx, event, Some(&id), fault, bound)?,
                }
                Ok(verdict.map(|_| id))
            })
            .map_err(|error| OperatorRefusal::plain(storage(error)))?;
        verdict.map(|id| StepUpProof::Grant { id }).map_err(GrantFault::refusal)
    }

    /// The scope of the grant `grant` of `caller` (plan G16 PR 2, ruling 21). It runs the checks of a use. It makes no
    /// use and writes no event. `GET operator/me` shows it, so a script can test its grant. A group or a function is not
    /// checked: no change is named.
    ///
    /// # Errors
    ///
    /// `not_allowed` (an impersonation or package session), `reauth_required` with a reason, `forbidden` (the user is not a
    /// superuser now), `storage`.
    pub fn operator_grant_scope(&self, caller: &Caller, grant: &str) -> Result<GrantView, OperatorRefusal> {
        if matches!(caller.kind, SessionKind::Impersonation | SessionKind::Package) {
            return Err(OperatorRefusal::plain(not_allowed(LIMITED_STEP_UP)));
        }
        let Some((id, _)) = api_tokens::parse(GRANT_PREFIX, grant) else { return Err(OperatorRefusal::reauth(GrantReason::Unknown)) };
        let (id, hash, user, now) = (id.to_string(), random::sha256(grant), caller.user.to_string(), self.timer.now_ms());
        self.db
            .auth_read(move |conn| check_grant(conn, &id, hash.as_slice(), &user, now, None))
            .map_err(|error| OperatorRefusal::plain(storage(error)))?
            .map_err(GrantFault::refusal)
    }
}
