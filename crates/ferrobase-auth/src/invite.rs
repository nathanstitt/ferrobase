//! Invites (spec 16.1, D19): R40 makes the user at once with an invite token, R41 makes a new token, R42 ends it, R19
//! reads it and R20 accepts it. There is no open sign-up. A user who has not accepted has no password and no provider
//! identity, so the user cannot sign in. Each check of a manager on a target runs again inside the write (review 20,
//! item 1).
use ferrobase_data::{ActorKind, Op, Row, SeatKind, User, UserId, Value as DataValue, WriteError};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    account::check_name,
    events::Source,
    mail::{MailDraft, MailKind, MailValues},
    mail_tokens::{self, IssuedToken, MailTokenKind, NewToken},
    manage::{Act, Refusal, allow, check_in},
    names,
    ops::{check_role, map_guard, note_from, seat_cause, users},
    password::UserNames,
    secrets::MacLabel,
    service::{Actor, Auth, ProviderView, Request, SignedIn, UserView},
    sessions::storage,
    settings::SignInWith,
    throttle::{LimitClass, ThrottleKey},
};

/// The whole minutes from `issued_at` to `expires_at` (milliseconds), rounded up: a token that lives 30 minutes says
/// 30, whatever the time of the mail.
fn minutes_of_life(expires_at: i64, issued_at: i64) -> i64 {
    (expires_at.saturating_sub(issued_at).max(0).saturating_add(59_999)) / 60_000
}

/// The body of R40, and the invite of `user.create` (spec 12.7, 26.2).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InviteArgs {
    /// The id of the new user, a ULID that the client made.
    pub id: String,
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
    /// True to send the invite mail to the email.
    #[serde(default)]
    pub send_mail: bool,
}

/// The body of R41: whether a mail goes, and to which address.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendMail {
    /// True to send the invite mail.
    #[serde(default)]
    pub send_mail: bool,
    /// Another address than the user's; the user's address does not change.
    #[serde(default)]
    pub send_to: Option<String>,
}

/// An invite token in an answer (spec 12.7): `{token, link, expiresAt}`. The token is a secret: [`std::fmt::Debug`]
/// does not print it.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteAnswer {
    /// The token.
    pub token: String,
    /// The link of the URL template of the kind; `null` when the app set none (spec 15.2).
    pub link: Option<String>,
    /// When the token ends, in milliseconds.
    pub expires_at: i64,
}

impl std::fmt::Debug for InviteAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InviteAnswer").field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

impl From<IssuedToken> for InviteAnswer {
    fn from(issued: IssuedToken) -> InviteAnswer {
        InviteAnswer { token: issued.token.to_string(), link: issued.link, expires_at: issued.expires_at }
    }
}

/// The answer of R40.
#[derive(Debug, Clone, Serialize)]
pub struct Invited {
    /// The new user.
    pub user: UserView,
    /// The invite.
    pub invite: InviteAnswer,
}

/// The answer of R19: what the accept page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteView {
    /// The email of the invited user.
    pub email: Option<String>,
    /// The shown name.
    pub name: String,
    /// `email` or `username`: the name that signs in.
    pub sign_in_with: &'static str,
    /// The username.
    pub username: Option<String>,
    /// The enabled providers, which can accept the invite (Task 33 adds the accept).
    pub providers: Vec<ProviderView>,
}

fn invalid_request(message: &str) -> AuthError {
    AuthError::new("invalid_request", 400, message.to_string())
}

/// True when the user `id` accepted the invite: a password or a provider identity (spec 16.1), or the mark of a forced
/// remove of the user's last provider (`lost_method_at`, the ruling after Task 32). A user that a package or a demo seed
/// made with no password (`package_made_at`, the package-sessions design) is active too: it was never invited.
pub(crate) fn active(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT coalesce((SELECT password IS NOT NULL OR lost_method_at IS NOT NULL OR package_made_at IS NOT NULL \
         FROM _credentials WHERE user = ?1), 0) \
         OR EXISTS (SELECT 1 FROM _oauth_identities WHERE user = ?1)",
        [id],
        |row| row.get(0),
    )
}

fn already_active() -> AuthError {
    AuthError::new("conflict", 409, "the user has accepted the invite already")
}

impl Auth {
    /// R40: a new user with an invite token, at once (spec 16.1). The role must be one that the actor can give
    /// (spec 6). The `users` row, its `_credentials` row with no password, the token and the event `invite.created`
    /// commit together. With `send_mail` the invite mail goes to the email. The seat check of the app runs in the same
    /// write with the kind `invite`; a refusal writes nothing and sends no mail.
    ///
    /// # Errors
    ///
    /// `invalid_request`, `invalid_email`, `invalid_username`, `invalid_role`, `forbidden`, `conflict` (the email,
    /// username or id is in use), `session_ended`, `user_disabled`, `seat_refused` (402, the app's message),
    /// `seat_check_failed` (503), `storage`.
    pub fn invite(&self, actor: &Actor, args: InviteArgs) -> AuthResult<Invited> {
        self.invite_from(actor, None, args, &Source::default())
    }

    /// [`Auth::invite`] with the source of the request in the event, and `by`, the signed-in user who causes the write
    /// (R40, [`Auth::admin_writer`]).
    pub(crate) fn invite_from(&self, actor: &Actor, by: Option<User>, args: InviteArgs, source: &Source) -> AuthResult<Invited> {
        let email = names::email(&args.email)?;
        let username = args.username.as_deref().map(names::username).transpose()?;
        if let Some(name) = &args.name {
            check_name(name)?;
        }
        check_role(&self.settings, &args.role)?;
        if !ferrobase_data::is_ulid(&args.id) {
            return Err(invalid_request("id must be a ULID"));
        }
        allow(&self.settings, actor, None, Act::Invite { role: &args.role })?;
        let now = self.timer.now_ms();
        let mut row: Row = [
            ("id".to_string(), DataValue::Text(args.id.clone())),
            ("email".to_string(), DataValue::Text(email.clone())),
            ("username".to_string(), username.clone().map_or(DataValue::Null, DataValue::Text)),
            ("role".to_string(), DataValue::Text(args.role.clone())),
            ("superuser".to_string(), DataValue::Bool(false)),
            ("disabled".to_string(), DataValue::Bool(false)),
        ]
        .into_iter()
        .collect();
        if let Some(name) = &args.name {
            row.insert("name".to_string(), DataValue::Text(name.clone()));
        }
        let refusal = Refusal::default();
        let first = {
            let (settings, actor, role, kept) = (self.settings.clone(), actor.clone(), args.role.clone(), refusal.clone());
            let timer = self.timer.clone();
            move |tx: &Transaction<'_>| {
                check_in(&settings, tx, &actor, None, &[Act::Invite { role: &role }], timer.now_ms()).map_err(|error| kept.refuse(error))
            }
        };
        let sent_to = if args.send_mail { email.clone() } else { String::new() };
        let cause = seat_cause(actor, SeatKind::Invite);
        let (settings, actor, source, kept) = (self.settings.clone(), actor.clone(), source.clone(), refusal.clone());
        let (id, role, send_mail) = (args.id.clone(), args.role.clone(), args.send_mail);
        self.admin_write_step();
        let (_, issued) = self
            .db
            .system_write_seated_by(cause, by, first, vec![Op::Insert { collection: users()?, row }], move |tx| {
                tx.execute(
                    "INSERT INTO _credentials (user, email, username, password, password_at) VALUES (?1, ?2, ?3, NULL, 0)",
                    params![id, email, username],
                )?;
                let new = NewToken { kind: MailTokenKind::Invite, user: &id, sent_to: &sent_to, new_email: None, created_by: &actor };
                let issued = mail_tokens::issue(tx, new, now, &settings).map_err(|error| kept.refuse(error))?;
                note_from(tx, "invite.created", Some(&id), &actor, now, json!({"role": role, "sendMail": send_mail}), &source)?;
                Ok(issued)
            })
            .map_err(|error| refusal.or(error, map_guard))?;
        let user = self.user_view(&args.id)?;
        // The stored address (the normal form), which `sent_to` holds too.
        if let (true, Some(to)) = (args.send_mail, user.email.as_deref()) {
            self.send_invite(to, Some(&user.name), &issued);
        }
        Ok(Invited { user, invite: issued.into() })
    }

    /// The mail of `kind` with the token of `issued` to `to`, for the user `name`: the link of the template in the
    /// text and in `Mail::link`, else the bare token (spec 15.2). The mail queue renders it.
    pub(crate) fn token_mail(&self, kind: MailKind, to: &str, name: Option<&str>, issued: &IssuedToken) -> MailDraft {
        let minutes = minutes_of_life(issued.expires_at, issued.issued_at);
        let values = MailValues {
            link: issued.link.clone(),
            token: Some(Zeroizing::new(issued.token.to_string())),
            minutes: Some(minutes),
            user_name: name.map(str::to_string),
            ..MailValues::default()
        };
        MailDraft { kind, to: to.to_string(), values, link: issued.link.clone() }
    }

    /// The mail of `kind` that carries no token (a notice) to `to`, for the user `name`.
    pub(crate) fn notice_mail(&self, kind: MailKind, to: &str, name: Option<&str>) -> MailDraft {
        let values = MailValues { user_name: name.map(str::to_string), ..MailValues::default() };
        MailDraft { kind, to: to.to_string(), values, link: None }
    }

    /// The name of the user `id`, for a mail; `None` when the user cannot be read (a mail still goes: a template that
    /// shows the name of a missing user shows none).
    pub(crate) fn name_of(&self, id: &str) -> Option<String> {
        self.user_view(id).ok().map(|view| view.name)
    }

    /// The invite mail of `issued` to `to` for the user `name`, after the commit. A mail that fails is a log line
    /// (spec 15.1): the answer holds the token.
    fn send_invite(&self, to: &str, name: Option<&str>, issued: &IssuedToken) {
        self.send_mail(self.token_mail(MailKind::Invite, to, name, issued));
    }

    /// R41: a new invite token of the invited user `user`; the older one ends (spec 16.1). With `send.send_mail` the
    /// mail goes to `send.send_to`, else to the user's email; the user's address does not change.
    ///
    /// # Errors
    ///
    /// `not_found`, `conflict` (the user is active), `forbidden`, `invalid_email`, `session_ended`, `user_disabled`,
    /// `storage`.
    pub fn invite_again(&self, actor: &Actor, user: &str, send: SendMail) -> AuthResult<IssuedToken> {
        self.invite_again_from(actor, None, user, send, &Source::default())
    }

    /// [`Auth::invite_again`] with the source of the request in the event, and `by`, the signed-in user who causes the
    /// write (R41).
    pub(crate) fn invite_again_from(
        &self,
        actor: &Actor,
        by: Option<User>,
        user: &str,
        send: SendMail,
        source: &Source,
    ) -> AuthResult<IssuedToken> {
        let send_to = send.send_to.as_deref().map(names::email).transpose()?;
        self.permit(actor, user, Act::Reinvite)?;
        let view = self.user_view(user)?;
        let to = match (send.send_mail, send_to) {
            (false, _) => None,
            (true, Some(to)) => Some(to),
            (true, None) => view.email.clone(),
        };
        let now = self.timer.now_ms();
        let refusal = Refusal::default();
        let first = {
            let (settings, actor, id, kept) = (self.settings.clone(), actor.clone(), user.to_string(), refusal.clone());
            let timer = self.timer.clone();
            move |tx: &Transaction<'_>| {
                check_in(&settings, tx, &actor, Some(&id), &[Act::Reinvite], timer.now_ms()).map_err(|error| kept.refuse(error))?;
                if active(tx, &id)? {
                    return Err(kept.refuse(already_active()));
                }
                Ok(())
            }
        };
        let (settings, actor, source, kept) = (self.settings.clone(), actor.clone(), source.clone(), refusal.clone());
        let (id, sent_to, role) = (user.to_string(), to.clone().unwrap_or_default(), view.role.clone());
        self.admin_write_step();
        let (_, issued) = self
            .db
            .system_write_checked_by(ActorKind::System, by, first, Vec::new(), move |tx| {
                let new = NewToken { kind: MailTokenKind::Invite, user: &id, sent_to: &sent_to, new_email: None, created_by: &actor };
                let issued = mail_tokens::issue(tx, new, now, &settings).map_err(|error| kept.refuse(error))?;
                note_from(tx, "invite.created", Some(&id), &actor, now, json!({"role": role, "again": true}), &source)?;
                Ok(issued)
            })
            .map_err(|error| refusal.or(error, storage))?;
        match to {
            Some(to) => self.send_invite(&to, Some(&view.name), &issued),
            None if send.send_mail => self.drop_mail(None, MailKind::Invite, crate::mail::DropReason::UnknownTarget),
            None => {}
        }
        Ok(issued)
    }

    /// R42: the end of the invite token of `user` (spec 16.1). The user row stays; a manager can delete it with R44. A
    /// user with no live invite token changes nothing.
    ///
    /// # Errors
    ///
    /// `not_found`, `forbidden`, `session_ended`, `user_disabled`, `storage`.
    pub fn invite_revoke(&self, actor: &Actor, user: &str) -> AuthResult<()> {
        self.invite_revoke_from(actor, None, user, &Source::default())
    }

    /// [`Auth::invite_revoke`] with the source of the request in the event, and `by`, the signed-in user who causes the
    /// write (R42).
    pub(crate) fn invite_revoke_from(&self, actor: &Actor, by: Option<User>, user: &str, source: &Source) -> AuthResult<()> {
        self.permit(actor, user, Act::Reinvite)?;
        let now = self.timer.now_ms();
        let refusal = Refusal::default();
        let first = {
            let (settings, actor, id, kept) = (self.settings.clone(), actor.clone(), user.to_string(), refusal.clone());
            let timer = self.timer.clone();
            move |tx: &Transaction<'_>| {
                check_in(&settings, tx, &actor, Some(&id), &[Act::Reinvite], timer.now_ms()).map_err(|error| kept.refuse(error))
            }
        };
        let (actor, source, kept, id) = (actor.clone(), source.clone(), refusal.clone(), user.to_string());
        self.admin_write_step();
        self.db
            .system_write_checked_by(ActorKind::System, by, first, Vec::new(), move |tx| {
                if mail_tokens::revoke(tx, MailTokenKind::Invite, &id).map_err(|error| kept.refuse(error))? {
                    note_from(tx, "invite.revoked", Some(&id), &actor, now, json!({}), &source)?;
                }
                Ok(())
            })
            .map_err(|error| refusal.or(error, storage))?;
        Ok(())
    }

    /// R19: what the accept page of `token` shows (spec 16.1). This route, R20 and R21 are the only ones that say
    /// whether a token is valid (D16).
    ///
    /// # Errors
    ///
    /// `invalid_token` (400), `storage`.
    pub fn invite_inspect(&self, token: &str) -> AuthResult<InviteView> {
        let row = mail_tokens::peek(self, MailTokenKind::Invite, token)?;
        let view = self.user_view(&row.user).map_err(|_| mail_tokens::invalid_token())?;
        Ok(InviteView {
            email: view.email,
            name: view.name,
            sign_in_with: match self.settings.sign_in_with {
                SignInWith::Email => "email",
                SignInWith::Username => "username",
            },
            username: view.username,
            providers: self.provider_views()?,
        })
    }

    /// R20: the accept of `token` with the shown name and a password (spec 16.1). The name, the password and the use
    /// of the token commit together, with the event `invite.accepted`; then the user signs in as after a first factor.
    /// `email_verified` becomes true only when the invite was mailed to the user's own address (question 5).
    ///
    /// # Errors
    ///
    /// `insecure_transport`, `invalid_token` (400), `invalid_request`, `weak_password`, `busy`, `user_disabled`, `storage`.
    pub async fn invite_accept(&self, token: &str, name: &str, password: &str, request: &Request<'_>) -> AuthResult<SignedIn> {
        // Before the token is used: a browser that cannot keep the cookie gets no session.
        self.secure_transport(request)?;
        check_name(name)?;
        let row = mail_tokens::peek(self, MailTokenKind::Invite, token)?;
        let view = self.user_view(&row.user).map_err(|_| mail_tokens::invalid_token())?;
        let names = UserNames { email: view.email.as_deref(), username: view.username.as_deref(), name };
        self.hasher.check_rules(password, &names)?;
        let phc = self.hasher.hash(password).await?;
        let verified = !row.sent_to.is_empty() && view.email.as_deref() == Some(row.sent_to.as_str());
        let mut set = Row::new();
        set.insert("name".into(), DataValue::Text(name.to_string()));
        if verified {
            set.insert("email_verified".into(), DataValue::Bool(true));
        }
        let (token, user, source) = (Zeroizing::new(token.to_string()), row.user.clone(), crate::sessions::source_of(request));
        let accepted = self
            .blocking(move |auth| {
                let now = auth.timer.now_ms();
                let refusal = Refusal::default();
                let kept = refusal.clone();
                let target = user.clone();
                // Before any write (review 21, item 2): a disabled invitee gets no password, and the token stays.
                let first = {
                    let (kept, id) = (refusal.clone(), user.clone());
                    move |tx: &Transaction<'_>| {
                        let disabled: Option<bool> =
                            tx.query_row("SELECT disabled FROM users WHERE id = ?1", [&id], |row| row.get(0)).optional()?;
                        match disabled {
                            None => Err(kept.refuse(mail_tokens::invalid_token())),
                            Some(true) => Err(kept.refuse(AuthError::new("user_disabled", 403, "the user is disabled"))),
                            Some(false) => Ok(()),
                        }
                    }
                };
                auth.db
                    .system_write_checked(first, vec![Op::Update { collection: users()?, id: user.clone().into(), set }], move |tx| {
                        let used = mail_tokens::consume(tx, MailTokenKind::Invite, &token, now).map_err(|error| kept.refuse(error))?;
                        if used.user != target {
                            return Err(kept.refuse(mail_tokens::invalid_token()));
                        }
                        tx.execute("UPDATE _credentials SET password = ?1, password_at = ?2 WHERE user = ?3", params![phc, now, target])?;
                        let fields = crate::events::EventFields {
                            at: now,
                            user: Some(&target),
                            actor: None,
                            session: None,
                            api_token: None,
                            source: &source,
                            detail: json!({"emailVerified": verified}),
                        };
                        crate::events::record_in(tx, "invite.accepted", fields)?;
                        Ok::<(), WriteError>(())
                    })
                    .map_err(|error| {
                        refusal.or(error, |error| {
                            if matches!(error, WriteError::NotFound { .. }) {
                                mail_tokens::invalid_token()
                            } else {
                                crate::ops::storage_or_seat(error)
                            }
                        })
                    })?;
                Ok(())
            })
            .await;
        accepted?;
        crate::mfa::after_first_factor(self, &UserId::from(row.user), "invite", request)
    }

    /// Class M of a mail route (spec 14.2): each request counts by the client address `ip` and by the target address
    /// `to` (its keyed hash); past a limit, 429. A refused request is noted to the mailer as a dropped mail of `kind`
    /// ([`crate::mail::Mailer::dropped`]; only the mail service of `ferrobase test-server` keeps it, plan test-e2e Task 5c).
    ///
    /// # Errors
    ///
    /// `rate_limited`.
    pub(crate) fn mail_limit(&self, ip: std::net::IpAddr, to: Option<&str>, kind: crate::mail::MailKind) -> AuthResult<()> {
        let limited = self.throttle.check(LimitClass::M, &ThrottleKey::Address(crate::http::address::limit_key(ip))).and_then(|()| {
            let Some(to) = to else { return Ok(()) };
            let key = self.master().mac_key(MacLabel::Throttle).mac(&[b"mail", names::normal(to).as_bytes()]);
            self.throttle.check(LimitClass::M, &ThrottleKey::Name(key))
        });
        if limited.is_err() {
            self.drop_mail(to.map(str::to_string), kind, crate::mail::DropReason::Throttled);
        }
        limited
    }

    /// Notes to the mailer a mail of `kind` to `to` that is not sent for `reason` (plan test-e2e, Task 5c). The note
    /// holds the normal form of `to`, whatever the caller gives.
    pub(crate) fn drop_mail(&self, to: Option<String>, kind: crate::mail::MailKind, reason: crate::mail::DropReason) {
        let to = to.as_deref().map(names::normal);
        self.mailer.dropped(crate::mail::DroppedMail { to, kind, reason });
    }

    /// True when `user` can sign in (a password or a provider identity).
    pub(crate) fn is_active(&self, user: &str) -> AuthResult<bool> {
        let user = user.to_string();
        self.db.auth_read(move |conn| active(conn, &user)).map_err(storage)
    }
}
