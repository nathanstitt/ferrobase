//! [`Auth`]: the one value of the auth service. [`Auth::open`] is its one constructor (decision P9): it checks the
//! master key against the database, loads the signing keys, makes the password hasher and the throttle, and fills the
//! ended-session set from `_sessions` (spec 9.4) before the server listens.
use std::{
    collections::HashMap,
    fmt,
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError, Weak},
};

use ferrobase_data::{Clock, Database, UserId};
use ferrobase_sync::{
    auth::{SessionKind, Sockets},
    time::Timer,
};
use serde::Serialize;

use crate::{
    AuthError, AuthResult,
    keys::SigningKeys,
    mail::Mailer,
    password::Hasher,
    secrets::MasterKey,
    settings::{AuthSettings, SignInWith},
    throttle::Throttle,
};

/// What [`Auth::open`] takes.
pub struct AuthParts {
    /// The database, after `schema::install`.
    pub db: Arc<Database>,
    /// The data directory (the capture file of mail is there).
    pub data: PathBuf,
    /// The start-time settings.
    pub settings: AuthSettings,
    /// The master key.
    pub master: MasterKey,
    /// The clock and the waits.
    pub timer: Arc<dyn Timer>,
    /// Where mail goes.
    pub mailer: Arc<dyn Mailer>,
    /// How an end reaches the sockets.
    pub sockets: Arc<dyn Sockets>,
}

/// Who does an operation (decision P5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// A signed-in user.
    User {
        /// The user.
        id: UserId,
        /// The session of the request.
        session: String,
        /// True for a superuser.
        superuser: bool,
        /// The role.
        role: String,
    },
    /// The CLI, through the control socket or with no server.
    Cli {
        /// The uid of the caller.
        uid: u32,
    },
    /// The server itself (a limit, a trim, a user change of another path).
    System,
}

/// What a route keeps of the client of a request.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The client address.
    pub ip: IpAddr,
    /// The user agent, at most 256 characters.
    pub user_agent: &'a str,
    /// True when the request has an `Origin` (a browser): the refresh token goes in the cookie.
    pub browser: bool,
}

/// The user in a session answer (spec 12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserView {
    /// The id.
    pub id: String,
    /// The shown name.
    pub name: String,
    /// The email.
    pub email: Option<String>,
    /// The username.
    pub username: Option<String>,
    /// The role.
    pub role: String,
    /// True for a superuser.
    pub superuser: bool,
    /// True when the email was verified.
    pub email_verified: bool,
}

/// The session in a session answer (spec 12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    /// The session id.
    pub id: String,
    /// `user` or `impersonation`.
    pub kind: &'static str,
    /// True when the session used a second factor.
    pub mfa: bool,
    /// The time of the last proof of identity, in milliseconds.
    pub proved_at: i64,
}

/// A session answer (spec 12): the access token, and the refresh token for the route to put in the body or the cookie.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAnswer {
    /// The access token.
    pub access_token: String,
    /// When the access token stops working, in milliseconds.
    pub expires_at: i64,
    /// The refresh token: `None` when the answer makes no new one (a cookie refresh in the grace time).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// The user.
    pub user: UserView,
    /// The session.
    pub session: SessionView,
}

impl fmt::Debug for SessionAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionAnswer").field("user", &self.user).field("session", &self.session).finish_non_exhaustive()
    }
}

/// The purpose of a pending step (spec 19.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingPurpose {
    /// The user enters a code.
    MfaVerify,
    /// The user enrols a second factor.
    MfaEnrol,
}

/// A pending step (spec 19.1).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAnswer {
    /// The pending token.
    pub token: String,
    /// What the step is for.
    pub purpose: PendingPurpose,
    /// When the step ends, in milliseconds.
    pub expires_at: i64,
}

impl fmt::Debug for PendingAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAnswer").field("purpose", &self.purpose).field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

/// The result of a first factor: a session, or a pending step when a second factor is necessary (Task 25).
#[derive(Debug, Clone)]
pub enum SignedIn {
    /// A session.
    Session(SessionAnswer),
    /// A pending step.
    Pending(PendingAnswer),
}

/// The caller of a bearer route: the claims of its access token. No database row was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The user.
    pub user: UserId,
    /// The session.
    pub session: String,
    /// The kind of the session.
    pub kind: SessionKind,
}

/// A provider in R1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderView {
    /// The provider id.
    pub id: String,
    /// `oidc` or `github`.
    pub kind: String,
    /// The shown name.
    pub name: String,
}

/// The answer of R1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    /// `email` or `username`.
    pub sign_in_with: &'static str,
    /// True when OTP sign-in is on.
    pub otp: bool,
    /// The fewest characters of a password.
    pub password_min_length: u32,
    /// The enabled providers (from Task 32).
    pub providers: Vec<ProviderView>,
    /// True while no superuser exists.
    pub setup_required: bool,
}

/// The ended-session set (spec 9.4, D12): each ended session id, until no access token of the session can be valid.
#[derive(Default)]
pub(crate) struct EndedSet {
    /// The session id and the time after which it can be forgotten, in milliseconds.
    ids: Mutex<HashMap<String, i64>>,
}

impl EndedSet {
    pub(crate) fn add(&self, ids: impl IntoIterator<Item = (String, i64)>, now: i64) {
        let mut map = self.ids.lock().unwrap_or_else(PoisonError::into_inner);
        // Forget the ids whose access tokens all expired. A clock that went back keeps them longer, never shorter.
        map.retain(|_, until| *until > now);
        for (id, until) in ids {
            let entry = map.entry(id).or_insert(until);
            *entry = (*entry).max(until);
        }
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner).contains_key(id)
    }
}

/// The auth service.
pub struct Auth {
    pub(crate) this: Weak<Auth>,
    pub(crate) db: Arc<Database>,
    pub(crate) settings: Arc<AuthSettings>,
    pub(crate) master: MasterKey,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) mailer: Arc<dyn Mailer>,
    pub(crate) sockets: Arc<dyn Sockets>,
    pub(crate) keys: SigningKeys,
    pub(crate) hasher: Hasher,
    pub(crate) throttle: Arc<Throttle>,
    pub(crate) ended: EndedSet,
    /// The `iss` of the access tokens: the origin of the public URL.
    pub(crate) issuer: String,
    /// The `aud` of the access tokens: the database id as decimal text.
    pub(crate) audience: String,
    data: PathBuf,
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth").field("issuer", &self.issuer).field("audience", &self.audience).finish_non_exhaustive()
    }
}

impl Auth {
    /// The auth service of `parts`. Call it after `schema::install`, before the server listens.
    ///
    /// # Errors
    ///
    /// `storage` when the master key does not fit the database, a signing key cannot be loaded or made, the hasher
    /// cannot be made, or the database cannot be read.
    pub fn open(parts: AuthParts) -> AuthResult<Arc<Auth>> {
        let AuthParts { db, data, settings, master, timer, mailer, sockets } = parts;
        master.check(&db)?;
        let clock: Arc<dyn Clock> = timer.clone();
        let keys = SigningKeys::load(&db, &master, clock)?;
        let hasher = Hasher::new(&settings)?;
        let throttle = Arc::new(Throttle::new(&settings, timer.clone()));
        let audience =
            db.database_id().map_err(|error| AuthError::storage(format!("the database id cannot be read: {error}")))?.to_string();
        let issuer = settings.public_origin();
        let auth = Arc::new_cyclic(|this| Auth {
            this: this.clone(),
            db,
            settings: Arc::new(settings),
            master,
            timer,
            mailer,
            sockets,
            keys,
            hasher,
            throttle,
            ended: EndedSet::default(),
            issuer,
            audience,
            data,
        });
        auth.fill_ended_set()?;
        Ok(auth)
    }

    /// This value as an `Arc`, for work on a blocking thread.
    pub(crate) fn arc(&self) -> AuthResult<Arc<Auth>> {
        self.this.upgrade().ok_or_else(|| AuthError::storage("the auth service has stopped"))
    }

    /// Runs `work` on a blocking thread: the database calls wait for the writer or a reader.
    pub(crate) async fn blocking<T: Send + 'static>(&self, work: impl FnOnce(&Auth) -> AuthResult<T> + Send + 'static) -> AuthResult<T> {
        let auth = self.arc()?;
        tokio::task::spawn_blocking(move || work(&auth))
            .await
            .map_err(|error| AuthError::storage(format!("an auth task did not end: {error}")))?
    }

    /// The start-time settings.
    #[must_use]
    pub fn settings(&self) -> &Arc<AuthSettings> {
        &self.settings
    }

    /// The counters of spec 14.2; the HTTP layer shares them.
    #[must_use]
    pub fn throttle(&self) -> &Arc<Throttle> {
        &self.throttle
    }

    /// The clock and the waits.
    #[must_use]
    pub fn timer(&self) -> &Arc<dyn Timer> {
        &self.timer
    }

    /// The signing keys.
    #[must_use]
    pub fn keys(&self) -> &SigningKeys {
        &self.keys
    }

    /// The password hasher.
    #[must_use]
    pub fn hasher(&self) -> &Hasher {
        &self.hasher
    }

    /// The database.
    #[must_use]
    pub fn database(&self) -> &Arc<Database> {
        &self.db
    }

    /// The master key.
    #[must_use]
    pub fn master(&self) -> &MasterKey {
        &self.master
    }

    /// The mailer.
    #[must_use]
    pub fn mailer(&self) -> &Arc<dyn Mailer> {
        &self.mailer
    }

    /// The data directory.
    #[must_use]
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data
    }

    /// The life of an access token, in milliseconds.
    pub(crate) fn access_ms(&self) -> i64 {
        i64::from(self.settings.access_token_seconds) * 1000
    }

    /// The longest life of a token that this server gives, in seconds: that of a session's access token, or that of an
    /// impersonation token (spec 7). A token whose `exp - iat` is longer is refused (review 9, item 5).
    pub(crate) fn longest_life_s(&self) -> i64 {
        i64::from(self.settings.access_token_seconds).max(i64::from(self.settings.impersonation_minutes) * 60)
    }

    /// True when the refresh cookie may exist (spec 4, D2): the public URL is `https`, or its host is local.
    #[must_use]
    pub fn cookie_allowed(&self) -> bool {
        let url = &self.settings.public_url;
        url.scheme() == "https" || matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    }

    /// R1: the config of a sign-in page.
    ///
    /// # Errors
    ///
    /// `storage` when the database cannot be read.
    pub fn config(&self) -> AuthResult<ConfigView> {
        let superusers: i64 = self
            .db
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM users WHERE superuser = 1", [], |row| row.get(0)))
            .map_err(|error| AuthError::storage(format!("the users cannot be read: {error}")))?;
        Ok(ConfigView {
            sign_in_with: match self.settings.sign_in_with {
                SignInWith::Email => "email",
                SignInWith::Username => "username",
            },
            otp: self.settings.otp_enabled,
            password_min_length: self.settings.password_min_length,
            providers: Vec::new(),
            setup_required: superusers == 0,
        })
    }

    /// Fills the ended-session set from `_sessions` (spec 9.4): each session that ended less than an access lifetime
    /// ago, and each ended impersonation session whose `expires_at` is still ahead.
    fn fill_ended_set(&self) -> AuthResult<()> {
        let now = self.timer.now_ms();
        let access = self.access_ms();
        let since = now.saturating_sub(access);
        let rows: Vec<(String, i64, String, i64)> = self
            .db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT id, ended_at, kind, expires_at FROM _sessions WHERE ended_at >= ?1 \
                     UNION SELECT id, ended_at, kind, expires_at FROM _sessions \
                     WHERE ended_at IS NOT NULL AND kind = 'impersonation' AND expires_at > ?2",
                )?
                .query_map([since, now], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|error| AuthError::storage(format!("the ended sessions cannot be read: {error}")))?;
        let count = rows.len();
        self.ended.add(rows.into_iter().map(|(id, ended_at, kind, expires_at)| (id, self.forget_after(ended_at, &kind, expires_at))), now);
        tracing::info!(count, "ended sessions loaded");
        Ok(())
    }

    /// When an ended session can leave the ended-session set: an access lifetime after its end, or its `expires_at`
    /// for an impersonation session.
    pub(crate) fn forget_after(&self, ended_at: i64, kind: &str, expires_at: i64) -> i64 {
        let after = ended_at.saturating_add(self.access_ms());
        if kind == SessionKind::Impersonation.as_str() { after.max(expires_at) } else { after }
    }
}
