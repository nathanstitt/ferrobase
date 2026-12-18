//! The Basic verify handle (the spec of the DAV package, section 8.1; plan dav-1a, Task 4): the check of a name and a
//! password that a client of a protocol (`dav`, `mail`) sends with HTTP Basic. The password is an app password of the
//! user, or the account password when the user may use it (no second factor, `requireMfa` off). Each call runs the
//! throttle of class A, then the app passwords (cheap keyed hashes), then exactly one Argon2 hash when no app password
//! matched (ruling 7).
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Mutex, PoisonError},
};

use ferrobase_data::{Op, Row, UserId, Value as DataValue};
use rusqlite::OptionalExtension as _;
use serde_json::json;
use subtle::ConstantTimeEq as _;

use crate::{
    AuthError, AuthResult,
    app_passwords::{BasicProtocol, app_passwords, normal_text},
    events::{EventFields, Source, record_in},
    http::address::stored,
    mfa,
    password::{BUSY_RETRY_SECONDS, MAX_PASSWORD_BYTES, QueueKeys, Verified},
    secrets::MacLabel,
    service::Auth,
    sessions::{SignInLookup, storage},
    throttle::LimitClass,
};

/// The most bytes of a name (ruling 23): a longer name is no sign-in name.
const MAX_NAME_BYTES: usize = 320;

/// One hour in milliseconds: the least time between two `basic_signin` events of one key, and between two writes of
/// `last_used` (rulings 16, 18).
const HOUR_MS: i64 = 60 * 60 * 1000;

/// The most keys of [`BasicEvents`] (ruling 16).
const BASIC_EVENTS_MAX: usize = 10_000;

/// The most entries of the credential cache (ruling 6).
pub const BASIC_CACHE_MAX: usize = 10_000;

/// How long an entry of the credential cache lives, in milliseconds (ruling 6).
pub const BASIC_CACHE_LIFE_MS: i64 = 5 * 60 * 1000;

/// How a Basic sign-in passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicMethod {
    /// An app password: `id` names its collection row (and its secret row).
    AppPassword {
        /// The id of the app password.
        id: String,
    },
    /// The account password.
    Password,
}

/// A user that [`Auth::verify_basic`] accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedUser {
    /// The user.
    pub id: UserId,
    /// The role of the user at the check.
    pub role: String,
    /// How the sign-in passed.
    pub method: BasicMethod,
    /// The protocol of the request.
    pub protocol: BasicProtocol,
}

impl VerifiedUser {
    /// The user of the rules (ruling 15): `User::server(id, role)`, the session kind `server` with no second factor.
    #[must_use]
    pub fn user(&self) -> ferrobase_data::User {
        ferrobase_data::User::server(self.id.clone(), self.role.clone())
    }
}

/// Why [`Auth::verify_basic`] refused. Each credential fault is `Invalid` (spec 8.1 step 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicRefusal {
    /// The name, the password, the user state or the scope: the package answers 401.
    Invalid,
    /// The throttle of class A or the queue of one name or address: the package answers 429 with `Retry-After`.
    Throttled {
        /// The seconds to wait.
        retry_after: u64,
    },
    /// The hash queue is full: the package answers 503 with `Retry-After`.
    Busy {
        /// The seconds to wait.
        retry_after: u64,
    },
    /// A read or a write failed: the package answers 500. The text names no credential.
    Storage(String),
}

/// Why the Basic sign-in of a known user was refused: the `reason` of its event `sign_in.failed` (ruling 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    WrongPassword,
    UserDisabled,
    SecondFactor,
    MfaRequired,
    NoPassword,
    WrongScope,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Reason::WrongPassword => "wrong_password",
            Reason::UserDisabled => "user_disabled",
            Reason::SecondFactor => "second_factor",
            Reason::MfaRequired => "mfa_required",
            Reason::NoPassword => "no_password",
            Reason::WrongScope => "wrong_scope",
        }
    }
}

/// The key of a `basic_signin` event (ruling 16): the user, the app password (`None` for the account password) and the
/// protocol.
type EventKey = (String, Option<String>, BasicProtocol);

/// The time of the last `basic_signin` event of each key, in this service only (ruling 16): at most
/// [`BASIC_EVENTS_MAX`] keys, the oldest goes first. After a restart the first sign-in of a key writes one more event.
#[derive(Debug, Default)]
pub(crate) struct BasicEvents(Mutex<HashMap<EventKey, i64>>);

impl BasicEvents {
    /// True when no event of `key` was noted in the hour before `now`; then `now` is noted for it.
    fn take(&self, key: &EventKey, now: i64) -> bool {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(key).is_some_and(|at| now.saturating_sub(*at) < HOUR_MS) {
            return false;
        }
        if !map.contains_key(key) && map.len() >= BASIC_EVENTS_MAX {
            let oldest = map.iter().min_by_key(|(_, at)| **at).map(|(oldest, _)| oldest.clone());
            if let Some(oldest) = oldest {
                map.remove(&oldest);
            }
        }
        map.insert(key.clone(), now);
        true
    }

    /// Removes the note of `key` at `now`: the write of its event failed, so the next sign-in writes it.
    fn give_back(&self, key: &EventKey, now: i64) {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(key) == Some(&now) {
            map.remove(key);
        }
    }
}

/// A live secret row of an app password: its id, its keyed hash and its scopes.
type SecretRow = (String, Vec<u8>, String);

/// The second-factor state of a known user that step 4 reads.
struct Factors {
    /// The user has a confirmed TOTP.
    enrolled: bool,
    /// The org setting `requireMfa` is on.
    require_mfa: bool,
}

/// The users row of a candidate of a success, read after the check.
struct UserRow {
    disabled: bool,
    role: String,
    /// For an app password: its collection row is there (a delete in the same moment can remove it after the read of
    /// the secret). True for the account password.
    app_row: bool,
    /// For an app password: the `last_used` of its collection row.
    last_used: Option<i64>,
}

/// The refusal of an error of the throttle, the queue or the database.
fn refusal_of(error: AuthError) -> BasicRefusal {
    match error.code {
        "rate_limited" => BasicRefusal::Throttled { retry_after: error.retry_after.unwrap_or(1) },
        "busy" => BasicRefusal::Busy { retry_after: error.retry_after.unwrap_or(BUSY_RETRY_SECONDS) },
        _ => BasicRefusal::Storage(error.message),
    }
}

/// The id and the scopes of the row of `secrets` whose keyed hash is `mac`. Each row is compared in constant time,
/// with no early exit, so the time does not tell which row matched.
fn matched_row(secrets: &[SecretRow], mac: &[u8]) -> Option<(String, String)> {
    let mut matched = None;
    for (id, hash, scopes) in secrets {
        if bool::from(hash.as_slice().ct_eq(mac)) {
            matched = Some((id.clone(), scopes.clone()));
        }
    }
    matched
}

impl Auth {
    /// Spec 8.1, steps 1-7. `peer` is the socket peer of the request (the address key of the throttle).
    ///
    /// The steps: (1, 2) the name rule of R2, the credential read and the class A checks by address and by name; a name
    /// of more than 320 bytes or a password of more than 256 bytes is refused with no hash. (3) A text in the form of an
    /// app password is compared with each live app password of the user; a match passes when the protocol is in its
    /// scopes, else it is refused with no hash. (4) Else one Argon2 hash runs: against the account password when the
    /// user has no confirmed TOTP and `requireMfa` is off, else against the dummy hash. (5) A user that is gone or
    /// disabled is refused after the check. (6) A refusal counts in class A by address and by name, and writes
    /// `sign_in.failed` for a known user (a log line for an unknown name). (7) A success clears the counter of the
    /// name and writes `basic_signin` and `last_used` at most one time in an hour. A Basic sign-in never changes a
    /// stored password.
    ///
    /// # Errors
    ///
    /// A [`BasicRefusal`]: `Invalid` for each credential fault, `Throttled`, `Busy` or `Storage`.
    pub async fn verify_basic(
        &self,
        name: &str,
        password: &str,
        protocol: BasicProtocol,
        peer: IpAddr,
    ) -> Result<VerifiedUser, BasicRefusal> {
        let lookup = self.sign_in_lookup(name, peer).await.map_err(refusal_of)?;
        self.throttle.check(LimitClass::A, &lookup.address_key).map_err(refusal_of)?;
        self.throttle.check(LimitClass::A, &lookup.name_key).map_err(refusal_of)?;
        let source = Source { ip: stored(peer), user_agent: String::new() };
        let (user, phc) = match &lookup.found {
            Some((user, phc)) => (Some(user.clone()), phc.clone()),
            None => (None, None),
        };
        if name.len() > MAX_NAME_BYTES || password.len() > MAX_PASSWORD_BYTES {
            return Err(self.basic_refused(&lookup, user.as_deref(), Reason::WrongPassword, protocol, &source).await);
        }
        let matched = match (&user, normal_text(password)) {
            (Some(user), Some(normal)) => {
                let secrets = self.basic_secrets(user).await.map_err(refusal_of)?;
                let mac = self.master().mac_key(MacLabel::AppPassword).mac(&[normal.as_bytes()]);
                matched_row(&secrets, mac.as_slice())
            }
            _ => None,
        };
        let outcome = match matched {
            Some((id, scopes)) if scopes.split(' ').any(|scope| scope == protocol.as_str()) => Ok(BasicMethod::AppPassword { id }),
            Some(_) => Err(Reason::WrongScope),
            None => {
                // The place in the queue comes first, before the read of the factors, so a full queue answers at once.
                // The read of the secrets comes before it: a call that matches an app password takes no place.
                let keys = QueueKeys { name: Some(lookup.name_hash), address: Some(lookup.address) };
                let ticket = self.hasher.admit(&keys).map_err(refusal_of)?;
                let factors = match &user {
                    Some(user) => Some(self.basic_factors(user).await.map_err(refusal_of)?),
                    None => None,
                };
                // Ruling 7 and fact A7: one hash in each case; the account password only with no second factor.
                let (target, reason) = match &factors {
                    Some(factors) if factors.enrolled => (None, Reason::SecondFactor),
                    Some(factors) if factors.require_mfa => (None, Reason::MfaRequired),
                    Some(_) if phc.is_none() => (None, Reason::NoPassword),
                    _ => (phc.as_deref(), Reason::WrongPassword),
                };
                match self.hasher.verify_with(ticket, password, target).await.map_err(refusal_of)? {
                    Verified::Right { .. } => Ok(BasicMethod::Password),
                    Verified::Wrong => Err(reason),
                }
            }
        };
        let (method, Some(user)) = (outcome, user) else {
            return Err(self.basic_refused(&lookup, None, Reason::WrongPassword, protocol, &source).await);
        };
        let method = match method {
            Ok(method) => method,
            Err(reason) => return Err(self.basic_refused(&lookup, Some(&user), reason, protocol, &source).await),
        };
        let app = match &method {
            BasicMethod::AppPassword { id } => Some(id.clone()),
            BasicMethod::Password => None,
        };
        let row = self.basic_user_row(&user, app.clone()).await.map_err(refusal_of)?;
        let (role, last_used) = match row {
            Some(UserRow { disabled: false, role, app_row: true, last_used }) => (role, last_used),
            // The collection row went after the read of its secret: the delete revokes it (ruling 11).
            Some(UserRow { disabled: false, app_row: false, .. }) => {
                return Err(self.basic_refused(&lookup, Some(&user), Reason::WrongPassword, protocol, &source).await);
            }
            // Gone or disabled, after the check (spec 8.1 step 5).
            Some(UserRow { disabled: true, .. }) | None => {
                return Err(self.basic_refused(&lookup, Some(&user), Reason::UserDisabled, protocol, &source).await);
            }
        };
        // Spec 8.1 step 7: the name counter only; the address counter stays (as R2).
        self.throttle.clear(LimitClass::A, &lookup.name_key);
        self.basic_signed_in(&user, app, last_used, protocol, source).await.map_err(refusal_of)?;
        Ok(VerifiedUser { id: UserId::from(user), role, method, protocol })
    }

    /// Step 6: the class A counts by address and by name, and the event `sign_in.failed` of a known user with the
    /// protocol and the reason (ruling 17), or the log line of an unknown name.
    async fn basic_refused(
        &self,
        lookup: &SignInLookup,
        user: Option<&str>,
        reason: Reason,
        protocol: BasicProtocol,
        source: &Source,
    ) -> BasicRefusal {
        self.throttle.fail(LimitClass::A, &lookup.address_key);
        self.throttle.fail(LimitClass::A, &lookup.name_key);
        match user {
            Some(user) => {
                let detail = json!({"protocol": protocol.as_str(), "reason": reason.as_str()});
                self.failed_first_factor(user, "basic", detail, source.clone()).await;
            }
            None => self.log_unknown_name(&lookup.key_text),
        }
        BasicRefusal::Invalid
    }

    /// Step 3: the live app passwords of `user`, in one read.
    async fn basic_secrets(&self, user: &str) -> AuthResult<Vec<SecretRow>> {
        let user = user.to_string();
        self.blocking(move |auth| {
            auth.db
                .auth_read(move |conn| {
                    conn.prepare(
                        "SELECT id, hash, scopes FROM _api_tokens WHERE user = ?1 AND kind = 'app_password' AND revoked_at IS NULL",
                    )?
                    .query_map([&user], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<SecretRow>>>()
                })
                .map_err(storage)
        })
        .await
    }

    /// Step 4 (fact A7): the second-factor state of `user`, in one read on one connection.
    async fn basic_factors(&self, user: &str) -> AuthResult<Factors> {
        let user = user.to_string();
        self.blocking(move |auth| {
            auth.db
                .auth_read(move |conn| Ok(Factors { enrolled: mfa::enrolled_in(conn, &user)?, require_mfa: mfa::require_mfa_in(conn)? }))
                .map_err(storage)
        })
        .await
    }

    /// Step 5: the users row of `user` after the check, and the `last_used` of the collection row `app`. `None` when
    /// the user is gone.
    async fn basic_user_row(&self, user: &str, app: Option<String>) -> AuthResult<Option<UserRow>> {
        let user = user.to_string();
        self.blocking(move |auth| {
            auth.db
                .auth_read(move |conn| {
                    conn.query_row(
                        "SELECT u.disabled, u.role, ?2 IS NULL OR EXISTS (SELECT 1 FROM app_passwords a WHERE a.id = ?2 AND a.user = u.id), \
                         (SELECT a.last_used FROM app_passwords a WHERE a.id = ?2 AND a.user = u.id) FROM users u WHERE u.id = ?1",
                        rusqlite::params![user, app],
                        |row| Ok(UserRow { disabled: row.get(0)?, role: row.get(1)?, app_row: row.get(2)?, last_used: row.get(3)? }),
                    )
                    .optional()
                })
                .map_err(storage)
        })
        .await
    }

    /// Step 7: the event `basic_signin` (ruling 16) and the `last_used` of the collection row of an app password
    /// (ruling 18), each at most one time in an hour, in one write when both are due. No write when neither is due.
    async fn basic_signed_in(
        &self,
        user: &str,
        app: Option<String>,
        last_used: Option<i64>,
        protocol: BasicProtocol,
        source: Source,
    ) -> AuthResult<()> {
        let now = self.timer.now_ms();
        let key: EventKey = (user.to_string(), app.clone(), protocol);
        let event_due = self.basic_events.take(&key, now);
        let mut ops = Vec::new();
        if let Some(id) = &app
            && last_used.is_none_or(|at| now.saturating_sub(at) >= HOUR_MS)
        {
            let set: Row = [("last_used".to_string(), DataValue::Int(now))].into_iter().collect();
            // A record update with full authority, so the user's clients see it.
            ops.push(Op::Update { collection: app_passwords()?, id: id.clone().into(), set });
        }
        if !event_due && ops.is_empty() {
            return Ok(());
        }
        let user = user.to_string();
        let written = self
            .blocking(move |auth| {
                auth.db
                    .system_write(ops, move |tx| {
                        if event_due {
                            let method = if app.is_some() { "app_password" } else { "password" };
                            let fields = EventFields {
                                at: now,
                                user: Some(&user),
                                actor: None,
                                session: None,
                                api_token: None,
                                source: &source,
                                detail: json!({"method": method, "protocol": protocol.as_str(), "appPassword": app}),
                            };
                            record_in(tx, "basic_signin", fields)?;
                        }
                        Ok(())
                    })
                    .map(|_| ())
                    .map_err(storage)
            })
            .await;
        if written.is_err() && event_due {
            self.basic_events.give_back(&key, now);
        }
        written
    }
}
