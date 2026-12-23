//! A session that the route of a package starts (the package-sessions design): its proof and the rule of its reason.
//! The session has the kind `package`; in `/api/auth` it can only refresh (R3), sign out (R4), read itself (R6) and read
//! its own row (R9). The demo marker `users.demo_package` (R10) names the one package that can start a session of the
//! user with no proof.
use std::net::IpAddr;

use ferrobase_data::grants::SessionsGrant;
use ferrobase_data::{Op, PackageName, Row, SeatActor, SeatCause, SeatKind, Value as DataValue};
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde_json::json;

use crate::{
    AuthError, AuthResult,
    account::check_name,
    events::Source,
    http::address::{limit_key, stored},
    manage::{Refusal, actor_in},
    names,
    ops::{map_guard, not_found, note_from, users},
    random,
    secrets::MacLabel,
    service::{Actor, Auth},
    sessions::storage,
    settings::AuthSettings,
    throttle::{LimitClass, ThrottleKey},
};

/// What proved the user of a package session at its start. It is also the `method` of the session row (decision D1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// The user redeemed an email-proof code in the same route call.
    Email,
    /// The user is a demo user of the package; no proof.
    Demo,
}

impl Proof {
    /// The text of the proof: `email` or `demo`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Proof::Email => "email",
            Proof::Demo => "demo",
        }
    }
}

/// The most bytes of the reason of a package session.
pub const REASON_BYTES: usize = 200;

/// The rule of the reason of a package session: 1 to [`REASON_BYTES`] bytes, with no control character (Cc, `\n` and
/// `\r` among them), no format character (Cf), and no line or paragraph separator (U+2028, U+2029).
///
/// # Errors
///
/// `invalid_request` (400).
pub fn check_reason(text: &str) -> AuthResult<()> {
    let bad = |c: char| crate::ops::is_control_or_format(c) || matches!(c, '\u{2028}' | '\u{2029}');
    if text.is_empty() || text.len() > REASON_BYTES || text.chars().any(bad) {
        return Err(AuthError::new(
            "invalid_request",
            400,
            format!("a reason is 1 to {REASON_BYTES} bytes, with no control, format or line character"),
        ));
    }
    Ok(())
}

/// An email that a code of `package` proved in the route call (the proof slot of the call, R7).
#[derive(Debug, Clone, Copy)]
pub struct ProvedEmail<'a> {
    /// The package whose code it was.
    pub package: &'a PackageName,
    /// The normal form of the email, as the code stored it.
    pub email: &'a str,
}

/// The arguments of [`Auth::package_ensure`] (`ctx.auth.users.ensure`, R12).
#[derive(Debug, Clone, Copy)]
pub struct EnsureArgs<'a> {
    /// The package of the route call.
    pub package: &'a PackageName,
    /// The grant `sessions` of the package.
    pub grant: &'a SessionsGrant,
    /// The email proof of the call, if any.
    pub proof: Option<ProvedEmail<'a>>,
    /// The email of the user, as server code gave it.
    pub email: &'a str,
    /// The name of a new user; `None` gives the local part of the email.
    pub name: Option<&'a str>,
    /// The client address of the route request.
    pub ip: IpAddr,
    /// The user agent of the route request, for the event (cut to 256 characters).
    pub user_agent: &'a str,
}

/// The answer of [`Auth::package_ensure`]: the user, and true when the call made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ensured {
    /// The id of the user.
    pub id: String,
    /// The role of the user.
    pub role: String,
    /// The shown name of the user.
    pub name: String,
    /// The email of the user (the normal form).
    pub email: String,
    /// True when this call made the user.
    pub created: bool,
}

impl Ensured {
    /// The answer as server code gets it: `{ user: { id, role, name, email }, created }`.
    #[must_use]
    pub fn answer(&self) -> serde_json::Value {
        json!({
            "user": { "id": self.id, "role": self.role, "name": self.name, "email": self.email },
            "created": self.created,
        })
    }
}

/// `proof_required` (403): the call has no email proof of this package for this email (R9).
fn proof_required() -> AuthError {
    AuthError::new("proof_required", 403, "redeem an email-proof code of this email in this route call first")
}

/// The user of the normal-form email `email` that is not deleted, as `ensure` gives it.
fn ensured_in(conn: &rusqlite::Connection, email: &str) -> rusqlite::Result<Option<Ensured>> {
    conn.query_row("SELECT id, role, name, email FROM users WHERE email = ?1 AND deleted = 0", [email], |row| {
        Ok(Ensured { id: row.get(0)?, role: row.get(1)?, name: row.get(2)?, email: row.get(3)?, created: false })
    })
    .optional()
}

/// The local part of a normal-form email: the text before its last `@`.
fn local_part(email: &str) -> &str {
    email.rsplit_once('@').map_or(email, |(local, _)| local)
}

/// `invalid_target` (422): a superuser, a manager and a user of `auth.firstRole` never hold the demo marker (R10).
fn not_a_demo_target() -> AuthError {
    AuthError::new("invalid_target", 422, "a demo user cannot be a superuser, a manager or a user of the first role (auth.firstRole)")
}

/// `demo_user_role` (409): a role or superuser change would make a demo user a superuser, a manager or a user of the
/// first role (R10).
fn demo_user_role() -> AuthError {
    AuthError::new(
        "demo_user_role",
        409,
        "a demo user cannot become a superuser, a manager or a user of the first role; clear the demo marker first",
    )
}

/// True for a user that cannot hold the demo marker: a superuser, a role of `auth.managerRoles` (also one that is not in
/// `auth.roles`: the check fails closed), or `auth.firstRole`.
fn above_demo(settings: &AuthSettings, role: &str, superuser: bool) -> bool {
    superuser || settings.manager_roles.iter().any(|each| each == role) || settings.first_role == role
}

/// The check of a role or superuser change of `target` inside its write (R10): when the change gives `role` or sets
/// `superuser`, and the result is a user that cannot hold the demo marker, a target with the marker is
/// `demo_user_role`.
///
/// # Errors
///
/// `demo_user_role`, `storage`.
pub(crate) fn demo_role_check_in(
    settings: &AuthSettings,
    tx: &Transaction<'_>,
    target: &str,
    role: Option<&str>,
    superuser: bool,
) -> AuthResult<()> {
    if !superuser && !role.is_some_and(|role| above_demo(settings, role, false)) {
        return Ok(());
    }
    let marker: Option<Option<String>> =
        tx.query_row("SELECT demo_package FROM users WHERE id = ?1", [target], |row| row.get(0)).optional().map_err(storage)?;
    if marker.flatten().is_some() { Err(demo_user_role()) } else { Ok(()) }
}

/// The check, inside its write, of a password set for `target` other than by its seed (a manager reset link, the use of
/// any reset token, the CLI `set-password`): a user with the demo marker is `demo_user_password` (409). Clear the marker
/// first. The seed of the package sets the password of its own demo user through [`crate::ops::seed_user_reset`], which
/// has no such check.
///
/// # Errors
///
/// `demo_user_password`, `storage`.
pub(crate) fn demo_password_check_in(tx: &Transaction<'_>, target: &str) -> AuthResult<()> {
    let marker: Option<Option<String>> =
        tx.query_row("SELECT demo_package FROM users WHERE id = ?1", [target], |row| row.get(0)).optional().map_err(storage)?;
    if marker.flatten().is_some() {
        Err(AuthError::new(
            "demo_user_password",
            409,
            "the password of a demo user changes only through its seed; clear the demo marker first",
        ))
    } else {
        Ok(())
    }
}

/// The values of a user that the demo marker reads.
struct DemoTarget {
    role: String,
    superuser: bool,
    marker: Option<String>,
}

/// The user `id` as the demo marker reads it. A deleted row is no target (spec 6a).
fn demo_target_in(conn: &rusqlite::Connection, id: &str) -> AuthResult<DemoTarget> {
    conn.query_row("SELECT role, superuser, demo_package FROM users WHERE id = ?1 AND deleted = 0", [id], |row| {
        Ok(DemoTarget { role: row.get(0)?, superuser: row.get(1)?, marker: row.get(2)? })
    })
    .optional()
    .map_err(storage)?
    .ok_or_else(not_found)
}

impl Auth {
    /// Class K of one proof-code mail (T5): each request counts by the client address `ip` (`auth.throttle.packageSessions`
    /// in 15 minutes, with the starts and ensures of that address) and by the keyed hash of `email_norm`, the normal form
    /// of the email (`auth.throttle.packageCodesPerEmail` in `auth.throttle.windowMinutes`). The caller checks before it
    /// makes or mails the code.
    ///
    /// # Errors
    ///
    /// `rate_limited` (429) with the wait.
    pub fn package_code_check(&self, email_norm: &str, ip: IpAddr) -> AuthResult<()> {
        self.throttle.check(LimitClass::K, &ThrottleKey::Address(crate::http::address::limit_key(ip)))?;
        let key = self.master().mac_key(MacLabel::Throttle).mac(&[b"package_code", email_norm.as_bytes()]);
        self.throttle.check(LimitClass::K, &ThrottleKey::Name(key))
    }

    /// `ctx.auth.users.ensure` (R12): the user of the email that the call proved, or a new one. A user that is found (by
    /// the normal form, not deleted) comes back as it is, with no change (Q4). A new user is one seated system write: the
    /// `users` row (a new ULID, the role `create` of the grant, `email_verified` true, the given name or the local part
    /// of the email), its `_credentials` row with no password and the mark `package_made_at` (so it is no pending
    /// invite), and the event `user.created` with the actor `package:<name>`. The seat check of the app sees the kind
    /// `create` and the package as the actor. Of two calls for one email at once, the loser finds the email inside its
    /// write (before the seat check) or loses on the unique index of `_credentials.email`; it reads the winner and
    /// answers `created: false`. Call it on a blocking thread.
    ///
    /// The checks, in order: a `create` role (`invalid_request`), the email (`invalid_email`) and the name
    /// (`invalid_request`), the proof (`proof_required`: a proof of this package for the normal form of this email), the
    /// roles of the grant with the settings of now (`invalid_target`), and class K by the client address
    /// (`rate_limited`).
    ///
    /// # Errors
    ///
    /// The refusals above, `seat_refused` (402), `seat_check_failed` (503), `conflict` (the email is taken outside the
    /// users of the runtime), `busy`, `storage`.
    pub fn package_ensure(&self, args: EnsureArgs<'_>) -> AuthResult<Ensured> {
        let Some(role) = args.grant.create.clone() else {
            return Err(AuthError::new("invalid_request", 400, "the grant has no create role: add sessions.create to the manifest"));
        };
        let email = names::email(args.email)?;
        if let Some(name) = args.name {
            check_name(name)?;
        }
        // Only the email that a code of this package proved in this call: never an email that the request names alone.
        if !args.proof.is_some_and(|proof| proof.package == args.package && proof.email == email) {
            return Err(proof_required());
        }
        let settings = &self.settings;
        if let Some(problem) = args.grant.role_problem(&settings.roles, &settings.manager_roles, &settings.first_role) {
            return Err(AuthError::new("invalid_target", 422, problem));
        }
        self.throttle.check(LimitClass::K, &ThrottleKey::Address(limit_key(args.ip)))?;
        let found = || -> AuthResult<Option<Ensured>> {
            let email = email.clone();
            self.db.auth_read(move |conn| ensured_in(conn, &email)).map_err(storage)
        };
        if let Some(user) = found()? {
            return Ok(user);
        }
        let name = args.name.unwrap_or_else(|| local_part(&email)).to_string();
        check_name(&name)?;
        let now = self.timer.now_ms();
        let id = random::ulid(now)?;
        let row: Row = [
            ("id".to_string(), DataValue::Text(id.clone())),
            ("email".to_string(), DataValue::Text(email.clone())),
            ("name".to_string(), DataValue::Text(name.clone())),
            ("role".to_string(), DataValue::Text(role.clone())),
            ("superuser".to_string(), DataValue::Bool(false)),
            ("disabled".to_string(), DataValue::Bool(false)),
            ("email_verified".to_string(), DataValue::Bool(true)),
        ]
        .into_iter()
        .collect();
        let cause = SeatCause { kind: SeatKind::Create, actor: SeatActor::Package(args.package.clone()) };
        let actor = Actor::Package { name: args.package.as_str().to_string() };
        let source = Source { ip: stored(args.ip), user_agent: args.user_agent.chars().take(256).collect() };
        let detail = json!({"package": args.package.as_str(), "email": email});
        let (target, address) = (id.clone(), email.clone());
        // The email again inside the write, before the insert and its seat check (review of Task 7, item 1): of two calls
        // for one email at once, the loser must not reach the seat check of the app (a full plan would refuse it with
        // `seat_refused` for a user that exists). It gets `conflict`, and a new read below finds the winner.
        let refusal = Refusal::default();
        let first = {
            let (kept, taken) = (refusal.clone(), email.clone());
            move |tx: &Transaction<'_>| {
                let in_use: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM users WHERE email = ?1 AND deleted = 0) \
                     OR EXISTS (SELECT 1 FROM _credentials WHERE email = ?1)",
                    [&taken],
                    |row| row.get(0),
                )?;
                if in_use { Err(kept.refuse(AuthError::new("conflict", 409, "the email is in use"))) } else { Ok(()) }
            }
        };
        let written = self
            .db
            .system_write_seated(cause, first, vec![Op::Insert { collection: users()?, row }], move |tx| {
                // `password_at` is 0 for no password, as for an invite.
                tx.execute(
                    "INSERT INTO _credentials (user, email, username, password, password_at, package_made_at) \
                     VALUES (?1, ?2, NULL, NULL, 0, ?3)",
                    params![target, address, now],
                )?;
                note_from(tx, "user.created", Some(&target), &actor, now, detail, &source)
            })
            .map_err(|error| refusal.or(error, map_guard));
        match written {
            Ok(_) => Ok(Ensured { id, role, name, email, created: true }),
            // The loser of a race for one email: the winner committed first, so a new read finds it.
            Err(error) if error.code == "conflict" => found()?.ok_or(error),
            Err(error) => Err(error),
        }
    }

    /// The check of a new demo user of `role`: `invalid_target` for a superuser, a manager role or `auth.firstRole`.
    ///
    /// # Errors
    ///
    /// `invalid_target`.
    pub fn check_demo_target(&self, role: &str, superuser: bool) -> AuthResult<()> {
        if above_demo(&self.settings, role, superuser) { Err(not_a_demo_target()) } else { Ok(()) }
    }

    /// Sets the demo marker of the user `user` (an id) to `package`, or clears it with `None` (R10), in one system write.
    /// A set writes `user.demo_set` with the package; a clear writes `user.demo_cleared` with the old package; a change to
    /// another package writes both, the clear first. A call that changes nothing writes no event. The actor is a
    /// superuser (R43), the CLI or the system (a seed).
    ///
    /// # Errors
    ///
    /// `forbidden` (another actor), `not_found` (no such user, or a deleted one), `invalid_target` (a set on a superuser, a
    /// manager or a user of the first role), `conflict` (another write changed the marker first), `storage`.
    pub fn set_demo_package(&self, actor: &Actor, user: &str, package: Option<&PackageName>) -> AuthResult<()> {
        self.set_demo_package_from(actor, user, package, &Source::default()).map(|_| ())
    }

    /// Clears the demo marker of `user` only when it is `package`: a seed of `package` that runs again with no `demo`
    /// clears its own marker and keeps the marker of another package (R10). True when the marker changed.
    ///
    /// # Errors
    ///
    /// As [`Auth::set_demo_package`].
    pub fn clear_own_demo_package(&self, actor: &Actor, user: &str, package: &PackageName) -> AuthResult<bool> {
        self.set_demo_marker(actor, user, None, &Source::default(), Some(package.as_str()))
    }

    /// [`Auth::set_demo_package`] with the source of a request in the events; true when the marker changed.
    pub(crate) fn set_demo_package_from(
        &self,
        actor: &Actor,
        user: &str,
        package: Option<&PackageName>,
        source: &Source,
    ) -> AuthResult<bool> {
        self.set_demo_marker(actor, user, package, source, None)
    }

    /// The write of the demo marker. With `only_from`, a marker that is not that package changes nothing; the check in
    /// the write that the marker is unchanged keeps that true against a write between.
    fn set_demo_marker(
        &self,
        actor: &Actor,
        user: &str,
        package: Option<&PackageName>,
        source: &Source,
        only_from: Option<&str>,
    ) -> AuthResult<bool> {
        match actor {
            Actor::User { superuser: true, .. } | Actor::Cli { .. } | Actor::System => {}
            Actor::User { .. } | Actor::Package { .. } => {
                return Err(AuthError::new("forbidden", 403, "only a superuser, the CLI or a seed sets the demo marker"));
            }
        }
        let wanted = package.map(|name| name.as_str().to_string());
        let old = {
            let id = user.to_string();
            self.db.auth_read(move |conn| Ok(demo_target_in(conn, &id))).map_err(storage)??
        };
        if old.marker == wanted || only_from.is_some_and(|from| old.marker.as_deref() != Some(from)) {
            return Ok(false);
        }
        if wanted.is_some() && above_demo(&self.settings, &old.role, old.superuser) {
            return Err(not_a_demo_target());
        }
        let mut notes = Vec::new();
        if let Some(old) = &old.marker {
            notes.push(("user.demo_cleared", json!({"package": old})));
        }
        if let Some(new) = &wanted {
            notes.push(("user.demo_set", json!({"package": new})));
        }
        let refusal = Refusal::default();
        // The actor and the target again inside the write (review 20, item 1): a superuser that lost the flag, a target
        // that became a manager, or a marker that another write changed, refuses the write.
        let first = {
            let (settings, actor, target, kept, timer) =
                (self.settings.clone(), actor.clone(), user.to_string(), refusal.clone(), self.timer.clone());
            let (expected, wanted) = (old.marker.clone(), wanted.clone());
            move |tx: &Transaction<'_>| {
                let check = || -> AuthResult<()> {
                    if let Actor::User { superuser: false, .. } = actor_in(tx, &actor, timer.now_ms())? {
                        return Err(AuthError::new("forbidden", 403, "only a superuser, the CLI or a seed sets the demo marker"));
                    }
                    let now = demo_target_in(tx, &target)?;
                    if now.marker != expected {
                        return Err(AuthError::new("conflict", 409, "another write changed the demo marker: send the change again"));
                    }
                    if wanted.is_some() && above_demo(&settings, &now.role, now.superuser) {
                        return Err(not_a_demo_target());
                    }
                    Ok(())
                };
                check().map_err(|error| kept.refuse(error))
            }
        };
        let set: Row = [("demo_package".to_string(), wanted.map_or(DataValue::Null, DataValue::Text))].into_iter().collect();
        let (now, actor, target, source) = (self.timer.now_ms(), actor.clone(), user.to_string(), source.clone());
        let ops = vec![Op::Update { collection: users()?, id: target.clone().into(), set }];
        self.db
            .system_write_checked(first, ops, move |tx| {
                for (event, detail) in notes {
                    note_from(tx, event, Some(&target), &actor, now, detail, &source)?;
                }
                Ok(())
            })
            .map_err(|error| refusal.or(error, map_guard))?;
        Ok(true)
    }
}
