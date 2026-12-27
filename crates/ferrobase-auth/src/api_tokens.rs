//! API tokens (spec 22, D27; plan Task 28): a long-lived secret of a user, with scopes, for a script. The text is
//! `<prefix>_<id>_<secret>`: the prefix is the app setting `auth.apiTokenPrefix`, the id has 12 characters of
//! `[a-z0-9]` and is public, and the secret is 32 random bytes in base64url (43 characters). Only the SHA-256 of the
//! text is stored. Each use reads the row, so a revoke, an expiry and a disable are immediate. The routes are R29 to
//! R32; R5 with `apiTokens` also revokes them.
use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{UserId, WriteError};
use ferrobase_sync::auth::{AuthRefusal, Binding, Identity, Scopes, SessionKind, UserTag, session_user};
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    events::{EventFields, Source, record_in},
    random,
    service::{Actor, Auth, Caller},
    sessions::storage,
};

/// The length of a token id.
pub const ID_LENGTH: usize = 12;

/// The length of the secret of a token: 32 bytes in base64url.
pub const SECRET_LENGTH: usize = 43;

/// The most characters of the name of a token.
pub const NAME_CHARS: usize = 100;

/// The most days of a token's life in R30.
pub const MAX_DAYS: u32 = 3650;

/// The most days of the life of a token that the operator makes (`ferrobase auth api-token create`, remote-cli ruling
/// 18): a session ends after 180 days at most, and the operator's token gives no longer access. There is no "never".
pub const CLI_MAX_DAYS: u32 = 180;

/// The time between two writes of `last_used_at` of one token: one hour (spec 22).
const LAST_USED_MS: i64 = 60 * 60 * 1000;

/// One day in milliseconds.
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The id and the whole text of an API token, when `text` has its form: `prefix`, `_`, 12 characters of `[a-z0-9]`,
/// `_`, 43 characters of base64url. A text of another form or with another prefix is not an API token (spec 22).
#[must_use]
pub fn parse<'a>(prefix: &str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let rest = text.strip_prefix(prefix)?.strip_prefix('_')?;
    if rest.len() != ID_LENGTH + 1 + SECRET_LENGTH || !rest.is_char_boundary(ID_LENGTH) {
        return None;
    }
    let (id, secret) = rest.split_at(ID_LENGTH);
    let secret = secret.strip_prefix('_')?;
    let id_fits = id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let secret_fits = secret.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    (id_fits && secret_fits).then_some((id, text))
}

/// True when `id` has the form of a token id.
#[must_use]
pub fn is_token_id(id: &str) -> bool {
    id.len() == ID_LENGTH && id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// The scopes of the stored text (names with a space between).
#[must_use]
pub fn scopes_of(text: &str) -> Scopes {
    let mut scopes = Scopes::default();
    for name in text.split(' ') {
        match name {
            "read" => scopes.read = true,
            "write" => scopes.write = true,
            "admin" => scopes.admin = true,
            _ => {}
        }
    }
    scopes
}

/// The body of R30. `expires_in_days` is `None` when the field is missing (the default life), `Some(None)` for an
/// explicit `null` ("never").
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct NewApiToken {
    /// The name, 1 to 100 characters.
    pub name: String,
    /// The scopes: one or more of `read`, `write`, `admin`, each one time.
    pub scopes: Vec<String>,
    /// The life in days, 1 to 3650; `null` is "never".
    #[serde(default, deserialize_with = "present")]
    pub expires_in_days: Option<Option<u32>>,
}

/// A new token that the operator makes for a user (`ferrobase auth api-token create`, the op `api_token.create`).
#[derive(Debug, Clone)]
pub struct CliNewToken {
    /// The name, 1 to 100 characters.
    pub name: String,
    /// The scopes: one or more of `read`, `write`, `admin`, each one time.
    pub scopes: Vec<String>,
    /// The life in days, 1 to [`CLI_MAX_DAYS`]. It is required: there is no "never".
    pub expires_in_days: u32,
}

/// A field that is present: `Some` of its value, also of `null`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<u32>>, D::Error> {
    Option::<u32>::deserialize(deserializer).map(Some)
}

/// The answer of R30. `token` is shown this one time.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedApiToken {
    /// The whole text of the token.
    pub token: String,
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// The scopes, in the order `read`, `write`, `admin`.
    pub scopes: Vec<&'static str>,
    /// The end, in milliseconds; `None` for "never".
    pub expires_at: Option<i64>,
}

impl std::fmt::Debug for CreatedApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedApiToken").field("id", &self.id).field("name", &self.name).finish_non_exhaustive()
    }
}

/// One live token in R29. It never holds the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiTokenView {
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// The scopes.
    pub scopes: Vec<&'static str>,
    /// When it was made, in milliseconds.
    pub created_at: i64,
    /// The end, in milliseconds; `None` for "never".
    pub expires_at: Option<i64>,
    /// The last use, written at most one time in an hour.
    pub last_used_at: Option<i64>,
}

/// The answer of R55: the API token of the request and its user. It never holds the token text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenCurrent {
    /// The user of the token.
    pub user: TokenUser,
    /// The token.
    pub token: TokenInfo,
}

/// The user of [`TokenCurrent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUser {
    /// The user id.
    pub id: String,
    /// The email; `None` for a user with no email.
    pub email: Option<String>,
}

/// The token of [`TokenCurrent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenInfo {
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// The kind of the row: `personal`.
    pub kind: String,
    /// The scopes, in the order `read`, `write`, `admin`.
    pub scopes: Vec<&'static str>,
    /// When it was made, in milliseconds.
    pub created_at: i64,
    /// The end, in milliseconds; `None` for "never".
    pub expires_at: Option<i64>,
}

/// Which tokens of a user a revoke ends.
#[derive(Debug, Clone, Copy)]
pub enum WhichToken<'a> {
    /// The token with this id.
    One(&'a str),
    /// Each token of the user.
    All,
}

/// What a check of a token text found: the identity, and whether its user is a superuser now (the scope `admin`
/// works only then).
#[derive(Debug, Clone)]
pub(crate) struct FoundToken {
    pub(crate) identity: Identity,
    pub(crate) superuser: bool,
}

fn invalid_scope(message: &str) -> AuthError {
    AuthError::new("invalid_scope", 422, message.to_string())
}

fn invalid_request(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// The token of the request ended (revoked or expired) after its check: R55 and R56 answer as the check would.
fn token_ended() -> AuthError {
    AuthError::new("invalid_token", 401, "the API token is not valid")
}

/// A new token id: 12 characters of `[a-z0-9]`, each from a random byte by rejection (a byte at or above 252 is drawn
/// again), so each character has the same chance.
pub(crate) fn new_id() -> AuthResult<String> {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut id = String::with_capacity(ID_LENGTH);
    while id.len() < ID_LENGTH {
        for byte in random::bytes::<16>()? {
            if byte < 252 && id.len() < ID_LENGTH {
                id.push(char::from(ALPHABET[usize::from(byte % 36)]));
            }
        }
    }
    Ok(id)
}

/// The scopes of R30, checked: one or more known names, each one time. Returns the stored text.
fn checked_scopes(names: &[String]) -> AuthResult<Scopes> {
    if names.is_empty() {
        return Err(invalid_scope("a token needs one or more scopes: read, write, admin"));
    }
    let mut scopes = Scopes::default();
    for name in names {
        let slot = match name.as_str() {
            "read" => &mut scopes.read,
            "write" => &mut scopes.write,
            "admin" => &mut scopes.admin,
            _ => return Err(invalid_scope("a scope is read, write or admin")),
        };
        if *slot {
            return Err(invalid_scope("each scope is given one time"));
        }
        *slot = true;
    }
    Ok(scopes)
}

/// `not_allowed` (403) for each actor but `cli` (remote-cli ruling 18): the operator ops of API tokens act on any user,
/// so only an operator with access to the data directory or its socket may run them.
pub(crate) fn cli_only(actor: &Actor) -> AuthResult<()> {
    match actor {
        Actor::Cli { .. } => Ok(()),
        Actor::User { .. } | Actor::System | Actor::Package { .. } => {
            Err(AuthError::new("not_allowed", 403, "only the operator (ferrobase auth) can do this"))
        }
    }
}

/// The name of a new token, trimmed and checked: 1 to [`NAME_CHARS`] characters and no control characters.
fn checked_name(name: &str) -> AuthResult<String> {
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > NAME_CHARS || name.chars().any(char::is_control) {
        return Err(invalid_request(format!("the name has 1 to {NAME_CHARS} characters and no control characters")));
    }
    Ok(name)
}

/// What the write of a new token found.
enum Created {
    Done,
    NoUser,
    NotSuperuser,
    TooMany,
}

impl Auth {
    /// R30 (spec 22): a new token of the caller's user, with the event `api_token.created`. The route checks step-up.
    /// Only a superuser makes a token with `admin`; a user has at most `auth.apiTokens.maxPerUser` live tokens. The
    /// text is shown in the answer only.
    ///
    /// # Errors
    ///
    /// `not_allowed` (not a session of a user), `not_found` (the user of the caller is gone), `invalid_request`,
    /// `invalid_scope`, `too_many_tokens`, `storage`.
    pub fn api_token_create(&self, caller: &Caller, args: NewApiToken) -> AuthResult<CreatedApiToken> {
        if caller.kind != SessionKind::User {
            return Err(AuthError::new("not_allowed", 403, "only a signed-in session makes an API token"));
        }
        let name = checked_name(&args.name)?;
        let scopes = checked_scopes(&args.scopes)?;
        let now = self.timer.now_ms();
        let days = match args.expires_in_days {
            None => Some(self.settings.api_tokens_default_days),
            Some(days) => days,
        };
        let expires_at = match days {
            Some(days) if (1..=MAX_DAYS).contains(&days) => Some(now.saturating_add(i64::from(days) * DAY_MS)),
            Some(_) => return Err(invalid_request(format!("expiresInDays is 1 to {MAX_DAYS}, or null for never"))),
            None => None,
        };
        // The event names the caller as the actor; only its id is written.
        let actor = Actor::User {
            id: caller.user.clone(),
            session: caller.session.clone(),
            superuser: false,
            role: String::new(),
            api_token: false,
        };
        self.create_row(&caller.user, &actor, Some(&caller.session), name, scopes, (now, expires_at))
    }

    /// The operator path of a new token (`ferrobase auth api-token create`, remote-cli ruling 18): a token of `user` that
    /// the actor `cli` makes, with the event `api_token.created` of that actor and no session. The life is required and
    /// is 1 to [`CLI_MAX_DAYS`] days. The checks of R30 hold: `admin` only for a superuser user, and the limit of live
    /// tokens. The text is shown in the answer only.
    ///
    /// # Errors
    ///
    /// `not_allowed` (an actor that is not `cli`), `not_found` (no such user), `invalid_request`, `invalid_scope`,
    /// `too_many_tokens`, `storage`.
    pub fn api_token_create_by(&self, actor: &Actor, user: &UserId, args: CliNewToken) -> AuthResult<CreatedApiToken> {
        cli_only(actor)?;
        let name = checked_name(&args.name)?;
        let scopes = checked_scopes(&args.scopes)?;
        if !(1..=CLI_MAX_DAYS).contains(&args.expires_in_days) {
            return Err(invalid_request(format!("expiresInDays is 1 to {CLI_MAX_DAYS}")));
        }
        let now = self.timer.now_ms();
        let expires_at = Some(now.saturating_add(i64::from(args.expires_in_days) * DAY_MS));
        self.create_row(user, actor, None, name, scopes, (now, expires_at))
    }

    /// The write of a new token of `user` (R30 and the operator path): the superuser check of `admin`, the limit of live
    /// tokens, the row and the event `api_token.created` of `actor` (with `session` when the actor has one), in one
    /// write. `times` is the time of the start and the end (`None` for "never").
    fn create_row(
        &self,
        user: &UserId,
        actor: &Actor,
        session: Option<&str>,
        name: String,
        scopes: Scopes,
        times: (i64, Option<i64>),
    ) -> AuthResult<CreatedApiToken> {
        let (now, expires_at) = times;
        let id = new_id()?;
        let secret = Zeroizing::new(random::bytes::<32>()?);
        let token = Zeroizing::new(format!("{}_{id}_{}", self.settings.api_token_prefix, BASE64URL_NOPAD.encode(secret.as_slice())));
        let hash = random::sha256(&token);
        let names = scopes.names();
        let stored = names.join(" ");
        let max = i64::from(self.settings.api_tokens_max_per_user);
        let (user, session, actor) = (user.to_string(), session.map(str::to_string), actor.clone());
        let (row_id, row_name) = (id.clone(), name.clone());
        let (_, created) = self
            .db
            .system_write(Vec::new(), move |tx| -> Result<Created, WriteError> {
                let superuser: Option<bool> =
                    tx.query_row("SELECT superuser FROM users WHERE id = ?1", [&user], |row| row.get(0)).optional()?;
                let Some(superuser) = superuser else { return Ok(Created::NoUser) };
                if scopes.admin && !superuser {
                    return Ok(Created::NotSuperuser);
                }
                let live: i64 = tx.query_row(
                    "SELECT count(*) FROM _api_tokens \
                     WHERE user = ?1 AND kind = 'personal' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?2)",
                    params![user, now],
                    |row| row.get(0),
                )?;
                if live >= max {
                    return Ok(Created::TooMany);
                }
                tx.execute(
                    "INSERT INTO _api_tokens (id, user, kind, name, hash, scopes, created_at, expires_at) \
                     VALUES (?1, ?2, 'personal', ?3, ?4, ?5, ?6, ?7)",
                    params![row_id, user, row_name, hash.as_slice(), stored, now, expires_at],
                )?;
                let source = Source::default();
                let fields = EventFields {
                    at: now,
                    user: Some(&user),
                    actor: Some(&actor),
                    session: session.as_deref(),
                    api_token: Some(&row_id),
                    source: &source,
                    detail: json!({"tokenId": row_id, "name": row_name, "scopes": stored, "expiresAt": expires_at}),
                };
                record_in(tx, "api_token.created", fields)?;
                Ok(Created::Done)
            })
            .map_err(storage)?;
        match created {
            Created::Done => Ok(CreatedApiToken { token: token.to_string(), id, name, scopes: names, expires_at }),
            Created::NoUser => Err(AuthError::new("not_found", 404, "no such user")),
            Created::NotSuperuser => Err(invalid_scope("only a superuser makes a token with the scope admin")),
            Created::TooMany => Err(AuthError::new("too_many_tokens", 422, format!("a user has at most {max} live API tokens"))),
        }
    }

    /// The identity of an API token text (spec 9.2, 22): the hub's `hello` and each HTTP use. The row is read by id,
    /// the hash is compared in constant time, and the expiry, `revoked_at` and the user are checked. The use is written
    /// to `last_used_at` at most one time in an hour.
    ///
    /// # Errors
    ///
    /// `InvalidToken` (another form, an unknown, revoked or expired token, a user that is gone), `UserDisabled`,
    /// `Storage`.
    pub fn api_token_check(&self, text: &str) -> Result<Identity, AuthRefusal> {
        self.api_token_find(text, true).map(|found| found.identity)
    }

    /// The identity of the API token `id` from its row now, for the recheck of a connection that the token opened (spec 2d
    /// 8.2 step 6): the checks of [`Auth::api_token_check`] but the hash of the text, which the `hello` checked. The use
    /// is written as for a check.
    ///
    /// # Errors
    ///
    /// As [`Auth::api_token_check`].
    pub fn api_token_recheck(&self, id: &str) -> Result<Identity, AuthRefusal> {
        self.api_token_row(id, None, true).map(|found| found.identity)
    }

    /// [`Auth::api_token_check`], with the superuser flag of the user; `note_use` writes the use.
    pub(crate) fn api_token_find(&self, text: &str, note_use: bool) -> Result<FoundToken, AuthRefusal> {
        let Some((id, text)) = parse(&self.settings.api_token_prefix, text) else { return Err(AuthRefusal::InvalidToken) };
        self.api_token_row(id, Some(text), note_use)
    }

    /// The token `id` from its row: `text`, when given, must match the hash of the row (in constant time); the token must
    /// not be revoked or expired, and its user must exist and not be disabled.
    fn api_token_row(&self, id: &str, text: Option<&str>, note_use: bool) -> Result<FoundToken, AuthRefusal> {
        let now = self.timer.now_ms();
        let row_id = id.to_string();
        type Row = (Vec<u8>, String, String, Option<i64>, bool, Option<i64>, Option<(String, bool, bool)>, Option<String>);
        let row: Option<Row> = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT t.hash, t.user, t.scopes, t.expires_at, t.revoked_at IS NOT NULL, t.last_used_at, u.role, u.disabled, \
                     u.superuser, g.tag FROM _api_tokens t LEFT JOIN users u ON u.id = t.user LEFT JOIN _user_tags g ON g.user = t.user \
                     WHERE t.id = ?1 AND t.kind = 'personal'",
                    [row_id],
                    |row| {
                        let role: Option<String> = row.get(6)?;
                        let disabled: Option<bool> = row.get(7)?;
                        let superuser: Option<bool> = row.get(8)?;
                        let account = role.map(|role| (role, disabled.unwrap_or(true), superuser.unwrap_or(false)));
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, account, row.get(9)?))
                    },
                )
                .optional()
            })
            .map_err(|error| AuthRefusal::of_read("the API token cannot be read", &error))?;
        let Some((hash, user, scopes, expires_at, revoked, last_used_at, account, tag)) = row else {
            return Err(AuthRefusal::InvalidToken);
        };
        let text_fits = text.is_none_or(|text| bool::from(random::sha256(text).as_slice().ct_eq(hash.as_slice())));
        if !text_fits || revoked || expires_at.is_some_and(|end| end <= now) {
            return Err(AuthRefusal::InvalidToken);
        }
        let Some((role, disabled, superuser)) = account else { return Err(AuthRefusal::InvalidToken) };
        if disabled {
            return Err(AuthRefusal::UserDisabled);
        }
        if note_use && last_used_at.is_none_or(|last| now.saturating_sub(last) >= LAST_USED_MS || last > now) {
            self.note_token_use(id, now);
        }
        let identity = Identity {
            user: session_user(UserId::from(user), role, SessionKind::ApiToken, false, None, None),
            kind: SessionKind::ApiToken,
            mfa: false,
            scopes: Some(scopes_of(&scopes)),
            binding: Binding::ApiToken(id.to_string()),
            expires_at,
            mark: None,
            user_tag: tag.map(UserTag::new),
        };
        Ok(FoundToken { identity, superuser })
    }

    /// Writes `now` to `last_used_at` of the token `id` when the last write is an hour old (spec 22). A failure is a
    /// log line: the use goes on.
    fn note_token_use(&self, id: &str, now: i64) {
        let id = id.to_string();
        let written = self.db.system_write(Vec::new(), move |tx| {
            tx.execute(
                "UPDATE _api_tokens SET last_used_at = ?1 \
                 WHERE id = ?2 AND kind = 'personal' AND (last_used_at IS NULL OR last_used_at <= ?3 OR last_used_at > ?1)",
                params![now, id, now.saturating_sub(LAST_USED_MS)],
            )?;
            Ok::<(), WriteError>(())
        });
        if let Err(error) = written {
            tracing::warn!(error = %error, "the last use of an API token was not written");
        }
    }

    /// The actor of a caller with an API token: its user, read with the token row, and the token id (in place of a
    /// session). `None` when the token ended.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn api_token_actor(&self, caller: &Caller) -> AuthResult<Option<Actor>> {
        let (id, user, now) = (caller.session.clone(), caller.user.to_string(), self.timer.now_ms());
        self.db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT u.superuser, u.role FROM _api_tokens t JOIN users u ON u.id = t.user \
                     WHERE t.id = ?1 AND t.user = ?2 AND t.kind = 'personal' AND t.revoked_at IS NULL \
                     AND (t.expires_at IS NULL OR t.expires_at > ?3)",
                    params![id, user, now],
                    |row| {
                        Ok(Actor::User {
                            id: UserId::from(user.clone()),
                            session: id.clone(),
                            superuser: row.get(0)?,
                            role: row.get(1)?,
                            api_token: true,
                        })
                    },
                )
                .optional()
            })
            .map_err(storage)
    }

    /// R31, R32 (spec 22): revokes the tokens of `user` that `which` names, each with the event `api_token.revoked`,
    /// and closes their sockets with 4003. Returns the count; 0 for a token that is unknown, of another user, or
    /// revoked already.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn api_token_revoke(&self, user: &UserId, which: WhichToken<'_>, actor: &Actor) -> AuthResult<usize> {
        let now = self.timer.now_ms();
        let (user, one, actor) = (
            user.to_string(),
            match which {
                WhichToken::One(id) => Some(id.to_string()),
                WhichToken::All => None,
            },
            actor.clone(),
        );
        let (_, revoked) =
            self.db.system_write(Vec::new(), move |tx| revoke_in(tx, &user, one.as_deref(), &actor, now)).map_err(storage)?;
        for id in &revoked {
            self.sockets.end_api_token(id);
        }
        Ok(revoked.len())
    }

    /// R55: the API token of `caller` (its id is `caller.session`) and its user, when the token is live.
    ///
    /// # Errors
    ///
    /// `invalid_token` (the token ended), `storage`.
    pub fn api_token_current(&self, caller: &Caller) -> AuthResult<TokenCurrent> {
        let (id, user, now) = (caller.session.clone(), caller.user.to_string(), self.timer.now_ms());
        let found = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT t.id, t.name, t.kind, t.scopes, t.created_at, t.expires_at, u.id, u.email \
                     FROM _api_tokens t JOIN users u ON u.id = t.user \
                     WHERE t.id = ?1 AND t.user = ?2 AND t.kind = 'personal' AND t.revoked_at IS NULL \
                     AND (t.expires_at IS NULL OR t.expires_at > ?3)",
                    params![id, user, now],
                    |row| {
                        let scopes: String = row.get(3)?;
                        Ok(TokenCurrent {
                            user: TokenUser { id: row.get(6)?, email: row.get(7)? },
                            token: TokenInfo {
                                id: row.get(0)?,
                                name: row.get(1)?,
                                kind: row.get(2)?,
                                scopes: scopes_of(&scopes).names(),
                                created_at: row.get(4)?,
                                expires_at: row.get(5)?,
                            },
                        })
                    },
                )
                .optional()
            })
            .map_err(storage)?;
        found.ok_or_else(token_ended)
    }

    /// R56: the revoke of the API token of `caller` only, with the event `api_token.revoked`; its sockets close with
    /// 4003.
    ///
    /// # Errors
    ///
    /// `invalid_token` (the token ended), `storage`.
    pub fn api_token_revoke_current(&self, caller: &Caller) -> AuthResult<()> {
        let actor = self.api_token_actor(caller)?.ok_or_else(token_ended)?;
        if self.api_token_revoke(&caller.user, WhichToken::One(&caller.session), &actor)? == 0 {
            return Err(token_ended());
        }
        Ok(())
    }

    /// R29 (spec 22): the live tokens of `user` (not revoked, not expired), in the order of their start. No secret.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn api_tokens(&self, user: &UserId) -> AuthResult<Vec<ApiTokenView>> {
        let (user, now) = (user.to_string(), self.timer.now_ms());
        self.db
            .auth_read(move |conn| {
                conn.prepare(
                    "SELECT id, name, scopes, created_at, expires_at, last_used_at FROM _api_tokens \
                     WHERE user = ?1 AND kind = 'personal' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?2) \
                     ORDER BY created_at, id",
                )?
                .query_map(params![user, now], |row| {
                    let scopes: String = row.get(2)?;
                    Ok(ApiTokenView {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        scopes: scopes_of(&scopes).names(),
                        created_at: row.get(3)?,
                        expires_at: row.get(4)?,
                        last_used_at: row.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)
    }
}

/// Revokes in `tx` the tokens of `user` that are not revoked (the token `one`, or each), with the event
/// `api_token.revoked` for each. Returns their ids; the caller closes their sockets after the commit.
///
/// # Errors
///
/// The error of a statement.
pub(crate) fn revoke_in(tx: &Transaction<'_>, user: &str, one: Option<&str>, actor: &Actor, now: i64) -> Result<Vec<String>, WriteError> {
    let tokens: Vec<(String, String, String)> = tx
        .prepare(
            "SELECT id, name, scopes FROM _api_tokens \
             WHERE user = ?1 AND kind = 'personal' AND revoked_at IS NULL AND (?2 IS NULL OR id = ?2) ORDER BY id",
        )?
        .query_map(params![user, one], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let session = match actor {
        Actor::User { session, api_token: false, .. } => Some(session.as_str()),
        _ => None,
    };
    let source = Source::default();
    let mut revoked = Vec::new();
    for (id, name, scopes) in tokens {
        tx.execute("UPDATE _api_tokens SET revoked_at = ?1 WHERE id = ?2", params![now, id])?;
        // A device that the token registered ends with it.
        tx.execute("DELETE FROM _push_devices WHERE session = ?1", [&id])?;
        let fields = EventFields {
            at: now,
            user: Some(user),
            actor: Some(actor),
            session,
            api_token: Some(&id),
            source: &source,
            detail: json!({"tokenId": id, "name": name, "scopes": scopes}),
        };
        record_in(tx, "api_token.revoked", fields)?;
        revoked.push(id);
    }
    Ok(revoked)
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use ferrobase_data::Clock as _;
    use serde_json::{Value, json};

    use crate::test_support::{SettingsPatch, TestAuth};

    /// The `last_used_at` of the secret row `id`.
    fn last_used(auth: &TestAuth, id: &str) -> Option<i64> {
        let id = id.to_string();
        auth.database()
            .auth_read(move |conn| conn.query_row("SELECT last_used_at FROM _api_tokens WHERE id = ?1", [id], |row| row.get(0)))
            .expect("the read")
    }

    /// The id of a 200 answer of `path`.
    async fn made(auth: &TestAuth, access: &str, path: &str, body: &Value) -> String {
        let reply = auth.http().with_bearer(access).post(path, body).await;
        assert_eq!(reply.status, 200, "the status of {path}");
        reply.json()["id"].as_str().expect("an id").to_string()
    }

    /// `note_token_use` writes the time of use of a personal token only: the id of an app password (a secret row of
    /// another kind) keeps its `last_used_at`.
    #[tokio::test]
    async fn the_use_of_a_token_is_noted_for_a_personal_token_only() {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let user = auth.make_user("member").await;
        let signed = auth.sign_in(&user).await;
        let app = made(&auth, &signed.access_token, "/api/auth/app-passwords", &json!({"name": "a phone"})).await;
        let body = json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30});
        let token = made(&auth, &signed.access_token, "/api/auth/tokens", &body).await;
        assert_eq!((last_used(&auth, &app), last_used(&auth, &token)), (None, None), "no use is noted yet");
        let now = auth.clock().now_ms();
        for id in [app.clone(), token.clone()] {
            let service = auth.auth().clone();
            ferrobase_spawn::spawn_blocking(move || service.note_token_use(&id, now)).await.expect("the write ends");
        }
        assert_eq!(last_used(&auth, &app), None, "the app password keeps its last use");
        assert_eq!(last_used(&auth, &token), Some(now), "the positive control: the personal token has the time");
    }
}
