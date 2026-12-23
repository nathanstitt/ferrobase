//! A session that the route of a package starts (the package-sessions design): its proof and the rule of its reason.
//! The session has the kind `package`; in `/api/auth` it can only refresh (R3), sign out (R4), read itself (R6) and read
//! its own row (R9). The demo marker `users.demo_package` (R10) names the one package that can start a session of the
//! user with no proof.
use std::net::IpAddr;

use ferrobase_data::{Op, PackageName, Row, Value as DataValue};
use rusqlite::{OptionalExtension as _, Transaction};
use serde_json::json;

use crate::{
    AuthError, AuthResult,
    events::Source,
    manage::{Refusal, actor_in},
    ops::{map_guard, not_found, note_from, users},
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
