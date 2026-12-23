//! The mail tokens of spec 7 and 15.3: `fb_reset_`, `fb_verify_`, `fb_email_` and `fb_invite_` with 32 random bytes.
//! The row of `_auth_tokens` holds the SHA-256 of the whole text, never the text. A user has at most one token of each
//! kind (the unique index `(user, kind)`): a new one replaces the older one. A use deletes the row in the transaction of
//! its change, so a second use is `invalid_token`.
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    app_link::{AppPage, open_url},
    random,
    service::Actor,
    service::Auth,
    sessions::storage,
    settings::AuthSettings,
};

/// The kind of a mail token (spec 15.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailTokenKind {
    /// A password reset: 30 minutes (`auth.resetMinutes`).
    Reset,
    /// An email verification: 24 hours (`auth.verifyHours`).
    Verify,
    /// An email change: 30 minutes (`auth.emailChangeMinutes`).
    EmailChange,
    /// An invite: 7 days (`auth.inviteDays`).
    Invite,
}

impl MailTokenKind {
    /// The text of the `kind` column.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MailTokenKind::Reset => "reset",
            MailTokenKind::Verify => "verify",
            MailTokenKind::EmailChange => "email_change",
            MailTokenKind::Invite => "invite",
        }
    }

    /// The prefix of the token text (spec 7).
    #[must_use]
    pub fn prefix(self) -> &'static str {
        match self {
            MailTokenKind::Reset => "fb_reset_",
            MailTokenKind::Verify => "fb_verify_",
            MailTokenKind::EmailChange => "fb_email_",
            MailTokenKind::Invite => "fb_invite_",
        }
    }

    /// The page of the hand-off to the app of this kind.
    #[must_use]
    pub fn page(self) -> AppPage {
        match self {
            MailTokenKind::Reset => AppPage::Reset,
            MailTokenKind::Verify => AppPage::Verify,
            MailTokenKind::EmailChange => AppPage::EmailChange,
            MailTokenKind::Invite => AppPage::Invite,
        }
    }

    /// The life of a token of this kind, in milliseconds (spec 15.3, 24.3).
    #[must_use]
    pub fn life_ms(self, settings: &AuthSettings) -> i64 {
        let minute = 60_000_i64;
        match self {
            MailTokenKind::Reset => i64::from(settings.reset_minutes) * minute,
            MailTokenKind::Verify => i64::from(settings.verify_hours) * 60 * minute,
            MailTokenKind::EmailChange => i64::from(settings.email_change_minutes) * minute,
            MailTokenKind::Invite => i64::from(settings.invite_days) * 24 * 60 * minute,
        }
    }
}

/// The link of `token` of `kind`: the URL template of the kind (`auth.urls.*`) with the token after `#`; `None` when the
/// app set no template, and the mail then holds the bare token (spec 15.2). With the hand-off to the app on
/// (`auth.app.*`), the link is the page of the server that offers the app, with or without a template: a mail never
/// holds the token in a link of the app scheme.
#[must_use]
pub fn link(kind: MailTokenKind, settings: &AuthSettings, token: &str) -> Option<String> {
    if settings.app.is_some() {
        return Some(open_url(&settings.public_origin(), kind.page(), token));
    }
    let urls = &settings.urls;
    let template = match kind {
        MailTokenKind::Reset => urls.reset.as_ref(),
        MailTokenKind::Verify => urls.verify.as_ref(),
        MailTokenKind::EmailChange => urls.email_change.as_ref(),
        MailTokenKind::Invite => urls.invite.as_ref(),
    };
    template.map(|template| template.fill(token))
}

/// The longest token text that is read: the prefix and 43 characters of base64url, with room to spare.
const MAX_TOKEN_BYTES: usize = 128;

/// A new mail token. The text is a secret: [`std::fmt::Debug`] does not print it.
pub struct IssuedToken {
    /// The token text.
    pub token: Zeroizing<String>,
    /// The link of the URL template of the kind; `None` when the app set no template (spec 15.2).
    pub link: Option<String>,
    /// When the token ends, in milliseconds.
    pub expires_at: i64,
    /// The time of the issue, in milliseconds: the `now` of the write that made the token.
    pub issued_at: i64,
}

impl std::fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedToken").field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

/// A row of `_auth_tokens`, with no hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRow {
    /// The user.
    pub user: String,
    /// The address that got the mail; empty when no mail went.
    pub sent_to: String,
    /// The new address of an email change.
    pub new_email: Option<String>,
    /// Who made the token (as an event names an actor).
    pub created_by: Option<String>,
    /// When the token was made, in milliseconds.
    pub created_at: i64,
    /// When the token ends, in milliseconds.
    pub expires_at: i64,
}

/// `invalid_token` (400) of a mail token that is wrong, used or expired (spec 11.3).
pub(crate) fn invalid_token() -> AuthError {
    AuthError::new("invalid_token", 400, "the token is wrong, used or expired")
}

/// The actor as the `created_by` column keeps it.
fn actor_text(actor: &Actor) -> String {
    match actor {
        Actor::User { id, .. } => id.as_str().to_string(),
        Actor::Cli { .. } => "cli".to_string(),
        Actor::System => "system".to_string(),
        Actor::Package { name } => format!("package:{name}"),
    }
}

/// What a new token is for: the fields of its row.
#[derive(Debug, Clone, Copy)]
pub struct NewToken<'a> {
    /// The kind.
    pub kind: MailTokenKind,
    /// The user.
    pub user: &'a str,
    /// The address that gets the mail; empty when no mail goes.
    pub sent_to: &'a str,
    /// The new address of an email change.
    pub new_email: Option<&'a str>,
    /// Who makes it.
    pub created_by: &'a Actor,
}

/// Makes the token of `new` in `tx`, and deletes the older token of its kind of the user. (The plan's signature has the
/// fields of [`NewToken`] as eight arguments; they are one value here.)
///
/// # Errors
///
/// `storage`.
pub fn issue(tx: &Transaction<'_>, new: NewToken<'_>, now: i64, settings: &AuthSettings) -> AuthResult<IssuedToken> {
    let NewToken { kind, user, sent_to, new_email, created_by } = new;
    let token = random::token(kind.prefix())?;
    let hash = random::sha256(&token);
    let expires_at = now.saturating_add(kind.life_ms(settings));
    tx.execute("DELETE FROM _auth_tokens WHERE user = ?1 AND kind = ?2", params![user, kind.as_str()]).map_err(storage)?;
    tx.execute(
        "INSERT INTO _auth_tokens (hash, kind, user, sent_to, new_email, created_by, created_at, expires_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![hash.as_slice(), kind.as_str(), user, sent_to, new_email, actor_text(created_by), now, expires_at],
    )
    .map_err(storage)?;
    let link = link(kind, settings, &token);
    Ok(IssuedToken { token, link, expires_at, issued_at: now })
}

/// Deletes the token of `kind` of `user` in `tx`. Returns true when one was there.
///
/// # Errors
///
/// `storage`.
pub fn revoke(tx: &Transaction<'_>, kind: MailTokenKind, user: &str) -> AuthResult<bool> {
    let deleted = tx.execute("DELETE FROM _auth_tokens WHERE user = ?1 AND kind = ?2", params![user, kind.as_str()]).map_err(storage)?;
    Ok(deleted > 0)
}

/// Deletes each open mail token of `user` in `tx` (reset, verify, email change, invite): the effect of each event that
/// changes the trust in the account (review 22, item 1). It also deletes the user's live OTP code (the ruling after
/// Task 27): a code that went to an old address must not sign in after the change. Returns the count of the mail token
/// rows.
///
/// # Errors
///
/// The error of a statement.
pub fn revoke_all(tx: &Transaction<'_>, user: &str) -> rusqlite::Result<usize> {
    tx.execute("DELETE FROM _otp WHERE user = ?1", [user])?;
    tx.execute("DELETE FROM _auth_tokens WHERE user = ?1", [user])
}

/// The row of `token` of `kind` that has not expired at `now`, in `conn`.
fn find(conn: &Connection, kind: MailTokenKind, token: &str, now: i64) -> AuthResult<Option<TokenRow>> {
    if token.len() > MAX_TOKEN_BYTES || !token.starts_with(kind.prefix()) {
        return Ok(None);
    }
    find_hash(conn, kind, &random::sha256(token), now)
}

/// The row of the token whose hash is `hash`, of `kind`, that has not expired at `now`, in `conn`.
fn find_hash(conn: &Connection, kind: MailTokenKind, hash: &[u8], now: i64) -> AuthResult<Option<TokenRow>> {
    conn.query_row(
        "SELECT user, sent_to, new_email, created_by, created_at, expires_at FROM _auth_tokens \
         WHERE hash = ?1 AND kind = ?2 AND expires_at > ?3",
        params![hash, kind.as_str(), now],
        |row| {
            Ok(TokenRow {
                user: row.get(0)?,
                sent_to: row.get(1)?,
                new_email: row.get(2)?,
                created_by: row.get(3)?,
                created_at: row.get(4)?,
                expires_at: row.get(5)?,
            })
        },
    )
    .optional()
    .map_err(storage)
}

/// The row of `token` of `kind`, with no change (R19 reads an invite with it).
///
/// # Errors
///
/// `invalid_token` when the token is wrong, used or expired; `storage`.
pub fn peek(auth: &Auth, kind: MailTokenKind, token: &str) -> AuthResult<TokenRow> {
    let (token, now) = (Zeroizing::new(token.to_string()), auth.timer.now_ms());
    auth.db.auth_read(move |conn| Ok(find(conn, kind, &token, now))).map_err(storage)??.ok_or_else(invalid_token)
}

/// The row of the token whose hash is `hash`, of `kind`, in `tx`, which it deletes: the invite of a provider flow,
/// which keeps the hash of the token and not its text (spec 20.3).
///
/// # Errors
///
/// `invalid_token` when the token is wrong, used or expired; `storage`.
pub(crate) fn consume_hash(tx: &Transaction<'_>, kind: MailTokenKind, hash: &[u8], now: i64) -> AuthResult<TokenRow> {
    let row = find_hash(tx, kind, hash, now)?.ok_or_else(invalid_token)?;
    tx.execute("DELETE FROM _auth_tokens WHERE hash = ?1", [hash]).map_err(storage)?;
    Ok(row)
}

/// The row of `token` of `kind` in `tx`, which it deletes: the use of the token, in the transaction of its change.
///
/// # Errors
///
/// `invalid_token` when the token is wrong, used or expired; `storage`.
pub fn consume(tx: &Transaction<'_>, kind: MailTokenKind, token: &str, now: i64) -> AuthResult<TokenRow> {
    let row = find(tx, kind, token, now)?.ok_or_else(invalid_token)?;
    tx.execute("DELETE FROM _auth_tokens WHERE hash = ?1", [random::sha256(token).as_slice()]).map_err(storage)?;
    Ok(row)
}
