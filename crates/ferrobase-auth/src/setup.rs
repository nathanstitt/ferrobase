//! First-run setup (spec 16.2, D20). While no user has `superuser` true, each start makes a new setup token,
//! `fb_setup_` and 16 random bytes. The server keeps only its SHA-256, in memory; the binary writes the token (or the link
//! of `auth.urls.setup`) to stderr directly, never through the logger; `ferrobase test-server` puts the bare token in its
//! ready line on stdout and in its reset answer in place of that line. R21 with the token makes the first superuser,
//! with the role `auth.firstRole`, and signs it in (through the pending step of spec 19.1). Its write checks "no superuser exists" in its transaction, so two
//! requests cannot both pass. 5 wrong tokens from one client address lock R21 for that address for 10 minutes (class
//! S); another address is not locked, so a stranger cannot keep the first setup closed. After the first superuser, R21
//! is `not_found`.
use std::sync::{Mutex, PoisonError};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{Op, Row, SeatKind, UserId, Value as DataValue};
use rusqlite::{Connection, Transaction, params};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    account::check_name,
    app_link::{AppPage, open_url},
    events::{EventFields, Source, record_in},
    http::address::limit_key,
    manage::Refusal,
    names,
    ops::{map_guard, seat_cause, users},
    password::UserNames,
    random,
    service::{Actor, Auth, Request, SignedIn},
    sessions::{source_of, storage},
    settings::AuthSettings,
    throttle::{LimitClass, ThrottleKey},
};

/// The prefix of a setup token (spec 7).
pub const SETUP_PREFIX: &str = "fb_setup_";

/// The text before the token on the line of stderr.
pub const SETUP_LINE_PREFIX: &str = "setup: no superuser exists; make the first one with R21 (POST /api/auth/setup) and this token: ";

/// The body of R21.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupArgs {
    /// The id of the first user, a ULID.
    pub id: String,
    /// The email.
    pub email: String,
    /// The shown name.
    pub name: String,
    /// The password.
    pub password: String,
    /// The username.
    #[serde(default)]
    pub username: Option<String>,
}

impl std::fmt::Debug for SetupArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupArgs").field("id", &self.id).field("email", &self.email).finish_non_exhaustive()
    }
}

impl Drop for SetupArgs {
    fn drop(&mut self) {
        drop(Zeroizing::new(std::mem::take(&mut self.password)));
    }
}

/// The setup token of this start: its hash, and the line for stderr (or the bare token for `ferrobase test-server`) until
/// the binary takes one of them.
#[derive(Default)]
pub(crate) struct SetupSlot(Mutex<Option<SetupToken>>);

struct SetupToken {
    hash: [u8; 32],
    shown: Option<Shown>,
}

/// What the binary takes one time: the line, or the bare token. The take of one drops both.
struct Shown {
    line: Zeroizing<String>,
    token: Zeroizing<String>,
}

/// True when no user has `superuser` true.
fn no_superuser(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row("SELECT NOT EXISTS (SELECT 1 FROM users WHERE superuser = 1)", [], |row| row.get(0))
}

fn not_found() -> AuthError {
    AuthError::new("not_found", 404, "setup is done: a superuser exists")
}

impl SetupSlot {
    /// A new setup token when `required`, with its line: the page of the hand-off to the app when `auth.app.*` is set,
    /// else the link of `auth.urls.setup`, else the bare token.
    pub(crate) fn new(required: bool, settings: &AuthSettings) -> AuthResult<SetupSlot> {
        if !required {
            return Ok(SetupSlot::default());
        }
        let mut token = Zeroizing::new(String::from(SETUP_PREFIX));
        token.push_str(&BASE64URL_NOPAD.encode(Zeroizing::new(random::bytes::<16>()?).as_slice()));
        let shown = match (&settings.app, &settings.urls.setup) {
            (Some(_), _) => Zeroizing::new(open_url(&settings.public_origin(), AppPage::Setup, &token)),
            (None, Some(template)) => Zeroizing::new(template.fill(&token)),
            (None, None) => token.clone(),
        };
        let line = Zeroizing::new(format!("{SETUP_LINE_PREFIX}{}", shown.as_str()));
        let hash = random::sha256(&token);
        Ok(SetupSlot(Mutex::new(Some(SetupToken { hash, shown: Some(Shown { line, token }) }))))
    }

    fn take_shown(&self) -> Option<Shown> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).as_mut().and_then(|token| token.shown.take())
    }

    /// True when `token` is the setup token of this start (a constant-time compare of the hashes).
    fn matches(&self, token: &str) -> bool {
        let given = random::sha256(token);
        self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|held| bool::from(held.hash.ct_eq(&given)))
    }

    /// Removes the setup token: no token matches from then on, and no line is printed.
    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Auth {
    /// True while no user has `superuser` true (R1 `setupRequired`).
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn setup_required(&self) -> AuthResult<bool> {
        self.db.auth_read(no_superuser).map_err(storage)
    }

    /// The line of the setup token of this start, for stderr: once, and `None` when no setup token exists (a superuser
    /// exists) or the line was taken. The binary writes it with `eprintln!`, never through `tracing`.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn setup_token_line(&self) -> AuthResult<Option<String>> {
        Ok(self.setup.take_shown().map(|shown| shown.line.to_string()))
    }

    /// The bare setup token of this start, in the place of [`Auth::setup_token_line`]: once, and `None` when no setup token
    /// exists or the line or the token was taken. Only `ferrobase test-server` takes it, for its ready line on stdout and its
    /// reset answer (plan test-e2e, ruling 5); the token is the bare token also when `auth.urls.setup` is set.
    #[must_use]
    pub fn take_setup_token(&self) -> Option<String> {
        self.setup.take_shown().map(|shown| shown.token.to_string())
    }

    /// R21: the first superuser, with the setup token (spec 16.2), signed in; or, with `requireMfa` on, a pending step
    /// `mfa_enrol` (spec 19.1).
    ///
    /// # Errors
    ///
    /// `not_found` after the first superuser; `insecure_transport`; `rate_limited` while R21 is locked (class S);
    /// `invalid_token` (400); `invalid_request`, `invalid_email`, `invalid_username`, `weak_password`, `busy`,
    /// `conflict`, `seat_refused` and `seat_check_failed` (the app's seat check, kind `setup`), `storage`.
    pub async fn setup(&self, token: &str, args: SetupArgs, request: &Request<'_>) -> AuthResult<SignedIn> {
        if !self.blocking(Auth::setup_required).await? {
            return Err(not_found());
        }
        // Before the superuser is written: a browser that cannot keep the cookie gets no session, so it makes no user.
        self.secure_transport(request)?;
        // The lock is for one client address (/32, or /64 for IPv6), checked before the compare so that a locked address
        // tests no token, also the right one.
        let key = ThrottleKey::Address(limit_key(request.ip));
        self.throttle.check(LimitClass::S, &key)?;
        if !self.setup.matches(token) {
            // One event for each lock start, also when two wrong tokens of the address come at once.
            if self.throttle.fail_locks(LimitClass::S, &key) {
                let source = source_of(request);
                self.blocking(move |auth| auth.note_setup_locked(&source)).await?;
            }
            return Err(AuthError::new("invalid_token", 400, "the setup token is wrong"));
        }
        if !ferrobase_data::is_ulid(&args.id) {
            return Err(AuthError::new("invalid_request", 400, "id must be a ULID"));
        }
        let email = names::email(&args.email)?;
        let username = args.username.as_deref().map(names::username).transpose()?;
        check_name(&args.name)?;
        let names = UserNames { email: Some(&email), username: username.as_deref(), name: &args.name };
        self.hasher.check_rules(&args.password, &names)?;
        let phc = self.hasher.hash(&args.password).await?;
        let row: Row = [
            ("id".to_string(), DataValue::Text(args.id.clone())),
            ("name".to_string(), DataValue::Text(args.name.clone())),
            ("email".to_string(), DataValue::Text(email.clone())),
            ("username".to_string(), username.clone().map_or(DataValue::Null, DataValue::Text)),
            ("role".to_string(), DataValue::Text(self.settings.first_role.clone())),
            ("superuser".to_string(), DataValue::Bool(true)),
            ("disabled".to_string(), DataValue::Bool(false)),
        ]
        .into_iter()
        .collect();
        let (id, source) = (args.id.clone(), source_of(request));
        self.blocking(move |auth| {
            auth.setup_write_step();
            let now = auth.timer.now_ms();
            let refusal = Refusal::default();
            let kept = refusal.clone();
            // Inside the transaction and before the op: a second request that passed the checks above finds the first
            // superuser and gets `not_found`, before the app's seat check of the op can refuse it.
            let first = move |tx: &Transaction<'_>| {
                let exists: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM users WHERE superuser = 1)", [], |r| r.get(0))?;
                if exists { Err(kept.refuse(not_found())) } else { Ok(()) }
            };
            // No user exists yet: the system is the actor.
            let (cause, ops) = (seat_cause(&Actor::System, SeatKind::Setup), vec![Op::Insert { collection: users()?, row }]);
            auth.db
                .system_write_seated(cause, first, ops, move |tx| {
                    insert_credentials(tx, &id, &email, username.as_deref(), &phc, now)?;
                    let fields = EventFields {
                        at: now,
                        user: Some(&id),
                        actor: None,
                        session: None,
                        api_token: None,
                        source: &source,
                        detail: json!({"path": "route"}),
                    };
                    record_in(tx, "setup.completed", fields)
                })
                .map_err(|error| refusal.or(error, map_guard))?;
            Ok(())
        })
        .await?;
        self.setup.clear();
        // The password of the setup is a first factor: with `requireMfa` on, the session waits for an enrolment, as each
        // first factor does (spec 19.1; review 25, item 3).
        let (user, ip, user_agent, browser) = (UserId::from(args.id.clone()), request.ip, request.user_agent.to_string(), request.browser);
        self.blocking(move |auth| {
            let request = Request { ip, user_agent: &user_agent, browser };
            crate::mfa::after_first_factor(auth, &user, "setup", &request)
        })
        .await
    }

    /// The event `setup.locked`: the 5th wrong setup token of one client address started the lock of class S for that
    /// address. Its source holds the stored form of the address.
    fn note_setup_locked(&self, source: &Source) -> AuthResult<()> {
        let (now, source) = (self.timer.now_ms(), source.clone());
        self.db
            .system_write(Vec::new(), move |tx| {
                let fields =
                    EventFields { at: now, user: None, actor: None, session: None, api_token: None, source: &source, detail: json!({}) };
                record_in(tx, "setup.locked", fields)
            })
            .map_err(storage)?;
        Ok(())
    }
}

fn insert_credentials(
    tx: &Transaction<'_>,
    id: &str,
    email: &str,
    username: Option<&str>,
    phc: &str,
    now: i64,
) -> Result<(), ferrobase_data::WriteError> {
    tx.execute(
        "INSERT INTO _credentials (user, email, username, password, password_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, email, username, phc, now],
    )?;
    Ok(())
}
