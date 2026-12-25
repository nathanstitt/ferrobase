//! Impersonation (spec 21, R33; plan Task 31): a superuser with step-up, on a session of kind `user`, starts a session
//! of kind `impersonation` on a user who is not a superuser and not disabled. The session has no refresh token; its one
//! access token lives to the session's end (`auth.impersonation.minutes`). An actor session has at most one live
//! impersonation session: a new start ends the old one. The start writes `impersonation.start`, and the target gets a
//! notice mail (`auth.impersonation.notice`). Each end writes `impersonation.stop` (`Auth::ended_in`).
use ferrobase_data::{UserId, WriteError};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, params};
use serde::Serialize;

use crate::{
    AuthError, AuthResult,
    mail::{MailDraft, MailKind, MailValues, utc_minute},
    service::{Actor, Auth, Caller, Request, SessionView, UserView},
    sessions::{Ended, Grant, NewSession, Started, Which, storage},
};

/// The answer of R33 (spec 12.5): one access token, and no refresh token.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpersonationAnswer {
    /// The access token of the impersonation session. It lives to the session's end.
    pub access_token: String,
    /// When the token and the session end, in milliseconds.
    pub expires_at: i64,
    /// The session.
    pub session: SessionView,
    /// The target.
    pub user: UserView,
}

impl std::fmt::Debug for ImpersonationAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImpersonationAnswer").field("session", &self.session).field("user", &self.user).finish_non_exhaustive()
    }
}

fn invalid_target() -> AuthError {
    AuthError::new("invalid_target", 422, "the target must be a user who exists, is not disabled and is not a superuser")
}

fn forbidden() -> AuthError {
    AuthError::new("forbidden", 403, "only a superuser can impersonate")
}

/// True when the actor of the impersonation session `session` is, by its row now, a superuser who is not disabled
/// (spec 21; final review of 1c, item 6). Each request and each socket frame of the session's token reads it, so a
/// disable of the actor or the loss of `superuser` stops the token at once, before the user-change worker ends the
/// session.
pub(crate) fn actor_may_act(conn: &rusqlite::Connection, session: &str) -> rusqlite::Result<bool> {
    let may: Option<bool> = conn
        .query_row(
            "SELECT u.superuser = 1 AND u.disabled = 0 FROM _sessions s JOIN users u ON u.id = s.actor WHERE s.id = ?1",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    Ok(may == Some(true))
}

/// What the write of R33 found.
enum Outcome {
    Started(Box<crate::sessions::Prepared>, UserView, Ended),
    Refused(AuthError, Ended),
}

impl Auth {
    /// R33 (spec 21): `caller`, a session of kind `user` of a superuser with step-up, starts an impersonation session
    /// on `target`. The checks of the actor and of the target run again inside the write, so a change between the reads
    /// and the write cannot pass. The old impersonation session of the caller's session ends in the same write (the
    /// reason `replaced`).
    ///
    /// # Errors
    ///
    /// `not_allowed` (not a session of kind `user`), `forbidden` (not a superuser), `reauth_required`, `session_ended`,
    /// `invalid_target`, `not_found` (a deleted target, spec 6a), `storage`.
    pub fn impersonate(&self, caller: &Caller, target: &str, request: &Request<'_>) -> AuthResult<ImpersonationAnswer> {
        if caller.kind != SessionKind::User {
            return Err(AuthError::new("not_allowed", 403, "only a signed-in session of a user can impersonate"));
        }
        let actor = self.actor_of(&caller.session)?.ok_or_else(|| AuthError::new("session_ended", 401, "the session ended"))?;
        if !matches!(actor, Actor::User { superuser: true, .. }) {
            return Err(forbidden());
        }
        self.require_step_up(caller)?;
        let target_id = UserId::from(target.to_string());
        let new = NewSession {
            user: &target_id,
            kind: SessionKind::Impersonation,
            method: "impersonation",
            mfa: false,
            request,
            actor: Some(&actor),
            package: None,
        };
        let prepared = self.prepare_session(Grant::Impersonation, new)?;
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        let (actor_id, actor_session) = (caller.user.to_string(), caller.session.clone());
        let (_, outcome) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<Outcome, WriteError> {
                // The actor, again in the write: a superuser who is not disabled, on a live session of its own.
                let actor_now: Option<(bool, bool)> = tx
                    .query_row(
                        "SELECT u.superuser, u.disabled FROM _sessions s JOIN users u ON u.id = s.user \
                         WHERE s.id = ?1 AND s.user = ?2 AND s.kind = 'user' AND s.ended_at IS NULL",
                        params![actor_session, actor_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                match actor_now {
                    None | Some((_, true)) => {
                        return Ok(Outcome::Refused(AuthError::new("session_ended", 401, "the session ended"), Vec::new()));
                    }
                    Some((false, false)) => return Ok(Outcome::Refused(forbidden(), Vec::new())),
                    Some((true, false)) => {}
                }
                let target_now: Option<(bool, bool, bool)> = tx
                    .query_row("SELECT superuser, disabled, deleted FROM users WHERE id = ?1", [prepared.user()], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .optional()?;
                match target_now {
                    Some((false, false, false)) => {}
                    // An admin op on a deleted user is `not_found` (spec 6a, ruling 5).
                    Some((_, _, true)) => return Ok(Outcome::Refused(crate::ops::not_found(), Vec::new())),
                    _ => return Ok(Outcome::Refused(invalid_target(), Vec::new())),
                }
                // An actor session has at most one live impersonation session (spec 21).
                let ended = auth.ended_in(tx, Which::StartedBy(&actor_session), "replaced", now)?;
                match prepared.insert(tx)? {
                    Started::Live(user) => Ok(Outcome::Started(Box::new(prepared), user, ended)),
                    Started::Gone | Started::Disabled => Ok(Outcome::Refused(invalid_target(), ended)),
                }
            })
            .map_err(storage)?;
        let (prepared, user, ended) = match outcome {
            Outcome::Refused(error, ended) => {
                self.after_end(ended);
                return Err(error);
            }
            Outcome::Started(prepared, user, ended) => (prepared, user, ended),
        };
        self.after_end(ended);
        if let (true, Some(to), Actor::User { id, .. }) = (self.settings.impersonation_notice, user.email.as_deref(), &actor) {
            let shown = self.user_view(id.as_str()).ok().map_or_else(|| id.to_string(), |view| shown_actor(&view));
            let values =
                MailValues { actor: Some(shown), at: Some(utc_minute(now)), user_name: Some(user.name.clone()), ..MailValues::default() };
            self.send_mail(MailDraft { kind: MailKind::ImpersonationNotice, to: to.to_string(), values, link: None });
        }
        let answer = prepared.answer(user);
        Ok(ImpersonationAnswer {
            access_token: answer.access_token,
            expires_at: answer.expires_at,
            session: answer.session,
            user: answer.user,
        })
    }
}

/// How the notice names the actor: the shown name and the email, or the id.
fn shown_actor(view: &UserView) -> String {
    match (&view.email, view.name.trim().is_empty()) {
        (Some(email), true) => email.clone(),
        (Some(email), false) => format!("{} <{email}>", view.name.trim()),
        (None, _) => view.id.clone(),
    }
}
