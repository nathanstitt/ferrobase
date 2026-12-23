//! A session that the route of a package starts (the package-sessions design): its proof and the rule of its reason.
//! The session has the kind `package`; in `/api/auth` it can only refresh (R3), sign out (R4), read itself (R6) and read
//! its own row (R9). The demo marker `users.demo_package` (R10) names the one package that can start a session of the
//! user with no proof.
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::PoisonError;
use std::time::Duration;

use ferrobase_data::grants::SessionsGrant;
use ferrobase_data::{Op, PackageName, Row, SeatActor, SeatCause, SeatKind, UserId, Value as DataValue, WriteError};
use ferrobase_sync::auth::SessionKind;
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
    service::{Actor, Auth, Request, SessionAnswer, UserView},
    sessions::{Ended, Grant, NewSession, PackageStart, Prepared, Started, Which, storage, user_disabled},
    settings::{AuthSettings, OrgSettings},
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

/// The email-proof starts of one target user in 15 minutes (class K, decision D3).
pub const PACKAGE_STARTS_PER_TARGET: u32 = 10;

/// The shortest life of a package session that a start may ask for (`ttlMs`, R14): 5 minutes.
pub const MIN_PACKAGE_TTL_MS: i64 = 300_000;

/// The absolute life of a session: `auth.sessionMaxDays`, in milliseconds.
pub(crate) fn max_session_ms(settings: &AuthSettings) -> i64 {
    i64::from(settings.session_max_days) * 24 * 60 * 60 * 1000
}

/// The rule of the `ttlMs` of a start (R14): [`MIN_PACKAGE_TTL_MS`] to `auth.sessionMaxDays`.
///
/// # Errors
///
/// `invalid_request` (400).
pub fn check_ttl(settings: &AuthSettings, ttl_ms: i64) -> AuthResult<()> {
    let max = max_session_ms(settings);
    if (MIN_PACKAGE_TTL_MS..=max).contains(&ttl_ms) {
        return Ok(());
    }
    Err(AuthError::new("invalid_request", 400, format!("ttlMs is a whole number of milliseconds from {MIN_PACKAGE_TTL_MS} to {max}")))
}

/// The arguments of [`Auth::package_start`] (`ctx.auth.sessions.start`, R13).
#[derive(Debug, Clone, Copy)]
pub struct StartArgs<'a> {
    /// The package of the route call.
    pub package: &'a PackageName,
    /// The grant `sessions` of the package.
    pub grant: &'a SessionsGrant,
    /// The normal-form email that a code of this package proved in this call, if any. The caller gives only the proof of
    /// the same package.
    pub proof_email: Option<&'a str>,
    /// The id of the user of the session.
    pub user: &'a str,
    /// The reason of the session: see [`check_reason`].
    pub reason: &'a str,
    /// The life of the session in milliseconds; `None` for the normal limits.
    pub ttl_ms: Option<i64>,
    /// The route request.
    pub request: &'a Request<'a>,
}

/// What the write of a start found.
enum StartOutcome {
    /// The session row is written: the prepared session of the proof, the user, and the sessions that the cap ended.
    Started(Box<Prepared>, UserView, Ended),
    /// A check refused the start; nothing was written.
    Refused(AuthError),
}

/// The values of the target of a start that the checks of R13 read, in the write.
struct StartTarget {
    deleted: bool,
    disabled: bool,
    superuser: bool,
    role: String,
    marker: Option<String>,
    email: Option<String>,
}

/// The target `id` as a start reads it in `tx`: the user row and the email of its credential.
fn start_target_in(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<StartTarget>> {
    tx.query_row(
        "SELECT u.deleted, u.disabled, u.superuser, u.role, u.demo_package, c.email \
         FROM users u LEFT JOIN _credentials c ON c.user = u.id WHERE u.id = ?1",
        [id],
        |row| {
            Ok(StartTarget {
                deleted: row.get(0)?,
                disabled: row.get(1)?,
                superuser: row.get(2)?,
                role: row.get(3)?,
                marker: row.get(4)?,
                email: row.get(5)?,
            })
        },
    )
    .optional()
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

/// The refusal of a start of a package whose `sessions` grant is not in force (R19).
fn capability_missing(package: &str) -> AuthError {
    AuthError::new(
        "capability_missing",
        403,
        format!("a start or an ensure needs the capability sessions of the package {package}, and it is not in force"),
    )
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
        // R19: a package whose grant is not in force (revoked, or out of the app) gets no user, also not one that is
        // found. The write checks it again, as a start does: a revoke between here and the write is refused there.
        if !self.session_grant_in_force(args.package.as_str()) {
            return Err(capability_missing(args.package.as_str()));
        }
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
            let (auth, package) = (self.arc()?, args.package.as_str().to_string());
            move |tx: &Transaction<'_>| {
                // R19, in the write: a revoke sets the set before its own write, so an ensure after it is refused here.
                if !auth.session_grant_in_force(&package) {
                    return Err(kept.refuse(capability_missing(&package)));
                }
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

    /// `ctx.auth.sessions.start` (R13): a session of the kind `package` for the user `args.user`, with a refresh token
    /// and no step-up proof. Call it on a blocking thread. Each call is a new session: two starts at once make two rows.
    ///
    /// First the reason and the ttl (`invalid_request`), then class K by the client address (`rate_limited`). Then ONE
    /// system write reads the user again and refuses, in this order: `not_found` (missing or deleted), `user_disabled`,
    /// `invalid_target` (a superuser, a role not in `start`, a manager role, `auth.firstRole`, or a grant that breaks
    /// the role bounds of the settings now), `proof_required` (no email proof of the user's current email, and no demo
    /// start: the demo marker of the user is this package and the grant has `demo`), `mfa_enrolled` (a confirmed TOTP),
    /// `mfa_required` (`requireMfa` on), and `insecure_transport` (a browser on a plain-http public URL). Then, in the
    /// same write: class K by the target for an email proof ([`PACKAGE_STARTS_PER_TARGET`], counted just before the insert),
    /// the grant ceiling `maxStartsPerHour` of a demo start (by package and target, in 60 minutes), the cap
    /// `auth.packageSessions.maxPerUser` (the oldest live sessions of the user and the package end with the reason
    /// `replaced`), and the row with the event `session.package_start` (actor `package:<name>`).
    ///
    /// # Errors
    ///
    /// The refusals above, `busy`, `storage`.
    pub fn package_start(&self, args: StartArgs<'_>) -> AuthResult<SessionAnswer> {
        check_reason(args.reason)?;
        if let Some(ttl) = args.ttl_ms {
            check_ttl(&self.settings, ttl)?;
        }
        self.throttle.check(LimitClass::K, &ThrottleKey::Address(limit_key(args.request.ip)))?;
        let user = UserId::from(args.user.to_string());
        let actor = Actor::Package { name: args.package.as_str().to_string() };
        let start = PackageStart { package: args.package.as_str(), reason: args.reason, ttl_ms: args.ttl_ms };
        // The proof is known only inside the write, so a session of each proof is ready; the write keeps one.
        let prepare = |proof: Proof| {
            let new = NewSession {
                user: &user,
                kind: SessionKind::Package,
                method: proof.as_str(),
                mfa: false,
                request: args.request,
                actor: Some(&actor),
                package: Some(start),
            };
            self.prepare_session(Grant::PackageStart(proof), new)
        };
        let (by_email, by_demo) = (prepare(Proof::Email)?, prepare(Proof::Demo)?);
        let auth = self.arc()?;
        let now = self.timer.now_ms();
        let (package, grant, target) = (args.package.as_str().to_string(), args.grant.clone(), args.user.to_string());
        let proof_email = args.proof_email.map(str::to_string);
        let (ip, user_agent, browser) = (args.request.ip, args.request.user_agent.to_string(), args.request.browser);
        let (_, outcome) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<StartOutcome, WriteError> {
                // R19, in the write: an end of the package's sessions sets the set before its own write, so a start
                // that comes after that end is refused here, also from a route call of the old pool.
                if !auth.session_grant_in_force(&package) {
                    return Ok(StartOutcome::Refused(capability_missing(&package)));
                }
                let request = Request { ip, user_agent: &user_agent, browser };
                let proof = match auth.start_checks_in(tx, &target, &package, &grant, proof_email.as_deref(), &request) {
                    Ok(proof) => proof,
                    Err(error) => return Ok(StartOutcome::Refused(error)),
                };
                let limited = match proof {
                    // A check that does not count: the count comes just before the insert, so a refused start does not
                    // count for the target.
                    Proof::Email => auth.throttle.check(LimitClass::K, &ThrottleKey::User(target.clone())),
                    Proof::Demo => match grant.demo.as_ref().and_then(|demo| demo.max_starts_per_hour) {
                        Some(limit) => {
                            let key = ThrottleKey::Ceiling(format!("{package}\u{0}{target}"));
                            auth.throttle.check_ceiling(&key, limit, Duration::from_secs(60 * 60))
                        }
                        None => Ok(()),
                    },
                };
                if let Err(error) = limited {
                    return Ok(StartOutcome::Refused(error));
                }
                let ended = auth.cap_in(tx, &package, &target, now)?;
                let prepared = match proof {
                    Proof::Email => by_email,
                    Proof::Demo => by_demo,
                };
                if proof == Proof::Email {
                    // Counted just before the insert: a rollback after it counts one too many, which is the safe side.
                    auth.throttle.fail(LimitClass::K, &ThrottleKey::User(target.clone()));
                }
                match prepared.insert(tx)? {
                    Started::Live(user) => Ok(StartOutcome::Started(Box::new(prepared), user, ended)),
                    // The checks above read the same row in this write; a change here is a fault: roll back.
                    Started::Gone | Started::Disabled => {
                        Err(WriteError::Storage("the user of a package start changed in its write".into()))
                    }
                }
            })
            .map_err(storage)?;
        match outcome {
            StartOutcome::Refused(error) => Err(error),
            StartOutcome::Started(prepared, user, ended) => {
                self.after_end(ended);
                Ok(prepared.answer(user))
            }
        }
    }

    /// The checks of R13 on the target `target` of a start of `package`, in the write `tx`, in their order; the proof.
    fn start_checks_in(
        &self,
        tx: &Transaction<'_>,
        target: &str,
        package: &str,
        grant: &SessionsGrant,
        proof_email: Option<&str>,
        request: &Request<'_>,
    ) -> AuthResult<Proof> {
        let found = start_target_in(tx, target).map_err(storage)?;
        let Some(user) = found.filter(|user| !user.deleted) else { return Err(not_found()) };
        if user.disabled {
            return Err(user_disabled());
        }
        let settings = &self.settings;
        if above_demo(settings, &user.role, user.superuser) || !grant.start.contains(&user.role) {
            return Err(AuthError::new(
                "invalid_target",
                422,
                "a package starts sessions only for a role of sessions.start that is not a manager role or the first role, and never for a superuser",
            ));
        }
        if let Some(problem) = grant.role_problem(&settings.roles, &settings.manager_roles, &settings.first_role) {
            return Err(AuthError::new("invalid_target", 422, problem));
        }
        // The email proof is of the user's email now: a proof of an email that the user no longer has proves nothing.
        let current = user.email.as_deref().and_then(|email| names::email(email).ok());
        let proof = if proof_email.is_some_and(|proved| current.as_deref() == Some(proved)) {
            Proof::Email
        } else if user.marker.as_deref() == Some(package) && grant.demo.is_some() {
            Proof::Demo
        } else {
            return Err(proof_required());
        };
        if crate::mfa::enrolled_in(tx, target).map_err(storage)? {
            return Err(AuthError::new("mfa_enrolled", 403, "the user has a second factor: a package cannot start a session of it"));
        }
        if OrgSettings::require_mfa_in(tx)? {
            return Err(AuthError::new("mfa_required", 403, "the org requires a second factor: a package cannot start a session"));
        }
        // `password_change_required` (403) comes here when the state of a required password change exists (F7).
        self.secure_transport(request)?;
        Ok(proof)
    }

    /// The cap of R21 in `tx`: while the user `target` has `auth.packageSessions.maxPerUser` live sessions of `package`
    /// or more, the oldest (by `created_at`) ends with the reason `replaced`, so that the new one fits.
    fn cap_in(&self, tx: &Transaction<'_>, package: &str, target: &str, now: i64) -> Result<Ended, WriteError> {
        let live: i64 = tx.query_row(
            "SELECT count(*) FROM _sessions WHERE kind = 'package' AND package = ?1 AND user = ?2 AND ended_at IS NULL",
            params![package, target],
            |row| row.get(0),
        )?;
        let over = live - i64::from(self.settings.package_sessions_max_per_user) + 1;
        let mut ended = Vec::new();
        if over <= 0 {
            return Ok(ended);
        }
        let oldest: Vec<String> = {
            let mut statement = tx.prepare(
                "SELECT id FROM _sessions WHERE kind = 'package' AND package = ?1 AND user = ?2 AND ended_at IS NULL \
                 ORDER BY created_at, seq LIMIT ?3",
            )?;
            statement.query_map(params![package, target, over], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for id in oldest {
            ended.extend(self.ended_in(tx, Which::One(&id), "replaced", now)?);
        }
        Ok(ended)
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
        self.set_demo_marker(actor, user, None, &Source::default(), Some(package.as_str())).map(|ended| ended.is_some())
    }

    /// Sets the `sessions` grant of `package` in force to `grant` (R19: a live grant, change or revoke). A revoke
    /// (`None`) takes the package out of the set first and then ends each live session of it with the reason
    /// `package_revoked`, so a start after the end is refused. A grant puts the package in the set, and in one write ends
    /// each live session of the package that the grant no longer covers (see [`Auth::set_session_packages`]): a narrower
    /// grant leaves no session that it would refuse now. Before the server set the packages a grant adds nothing: each
    /// start stays refused. Returns how many sessions ended.
    ///
    /// # Errors
    ///
    /// `storage`; nothing ended then, and the set is as `grant` says.
    pub fn set_session_grant(&self, package: &str, grant: Option<&SessionsGrant>) -> AuthResult<usize> {
        if let Some(set) = self.session_packages.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            if grant.is_some() {
                set.insert(package.to_string());
            } else {
                set.remove(package);
            }
        }
        let grants: BTreeMap<String, SessionsGrant> = grant.map(|grant| (package.to_string(), grant.clone())).into_iter().collect();
        self.end_outside_grants(Some(package), grants)
    }

    /// True when the `sessions` grant of `package` is in force (see [`Auth::set_session_packages`]).
    fn session_grant_in_force(&self, package: &str) -> bool {
        self.session_packages.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|set| set.contains(package))
    }

    /// Sets the packages whose `sessions` grant is in force to the keys of `grants` (R19), then, in one write, ends with
    /// the reason `package_revoked` each live package session that the grants in force do not cover: a session of
    /// another package, a demo session (`method = 'demo'`) of a package whose grant has no `demo`, and a session whose
    /// user has a role that is not in the `start` of the grant (or that has no user row). The set comes first: a start
    /// whose write runs after the end reads the new set in its write and is refused, and a start whose write ran before
    /// it is ended by it. The start, an operation and a reload call it with the grants of their app. It covers a package
    /// that left the app, a manifest that dropped or narrowed `sessions`, and an uninstall or a revoke by the CLI with no
    /// server. Returns how many sessions ended.
    ///
    /// # Errors
    ///
    /// `storage`; nothing ended then, and the new set is in force.
    pub fn set_session_packages(&self, grants: &BTreeMap<String, SessionsGrant>) -> AuthResult<usize> {
        let keep: BTreeSet<String> = grants.keys().cloned().collect();
        *self.session_packages.lock().unwrap_or_else(PoisonError::into_inner) = Some(keep);
        self.end_outside_grants(None, grants.clone())
    }

    /// In one write, ends with the reason `package_revoked` each live package session (of `only`, or of each package
    /// for `None`) that `grants` does not cover; see [`Auth::set_session_packages`]. Returns how many sessions ended.
    fn end_outside_grants(&self, only: Option<&str>, grants: BTreeMap<String, SessionsGrant>) -> AuthResult<usize> {
        let (auth, only, now) = (self.arc()?, only.map(str::to_string), self.timer.now_ms());
        let (_, ended) = self
            .db
            .system_write(Vec::new(), move |tx| {
                // The role is read in the write, so a role change that commits first is seen.
                let live: Vec<(String, String, String, Option<String>)> = {
                    let mut statement = tx.prepare(
                        "SELECT s.id, s.package, s.method, u.role FROM _sessions s LEFT JOIN users u ON u.id = s.user \
                         WHERE s.kind = 'package' AND s.package IS NOT NULL AND s.ended_at IS NULL \
                         AND (?1 IS NULL OR s.package = ?1)",
                    )?;
                    statement
                        .query_map([&only], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                        .collect::<rusqlite::Result<_>>()?
                };
                let covered = |package: &str, method: &str, role: Option<&str>| {
                    grants.get(package).is_some_and(|grant| {
                        (method != "demo" || grant.demo.is_some()) && role.is_some_and(|role| grant.start.iter().any(|start| start == role))
                    })
                };
                let mut ended = Vec::new();
                for (id, package, method, role) in &live {
                    if !covered(package, method, role.as_deref()) {
                        ended.extend(auth.ended_in(tx, Which::One(id), "package_revoked", now)?);
                    }
                }
                Ok::<_, WriteError>(ended)
            })
            .map_err(storage)?;
        let count = ended.len();
        self.after_end(ended);
        Ok(count)
    }

    /// [`Auth::set_demo_package`] with the source of a request in the events: as [`Auth::set_demo_marker`].
    pub(crate) fn set_demo_package_from(
        &self,
        actor: &Actor,
        user: &str,
        package: Option<&PackageName>,
        source: &Source,
    ) -> AuthResult<Option<usize>> {
        self.set_demo_marker(actor, user, package, source, None)
    }

    /// The write of the demo marker. With `only_from`, a marker that is not that package changes nothing; the check in
    /// the write that the marker is unchanged keeps that true against a write between. `None` when the marker did not
    /// change; else how many demo sessions of the old marker ended.
    fn set_demo_marker(
        &self,
        actor: &Actor,
        user: &str,
        package: Option<&PackageName>,
        source: &Source,
        only_from: Option<&str>,
    ) -> AuthResult<Option<usize>> {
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
            return Ok(None);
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
        // A clear or a change of the marker ends the user's demo sessions of the old package in the same write (R19):
        // the check in `first` makes sure that the old package is the marker that this write replaces.
        let (auth, cleared) = (self.arc()?, old.marker);
        let ended = self
            .db
            .system_write_checked(first, ops, move |tx| {
                for (event, detail) in notes {
                    note_from(tx, event, Some(&target), &actor, now, detail, &source)?;
                }
                let Some(cleared) = cleared else { return Ok(Vec::new()) };
                let user = UserId::from(target);
                Ok(auth.ended_in(tx, Which::DemoSessionsOf(&user, &cleared), "demo_cleared", now)?)
            })
            .map_err(|error| refusal.or(error, map_guard))?
            .1;
        let count = ended.len();
        self.after_end(ended);
        Ok(Some(count))
    }
}
