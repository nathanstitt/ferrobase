//! The authenticator of the sync hub (1c spec section 9; plan Task 13): who a `hello` token is, and a new access token
//! for the `token` frame. The hub calls both on a blocking thread.
use std::sync::Arc;

use ferrobase_data::{CommitMark, UserId, WriteError};
use ferrobase_sync::auth::{AuthRefusal, Authenticator, Binding, Identity, SessionKind, UserTag, session_user};
use rusqlite::OptionalExtension as _;
use serde_json::json;

use crate::{
    events::{EventFields, Source, record_in},
    generations::GenerationState,
    service::{Actor, Auth},
    sessions::{Ended, Which},
    token::verify_access,
};

/// The [`Authenticator`] of the auth service.
pub struct AuthAuthenticator(Arc<Auth>);

impl std::fmt::Debug for AuthAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("AuthAuthenticator").finish_non_exhaustive()
    }
}

impl AuthAuthenticator {
    /// The authenticator of `auth`.
    #[must_use]
    pub fn new(auth: Arc<Auth>) -> AuthAuthenticator {
        AuthAuthenticator(auth)
    }
}

/// What `hello` reads of a session and its user, in one query (spec 9.2).
struct SessionRow {
    user: String,
    kind: String,
    mfa: bool,
    ended: bool,
    expires_at: i64,
    last_used_at: i64,
    /// The role and `disabled` of the user; `None` when the user is gone.
    account: Option<(String, bool)>,
    /// The actor of an impersonation session (spec 21).
    actor: Option<String>,
    /// True when the actor's row now is a superuser who is not disabled (final review of 1c, item 6).
    actor_may_act: bool,
    /// The package that started a package session.
    package: Option<String>,
    /// The reason of a package session.
    reason: Option<String>,
    /// The tag of the user.
    user_tag: Option<UserTag>,
    /// The candidates and the dead generations of the session (G114).
    generations: GenerationState,
}

/// The session `id`, its user and its actor, and then its dead generations.
fn read_session(conn: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<SessionRow>> {
    let row = conn
        .query_row(
            "SELECT s.user, s.kind, s.mfa_at IS NOT NULL, s.ended_at IS NOT NULL, s.expires_at, s.last_used_at, u.role, \
         u.disabled, s.actor, a.superuser = 1 AND a.disabled = 0, s.package, s.reason, g.tag, \
         iif(s.anchor_generation IS NULL, NULL, s.anchor_low), s.high_generation FROM _sessions s \
         LEFT JOIN users u ON u.id = s.user LEFT JOIN users a ON a.id = s.actor LEFT JOIN _user_tags g ON g.user = s.user \
         WHERE s.id = ?1",
            [id],
            |row| {
                let role: Option<String> = row.get(6)?;
                let disabled: Option<bool> = row.get(7)?;
                let actor_may_act: Option<bool> = row.get(9)?;
                let (low, high): (Option<i64>, i64) = (row.get(13)?, row.get(14)?);
                Ok(SessionRow {
                    generations: GenerationState { candidates: low.map(|low| (low, high)), dead: Vec::new() },
                    actor_may_act: actor_may_act == Some(true),
                    user: row.get(0)?,
                    kind: row.get(1)?,
                    mfa: row.get(2)?,
                    ended: row.get(3)?,
                    expires_at: row.get(4)?,
                    last_used_at: row.get(5)?,
                    account: role.map(|role| (role, disabled.unwrap_or(true))),
                    actor: row.get(8)?,
                    package: row.get(10)?,
                    reason: row.get(11)?,
                    user_tag: row.get::<_, Option<String>>(12)?.map(UserTag::new),
                })
            },
        )
        .optional()?;
    let Some(mut row) = row else { return Ok(None) };
    // After the row: a confirmation that commits between the two reads only refuses more.
    row.generations.dead = conn
        .prepare("SELECT low, high FROM _session_dead_pairs WHERE session = ?1")?
        .query_map([id], |dead| Ok((dead.get(0)?, dead.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(row))
}

/// The limit that a live session row is at, with the order of refresh: `idle`, then `absolute`. The last use is the
/// later of the row and the use that the timer did not write yet.
fn limit_of(auth: &Auth, id: &str, row: &SessionRow, now: i64) -> Option<&'static str> {
    let idle_ms = i64::from(auth.settings().session_idle_days) * 24 * 60 * 60 * 1000;
    let last_used_at = row.last_used_at.max(auth.pending_use_of(id).unwrap_or(i64::MIN));
    if now.saturating_sub(last_used_at) >= idle_ms {
        Some("idle")
    } else if now >= row.expires_at {
        Some("absolute")
    } else {
        None
    }
}

/// Why a session row is refused.
enum Refused {
    /// The session is at a limit: the caller ends the row (review 14, item 3), which reads the limit again.
    AtLimit,
    /// Any other refusal.
    Other(AuthRefusal),
}

/// The role of the user of a live session row, or the refusal: the session ended or is at a limit, the user is gone or
/// disabled. A session at its absolute limit or at its idle limit is ended for a socket, as it is for refresh (spec 8,
/// review 13).
fn check(auth: &Auth, id: &str, row: &SessionRow, now: i64) -> Result<String, Refused> {
    if row.ended {
        return Err(Refused::Other(AuthRefusal::SessionEnded));
    }
    if limit_of(auth, id, row, now).is_some() {
        return Err(Refused::AtLimit);
    }
    match &row.account {
        // A token of a user that no longer exists names no user (spec 9.3).
        None => Err(Refused::Other(AuthRefusal::InvalidToken)),
        Some((_, true)) => Err(Refused::Other(AuthRefusal::UserDisabled)),
        Some((role, false)) => Ok(role.clone()),
    }
}

/// Ends the session `id` in `tx` when its row is still at a limit, as refresh does: the reason and the event
/// `session.expired` (review 14, item 3). The row is read again in the transaction, so a use or an end that came after
/// the first read decides.
fn end_at_limit_in(auth: &Auth, tx: &rusqlite::Transaction<'_>, id: &str, now: i64) -> Result<Ended, WriteError> {
    let Some(row) = read_session(tx, id)? else { return Ok(Vec::new()) };
    if row.ended {
        return Ok(Vec::new());
    }
    let Some(reason) = limit_of(auth, id, &row, now) else { return Ok(Vec::new()) };
    let ended = auth.ended_in(tx, Which::One(id), reason, now)?;
    if !ended.is_empty() {
        let source = Source::default();
        let fields = EventFields {
            at: now,
            user: Some(&row.user),
            actor: Some(&Actor::System),
            session: Some(id),
            api_token: None,
            source: &source,
            detail: json!({"reason": reason}),
        };
        record_in(tx, "session.expired", fields)?;
    }
    Ok(ended)
}

/// [`end_at_limit_in`] in a system write of its own, then the ended-session set and the sockets.
fn end_at_limit(auth: &Arc<Auth>, id: &str, now: i64) -> AuthRefusal {
    let (service, session) = (auth.clone(), id.to_string());
    match auth.db.system_write(Vec::new(), move |tx| end_at_limit_in(&service, tx, &session, now)) {
        Ok((_, ended)) => auth.after_end(ended),
        // The session is at its limit all the same: the refusal stands, and the trim ends the row later.
        Err(error) => tracing::error!(error = %error, "a session at its limit was not ended"),
    }
    AuthRefusal::SessionEnded
}

/// The identity of the session `sid` from its row now (spec 9.2): the session must not be in the ended-session set, and
/// one read gives the session row and the user row. The role is the one of now. The use counts for `last_used_at` (plan
/// Correction 18). `claimed` is the user and the kind that an access token names: the row must have them. A recheck of a
/// connection gives `None`: the row of its binding decides. `generation` is the one of the token that binds the
/// connection (G114): the identity keeps it in its binding.
fn session_identity(
    auth: &Arc<Auth>,
    sid: &str,
    generation: i64,
    claimed: Option<(&str, &str)>,
    now: i64,
) -> Result<Identity, AuthRefusal> {
    if auth.is_ended(sid) {
        return Err(AuthRefusal::SessionEnded);
    }
    let id = sid.to_string();
    let row = auth
        .db
        .auth_read(move |conn| read_session(conn, &id))
        .map_err(|error| AuthRefusal::of_read("the session cannot be read", &error))?;
    let Some(row) = row else { return Err(AuthRefusal::InvalidToken) };
    if claimed.is_some_and(|(user, kind)| row.user != user || row.kind != kind) {
        return Err(AuthRefusal::InvalidToken);
    }
    // An unknown kind text is refused (fail closed), and so is the kind of an API token, whose row is not in
    // `_sessions`. The CHECK of the table gives a package row its package and reason; a row without them is refused.
    let kind = match SessionKind::parse(&row.kind) {
        Some(SessionKind::Package) if row.package.is_none() || row.reason.is_none() => return Err(AuthRefusal::InvalidToken),
        Some(kind @ (SessionKind::User | SessionKind::Impersonation | SessionKind::Package)) => kind,
        Some(SessionKind::ApiToken) | None => return Err(AuthRefusal::InvalidToken),
    };
    let role = match check(auth, sid, &row, now) {
        Ok(role) => role,
        Err(Refused::AtLimit) => return Err(end_at_limit(auth, sid, now)),
        Err(Refused::Other(refusal)) => return Err(refusal),
    };
    auth.check_generation(sid, generation, Some(&row.generations))?;
    auth.note_use(sid, now);
    // The socket ends at the session's absolute limit (review 15, item 5): the end of an impersonation session, or
    // the 180 days of a user session. The idle limit moves with each use: the trim ends an idle session.
    let expires_at = Some(row.expires_at);
    // Each commit of an impersonation session writes its mark (spec 21). A row of that kind with no actor is not a
    // session that R33 made: it is refused, so that no write of it goes unmarked. An actor who is disabled or no
    // superuser now ends it, also before the user-change worker ends the row.
    let mark = match (kind, row.actor) {
        (SessionKind::Impersonation, Some(_)) if !row.actor_may_act => return Err(AuthRefusal::SessionEnded),
        (SessionKind::Impersonation, Some(actor)) => {
            Some(CommitMark { session: sid.to_string(), actor: UserId::from(actor), user: UserId::from(row.user.clone()) })
        }
        (SessionKind::Impersonation, None) => return Err(AuthRefusal::InvalidToken),
        _ => None,
    };
    Ok(Identity {
        user: session_user(UserId::from(row.user), role, kind, row.mfa, row.package, row.reason),
        kind,
        // A package session never proves a second factor, whatever its row holds (as the hub and `session_user` do).
        mfa: row.mfa && kind != SessionKind::Package,
        scopes: None,
        binding: Binding::Session { id: sid.to_string(), generation },
        expires_at,
        mark,
        user_tag: row.user_tag.filter(|_| kind != SessionKind::Impersonation),
    })
}

impl Authenticator for AuthAuthenticator {
    /// Spec 9.2: the access token is verified (spec 7.1; one load of the signing keys for a `kid` that the server does
    /// not hold), its session must not be in the ended-session set, and then one read gives the session row and the
    /// user row. The role is the one of now. The use counts for `last_used_at` (plan Correction 18).
    fn authenticate(&self, token: &str) -> Result<Identity, AuthRefusal> {
        let auth = &self.0;
        // A text with the API token prefix is an API token (spec 9.2, 22): its row decides; it never is an access token.
        if crate::api_tokens::parse(&auth.settings().api_token_prefix, token).is_some() {
            return auth.api_token_check(token);
        }
        let now = auth.timer.now_ms();
        let verify = || verify_access(&auth.keys, token, &auth.issuer, &auth.audience, auth.longest_life_s(), now);
        let claims = match verify() {
            Err(AuthRefusal::InvalidToken) => match auth.kid_to_load(token, now) {
                Some(kid) if auth.load_kid(&kid) => verify(),
                _ => Err(AuthRefusal::InvalidToken),
            },
            other => other,
        }?;
        session_identity(auth, &claims.sid, claims.generation, Some((&claims.sub, &claims.knd)), now)
    }

    /// The recheck of a connection (spec 2d 8.2 step 6): the row of its binding, read as `authenticate` reads it after the
    /// check of the token. A session row goes through the same checks (the ended-session set, the end, the limits, the
    /// user, the actor of an impersonation); an API token row through the checks of `api_token_check` but the hash of
    /// its text, which the `hello` checked.
    fn recheck(&self, binding: &Binding) -> Result<Identity, AuthRefusal> {
        let auth = &self.0;
        match binding {
            Binding::Session { id, generation } => session_identity(auth, id, *generation, None, auth.timer.now_ms()),
            Binding::ApiToken(id) => auth.api_token_recheck(id),
        }
    }

    /// Spec 21: before each frame of an impersonation connection that reads or writes, the session must not have ended,
    /// and its actor must be, by its row now, a superuser who is not disabled.
    fn check_actor(&self, mark: &CommitMark) -> Result<(), AuthRefusal> {
        let auth = &self.0;
        if auth.is_ended(&mark.session) {
            return Err(AuthRefusal::SessionEnded);
        }
        let session = mark.session.clone();
        let may = auth
            .db
            .auth_read(move |conn| crate::impersonation::actor_may_act(conn, &session))
            .map_err(|error| AuthRefusal::of_read("the actor of the session cannot be read", &error))?;
        if may { Ok(()) } else { Err(AuthRefusal::SessionEnded) }
    }

    /// The `token` frame (spec 9.2, D11): a new access token for a live session of kind `user` or `package`. It is signed on the
    /// writer, in the transaction that raises `tokens_until` (spec 9.4), so an end of the session that commits first
    /// refuses it, and one that commits after it sees the new `exp`. No refresh token rotates. The token has the
    /// generation of the binding, never the one of the row, so a socket that proved one pair proves no later one (G114).
    fn access_token(&self, binding: &Binding) -> Result<(String, i64), AuthRefusal> {
        let Binding::Session { id: sid, generation } = binding else { return Err(AuthRefusal::InvalidToken) };
        let generation = *generation;
        let auth = self.0.clone();
        if auth.is_ended(sid) {
            return Err(AuthRefusal::SessionEnded);
        }
        let now = auth.timer.now_ms();
        let (service, id) = (auth.clone(), sid.clone());
        // The write runs on a thread with no runtime, and the check of a candidate starts its confirmation on one.
        let runtime = tokio::runtime::Handle::try_current().ok();
        type Outcome = (Result<(String, i64), AuthRefusal>, Ended);
        let (_, (outcome, ended)) = auth
            .db
            .system_write(Vec::new(), move |tx| -> Result<Outcome, WriteError> {
                let Some(row) = read_session(tx, &id)? else { return Ok((Err(AuthRefusal::InvalidToken), Vec::new())) };
                // A refusal returns before `note_use`, so a session past its idle limit gets no new use. A session at
                // a limit ends here, in this transaction (review 14, item 3).
                match check(&service, &id, &row, now) {
                    Ok(_) => {}
                    Err(Refused::AtLimit) => return Ok((Err(AuthRefusal::SessionEnded), end_at_limit_in(&service, tx, &id, now)?)),
                    Err(Refused::Other(refusal)) => return Ok((Err(refusal), Vec::new())),
                }
                // A `user` session and a `package` session renew; the new token keeps the kind of the row. Each other
                // kind is refused (fail closed).
                let kind = match SessionKind::parse(&row.kind) {
                    Some(kind @ (SessionKind::User | SessionKind::Package)) => kind,
                    Some(SessionKind::Impersonation | SessionKind::ApiToken) | None => {
                        return Ok((Err(AuthRefusal::InvalidToken), Vec::new()));
                    }
                };
                // In this write, so no dead generation is signed (G114 section 11).
                let _runtime = runtime.as_ref().map(tokio::runtime::Handle::enter);
                if let Err(refusal) = service.check_generation(&id, generation, Some(&row.generations)) {
                    return Ok((Err(refusal), Vec::new()));
                }
                let (token, expires_at) = service.access_token_within(&row.user, &id, kind, generation, now, row.expires_at);
                tx.execute("UPDATE _sessions SET tokens_until = max(tokens_until, ?1) WHERE id = ?2", rusqlite::params![expires_at, id])?;
                Ok((Ok((token, expires_at)), Vec::new()))
            })
            .map_err(|error| AuthRefusal::Storage(format!("the session cannot be read or written: {error}")))?;
        auth.after_end(ended);
        let issued = outcome?;
        auth.note_use(sid, now);
        Ok(issued)
    }
}
