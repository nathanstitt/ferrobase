//! The provider rows of `_oauth_providers` (spec 20.1, R51 to R53, the ops `provider.*`). A superuser or the CLI sets a
//! row. For `oidc` the server reads the discovery document before it stores the row. The client secret comes from the
//! variable `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET` (it wins and is not stored) or from the request (it is stored,
//! sealed with the master key's sub-key `ferrobase/1/wrap/oauth`). No answer, log line or event holds a secret.
use std::fmt;

use ferrobase_data::{UserId, WriteError};
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use zeroize::Zeroizing;

use super::{apple, discovery::discover, id_token::ALGORITHMS, provider_failed};
use crate::{
    AuthError, AuthResult,
    events::Source,
    mail_tokens,
    manage::{Refusal, actor_in},
    ops::note_from,
    secrets::WrapLabel,
    service::{Actor, Auth, ProviderView},
    sessions::{Ended, storage},
};

/// The table of the rows.
const TABLE: &str = "_oauth_providers";

/// The fixed issuer of a `github` provider (spec 20.1): GitHub has no OIDC for user sign-in.
pub const GITHUB_ISSUER: &str = "https://github.com";

/// The most characters of a name, and the most bytes of a client id, an issuer, the scopes and a client secret.
const NAME_CHARS: usize = 64;
const CLIENT_ID_BYTES: usize = 256;
const ISSUER_BYTES: usize = 512;
const SCOPES_BYTES: usize = 256;
const SECRET_BYTES: usize = 8192;

/// The tenants of Microsoft's endpoints that name no tenant (spec 20.1).
const MICROSOFT_HOST: &str = "login.microsoftonline.com";
const MICROSOFT_NO_TENANT: [&str; 3] = ["common", "organizations", "consumers"];

/// The kind of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// A generic OIDC provider with discovery.
    Oidc,
    /// GitHub, a plain OAuth2 provider with its own user-info call ([`super::github`]).
    Github,
}

impl ProviderKind {
    /// The text of the kind in the row.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            ProviderKind::Oidc => "oidc",
            ProviderKind::Github => "github",
        }
    }

    fn of(text: &str) -> AuthResult<ProviderKind> {
        match text {
            "oidc" => Ok(ProviderKind::Oidc),
            "github" => Ok(ProviderKind::Github),
            _ => Err(AuthError::storage("a provider row has an unknown kind")),
        }
    }
}

/// A provider row, with no secret (R51, R52, `provider.*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    /// The id: `[a-z][a-z0-9_]{0,31}`.
    pub id: String,
    /// The kind.
    pub kind: ProviderKind,
    /// The shown name.
    pub name: String,
    /// The issuer.
    pub issuer: String,
    /// The client id at the provider.
    pub client_id: String,
    /// The scopes, separated by spaces.
    pub scopes: String,
    /// True when users can sign in with it.
    pub enabled: bool,
}

/// The Apple fields of a provider row (spec 20.1): the server signs the client secret with them ([`apple::client_secret`]).
/// A row with them has the scope `openid` only, and its secret is the team's key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AppleFields {
    /// The team id.
    pub team_id: String,
    /// The key id.
    pub key_id: String,
}

fn secret_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Zeroizing<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(|text| text.map(Zeroizing::new))
}

/// What `provider.set` and R52 take.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ProviderArgs {
    /// The id.
    pub id: String,
    /// The kind.
    pub kind: ProviderKind,
    /// The shown name; the row's name, else the id, when absent.
    #[serde(default)]
    pub name: Option<String>,
    /// The issuer: required for `oidc`; for `github` absent or `https://github.com`.
    #[serde(default)]
    pub issuer: Option<String>,
    /// The client id.
    pub client_id: String,
    /// The client secret to store; the variable of the environment wins over it.
    #[serde(default, deserialize_with = "secret_text")]
    pub client_secret: Option<Zeroizing<String>>,
    /// The Apple fields.
    #[serde(default)]
    pub apple: Option<AppleFields>,
    /// The scopes: `openid` for `oidc`, none for `github`, when absent.
    #[serde(default)]
    pub scopes: Option<String>,
    /// True when absent.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// A disable, a new issuer, a new kind, or a new client id of Microsoft or Apple ([`subject_per_client`]) of a
    /// provider that is the only sign-in method of a user is refused unless `force` (review 33, item 1; review 34, item
    /// 1; the ruling after Task 36), as R53.
    #[serde(default)]
    pub force: bool,
}

impl fmt::Debug for ProviderArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderArgs").field("id", &self.id).field("kind", &self.kind).finish_non_exhaustive()
    }
}

/// True for a provider id: `[a-z][a-z0-9_]{0,31}` (spec 5.2).
#[must_use]
pub fn is_provider_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && id.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn invalid(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

fn not_found() -> AuthError {
    AuthError::new("not_found", 404, "there is no such provider")
}

/// `invalid_request` for a text that is empty, too long, or has a control character.
fn plain_text(field: &str, text: &str, max_bytes: usize) -> AuthResult<()> {
    if text.is_empty() || text.len() > max_bytes || text.chars().any(char::is_control) {
        return Err(invalid(format!("{field} must be 1 to {max_bytes} bytes with no control character")));
    }
    Ok(())
}

/// The scopes: tokens of RFC 6749 (printable ASCII, no `"` and no `\`) separated by one space.
fn check_scopes(scopes: &str) -> AuthResult<()> {
    let token_fits = |token: &str| !token.is_empty() && token.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\');
    if scopes.len() > SCOPES_BYTES || (!scopes.is_empty() && !scopes.split(' ').all(token_fits)) {
        return Err(invalid(format!("scopes are names of printable ASCII separated by one space, at most {SCOPES_BYTES} bytes")));
    }
    Ok(())
}

/// The issuer of an `oidc` row: a URL with no query, fragment or user; and not one of Microsoft's endpoints with no
/// tenant, whose discovery document names a placeholder in place of the issuer (spec 20.1). The text is kept as it is:
/// the document must name it exactly.
fn check_issuer(issuer: &str) -> AuthResult<()> {
    if issuer.len() > ISSUER_BYTES || issuer.chars().any(|c| c.is_control() || c == '\\') {
        return Err(invalid(format!("issuer must be a URL of at most {ISSUER_BYTES} bytes with no control character")));
    }
    let url = Url::parse(issuer).map_err(|_| invalid("issuer must be a URL, such as https://accounts.google.com"))?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid("issuer must be an https URL with no query, fragment or user"));
    }
    let tenant = url.path_segments().and_then(|mut segments| segments.next()).unwrap_or_default();
    if url.host_str() == Some(MICROSOFT_HOST) && MICROSOFT_NO_TENANT.contains(&tenant.to_ascii_lowercase().as_str()) {
        return Err(invalid(format!("a Microsoft issuer must name one tenant: https://{MICROSOFT_HOST}/<tenant id>/v2.0, not {tenant}")));
    }
    Ok(())
}

/// True when the provider of `issuer` (with the Apple fields when `apple`) gives each client its own subject: Microsoft
/// (the `sub` is per application) and Apple (the `sub` is per team). A new client id of such a provider is a new
/// issuer for its links (the ruling after Task 36): they go under the force guard. Other providers give one subject
/// for each person, so a new client id keeps the links.
#[must_use]
pub fn subject_per_client(issuer: &str, apple: bool) -> bool {
    apple || issuer == super::apple::AUDIENCE || Url::parse(issuer).is_ok_and(|url| url.host_str() == Some(MICROSOFT_HOST))
}

/// A row as it is checked, before the write.
struct Checked {
    id: String,
    kind: ProviderKind,
    name: Option<String>,
    issuer: String,
    client_id: String,
    secret: Option<Zeroizing<String>>,
    /// `None`: the stored value (review 32, item 1).
    apple: Option<String>,
    /// `None`: the stored value, else the default of the kind.
    scopes: Option<String>,
    /// `None`: the stored value, else true.
    enabled: Option<bool>,
    /// A disable, a new issuer or a new kind may end the only sign-in method of a user (review 33, item 1; review 34,
    /// item 1).
    force: bool,
}

/// The stored fields of a row that [`Auth::provider_set`] keeps when the args leave them out.
struct Stored {
    name: String,
    secret: bool,
    kind: String,
    scopes: String,
    enabled: bool,
    apple: Option<String>,
    issuer: String,
    client_id: String,
}

/// The default scopes of a kind: `openid` for `oidc`, none for `github`.
fn default_scopes(kind: ProviderKind) -> String {
    match kind {
        ProviderKind::Oidc => "openid".to_string(),
        ProviderKind::Github => String::new(),
    }
}

fn check(args: ProviderArgs) -> AuthResult<Checked> {
    let ProviderArgs { id, kind, name, issuer, client_id, client_secret, apple, scopes, enabled, force } = args;
    if !is_provider_id(&id) {
        return Err(invalid("the provider id is a-z, then a-z, 0-9 and '_', at most 32 characters"));
    }
    if let Some(name) = &name {
        if name.chars().count() > NAME_CHARS {
            return Err(invalid(format!("name must have 1 to {NAME_CHARS} characters with no control character")));
        }
        plain_text("name", name, NAME_CHARS * 4)?;
    }
    plain_text("clientId", &client_id, CLIENT_ID_BYTES)?;
    if let Some(secret) = &client_secret
        && (secret.is_empty() || secret.len() > SECRET_BYTES)
    {
        return Err(invalid(format!("clientSecret must be 1 to {SECRET_BYTES} bytes")));
    }
    let issuer = match (kind, issuer) {
        (ProviderKind::Oidc, Some(issuer)) => {
            check_issuer(&issuer)?;
            issuer
        }
        (ProviderKind::Oidc, None) => return Err(invalid("an oidc provider needs its issuer")),
        (ProviderKind::Github, None) => GITHUB_ISSUER.to_string(),
        (ProviderKind::Github, Some(issuer)) if issuer == GITHUB_ISSUER => issuer,
        (ProviderKind::Github, Some(_)) => return Err(invalid(format!("a github provider has the fixed issuer {GITHUB_ISSUER}"))),
    };
    if let Some(scopes) = &scopes {
        check_scopes(scopes)?;
        if kind == ProviderKind::Oidc && !scopes.split(' ').any(|scope| scope == "openid") {
            return Err(invalid("the scopes of an oidc provider must have openid"));
        }
    }
    let apple = match apple {
        Some(fields) => {
            let fits = |text: &str| !text.is_empty() && text.len() <= 64 && text.bytes().all(|b| b.is_ascii_alphanumeric());
            if kind != ProviderKind::Oidc || !fits(&fields.team_id) || !fits(&fields.key_id) {
                return Err(invalid("apple is {teamId, keyId} of an oidc provider, each 1 to 64 letters and digits"));
            }
            Some(serde_json::to_string(&fields).map_err(storage)?)
        }
        None => None,
    };
    Ok(Checked { id, kind, name, issuer, client_id, secret: client_secret, apple, scopes, enabled, force })
}

/// The row of `row` as a [`Provider`].
fn provider_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String, String, String, String, String, bool)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
}

fn into_provider(
    (id, kind, name, issuer, client_id, scopes, enabled): (String, String, String, String, String, String, bool),
) -> AuthResult<Provider> {
    Ok(Provider { id, kind: ProviderKind::of(&kind)?, name, issuer, client_id, scopes, enabled })
}

const COLUMNS: &str = "id, kind, name, issuer, client_id, scopes, enabled";

/// The users for whom the provider `?1` is the only sign-in method: a working link of it, no password, and no working
/// link of another provider. A link works only when its provider is enabled (review 33, item 2) and its issuer is the
/// provider's issuer (review 34, item 1: a link of an old issuer signs nobody in). A constant text; the provider is
/// bound.
const ONLY_METHOD_USERS: &str = "SELECT DISTINCT i.user FROM _oauth_identities i JOIN _oauth_providers p ON p.id = i.provider \
     WHERE i.provider = ?1 AND p.enabled = 1 AND i.issuer = p.issuer \
     AND NOT EXISTS (SELECT 1 FROM _credentials c WHERE c.user = i.user AND c.password IS NOT NULL) \
     AND NOT EXISTS (SELECT 1 FROM _oauth_identities o JOIN _oauth_providers q ON q.id = o.provider \
     WHERE o.user = i.user AND o.provider <> ?1 AND q.enabled = 1 AND o.issuer = q.issuer)";

/// Why [`lose_only_method`] failed.
enum Lost {
    /// The refusal of the caller.
    Refused(AuthError),
    /// A database error.
    Write(WriteError),
}

impl From<rusqlite::Error> for Lost {
    fn from(error: rusqlite::Error) -> Lost {
        Lost::Write(error.into())
    }
}

impl From<WriteError> for Lost {
    fn from(error: WriteError) -> Lost {
        Lost::Write(error)
    }
}

/// The guard of a change that ends the provider `id` as a sign-in method (R53, `provider.remove`, and a disable or a
/// new issuer by `provider.set`), in `tx`. When the provider is the only sign-in method of a user, it is refused with
/// `last_sign_in_method` and the count, unless `force`. With `force` each such user is marked in
/// `_credentials.lost_method_at` (so R13 sends the reset mail), and it is a change of trust (spec 15.3; review 33,
/// item 4): the user's sessions and pending steps end, and each open mail token goes. The count and the ended
/// sessions; the caller gives them to [`Auth::after_end`] after the commit.
fn lose_only_method(auth: &Auth, tx: &Transaction<'_>, id: &str, force: bool, now: i64) -> Result<(i64, Ended), Lost> {
    let users: Vec<String> = tx.prepare(ONLY_METHOD_USERS)?.query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    let only = i64::try_from(users.len()).unwrap_or(i64::MAX);
    if only > 0 && !force {
        return Err(Lost::Refused(AuthError::new(
            "last_sign_in_method",
            409,
            format!(
                "the provider {id} is the only sign-in method of {only} users; change or remove it with force, and each of them \
                 can get a password by the mail password reset"
            ),
        )));
    }
    let mut ended = Vec::new();
    for user in &users {
        // A user that server code wrote (raw SQL, a record write) has no `_credentials` row: the row is made here, so the
        // mark is kept and the user stays accepted (`invite::active`). Else the last-owner triggers would see an owner
        // whose only method was removed as a pending invite, and let it go (plan mail-1b, Task 4, fix round 3). An email
        // or a username that the row of another user holds is not copied: the unique index would stop the forced remove
        // (final wave of mail-1b, item R26(a)). Only data written outside the runtime (SQL by hand, a core migration) can
        // make this, because only auth writes the names of `users`. Such a name stays NULL: the user cannot sign in with
        // it, and R13 sends no reset mail to it. An email change sets the email again; no operation sets the username
        // again; an operator repairs the row.
        tx.execute(
            "INSERT INTO _credentials (user, email, username, password, password_at, lost_method_at) \
             SELECT u.id, \
             CASE WHEN EXISTS (SELECT 1 FROM _credentials c WHERE c.email = u.email AND c.user <> u.id) THEN NULL ELSE u.email END, \
             CASE WHEN EXISTS (SELECT 1 FROM _credentials c WHERE c.username = u.username AND c.user <> u.id) THEN NULL \
             ELSE u.username END, \
             NULL, 0, ?2 FROM users u WHERE u.id = ?1 \
             ON CONFLICT (user) DO UPDATE SET lost_method_at = excluded.lost_method_at",
            params![user, now],
        )?;
        // As in R14: the sign-in method is gone, so the push devices go with the sessions.
        tx.execute("DELETE FROM _push_devices WHERE user = ?1", [user])?;
        ended.extend(auth.end_all_in(tx, &UserId::from(user.clone()), "lost_method", now)?);
        mail_tokens::revoke_all(tx, user)?;
    }
    Ok((only, ended))
}

impl Auth {
    /// `provider.set` and R52: checks the row; for `oidc` reads the discovery document (spec 20.1), whose issuer must
    /// be the row's and whose algorithms must have one that the server accepts; then stores the row and the event
    /// `provider.changed` in one write. A row needs a secret from one source: the variable of the environment, the
    /// request, or the row as it is.
    ///
    /// # Errors
    ///
    /// `invalid_request`, `forbidden` (a user who is not a superuser), `provider_error`, `storage`.
    pub async fn provider_set(&self, actor: &Actor, args: ProviderArgs) -> AuthResult<Provider> {
        self.provider_set_from(actor, args, &Source::default()).await
    }

    /// [`Auth::provider_set`] with the source of a request.
    ///
    /// # Errors
    ///
    /// As [`Auth::provider_set`].
    pub async fn provider_set_from(&self, actor: &Actor, args: ProviderArgs, source: &Source) -> AuthResult<Provider> {
        superuser_only(actor)?;
        let checked = check(args)?;
        if checked.kind == ProviderKind::Oidc {
            let http = self.provider_http()?;
            // An issuer that the client may not reach (plain HTTP) is the caller's error, before any request (review 32,
            // item 5).
            if !Url::parse(&checked.issuer).is_ok_and(|url| http.allows(&url)) {
                return Err(invalid("issuer must be an https URL"));
            }
            let metadata = discover(&http, &checked.issuer, self.timer.as_ref()).await?;
            if !metadata.id_token_algs.iter().any(|alg| ALGORITHMS.contains(&alg.as_str())) {
                return Err(provider_failed(format!(
                    "{} signs ID tokens with {:?}, and the server accepts only {ALGORITHMS:?}",
                    checked.issuer, metadata.id_token_algs
                )));
            }
        }
        let (auth, actor, source) = (self.arc()?, actor.clone(), source.clone());
        self.blocking(move |service| {
            let refusal = Refusal::default();
            let kept = refusal.clone();
            let now = service.timer.now_ms();
            let env_value = service.settings.provider_secrets.get(&checked.id).cloned();
            let env_secret = env_value.is_some();
            let written = service.db.system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
                let actor = actor_in(tx, &actor, now).map_err(|error| kept.refuse(error))?;
                superuser_only(&actor).map_err(|error| kept.refuse(error))?;
                let Checked { id, kind, name, issuer, client_id, secret, apple, scopes, enabled, force } = checked;
                let existing: Option<Stored> = tx
                    .query_row(
                        "SELECT name, client_secret IS NOT NULL, kind, scopes, enabled, apple, issuer, client_id FROM _oauth_providers \
                         WHERE id = ?1",
                        [&id],
                        |row| {
                            Ok(Stored {
                                name: row.get(0)?,
                                secret: row.get(1)?,
                                kind: row.get(2)?,
                                scopes: row.get(3)?,
                                enabled: row.get(4)?,
                                apple: row.get(5)?,
                                issuer: row.get(6)?,
                                client_id: row.get(7)?,
                            })
                        },
                    )
                    .optional()?;
                if secret.is_none() && !env_secret && !existing.as_ref().is_some_and(|stored| stored.secret) {
                    let variable = crate::settings::AuthSettings::provider_secret_env(&id);
                    return Err(kept.refuse(invalid(format!(
                        "the provider {id} has no client secret: give clientSecret, or set {variable} in the environment"
                    ))));
                }
                // A field that the args leave out keeps its stored value (review 32, item 1): a new secret does not turn
                // a provider on again. A change of the kind takes the defaults of the new kind.
                let same_kind = existing.as_ref().filter(|stored| stored.kind == kind.text());
                let scopes = scopes.or_else(|| same_kind.map(|stored| stored.scopes.clone())).unwrap_or_else(|| default_scopes(kind));
                let apple = apple.or_else(|| same_kind.and_then(|stored| stored.apple.clone()));
                let enabled = enabled.or_else(|| existing.as_ref().map(|stored| stored.enabled)).unwrap_or(true);
                // A disable, or a new issuer or kind (its links are then stale), ends the method of each user whose only
                // sign-in method the provider is: the guard of R53 (review 33, item 1; review 34, item 1). A new client id
                // of a provider that gives each client its own subject is a new issuer (the ruling after Task 36).
                let stale_links = existing.as_ref().is_some_and(|stored| {
                    stored.issuer != issuer
                        || stored.kind != kind.text()
                        || (stored.client_id != client_id && subject_per_client(&stored.issuer, stored.apple.is_some()))
                });
                let ends_method = stale_links || existing.as_ref().is_some_and(|stored| stored.enabled && !enabled);
                let (only, ended) = if ends_method {
                    lose_only_method(&auth, tx, &id, force, now).map_err(|error| match error {
                        Lost::Refused(error) => kept.refuse(error),
                        Lost::Write(error) => error,
                    })?
                } else {
                    (0, Vec::new())
                };
                let name = name.or_else(|| existing.map(|stored| stored.name)).unwrap_or_else(|| id.clone());
                if let Some(apple) = &apple {
                    // Apple sends the code in the query only for the scope `openid` (spec 20.1).
                    if scopes != "openid" {
                        return Err(kept.refuse(invalid("the scope of an Apple provider is openid only")));
                    }
                    // The secret of an Apple row is the team's key: it must sign (the variable of the environment wins).
                    if let Some(key) = env_value.as_ref().or(secret.as_ref()) {
                        let fields: AppleFields = ferrobase_json::from_str(apple).map_err(|error| kept.refuse(storage(error)))?;
                        apple::client_secret(&fields.team_id, &fields.key_id, &client_id, key, now).map_err(|error| kept.refuse(error))?;
                    }
                }
                // A change of a provider ends its open flows (review 32, item 2): a flow keeps the old row's values.
                tx.execute("DELETE FROM _oauth_flows WHERE provider = ?1", [&id])?;
                // Sealed on the writer with the key of this moment (plan Correction 22): a rotation cannot miss it.
                let sealed = match &secret {
                    Some(secret) => Some(
                        auth.master()
                            .wrap_key(WrapLabel::Oauth)
                            .seal(TABLE, id.as_bytes(), secret.as_bytes())
                            .map_err(|error| kept.refuse(error))?,
                    ),
                    None => None,
                };
                tx.execute(
                    "INSERT INTO _oauth_providers (id, kind, name, issuer, client_id, client_secret, apple, scopes, enabled, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                     ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, name = excluded.name, issuer = excluded.issuer, \
                     client_id = excluded.client_id, client_secret = coalesce(excluded.client_secret, client_secret), \
                     apple = excluded.apple, scopes = excluded.scopes, enabled = excluded.enabled, updated_at = excluded.updated_at",
                    params![id, kind.text(), name, issuer, client_id, sealed, apple, scopes, enabled, now],
                )?;
                // A link names the issuer of its provider at the link: after a new issuer or kind (or a new client id of
                // Microsoft or Apple) no link of the provider works, so each goes in this write (review 34, item 1). The
                // guard above has counted their users.
                let removed_links = if stale_links { tx.execute("DELETE FROM _oauth_identities WHERE provider = ?1", [&id])? } else { 0 };
                let detail = json!({"provider": id, "forced": force, "onlyMethod": only, "staleLinks": removed_links});
                note_from(tx, "provider.changed", None, &actor, now, detail, &source)?;
                Ok((Provider { id, kind, name, issuer, client_id, scopes, enabled }, ended))
            });
            let (_, (provider, ended)) = written.map_err(|error| refusal.or(error, storage))?;
            service.after_end(ended);
            Ok(provider)
        })
        .await
    }

    /// `provider.remove` and R53: deletes the row, the identities of the provider and its open flows, with the event
    /// `provider.removed`, in one write. When the provider is the only sign-in method of a user (no password and no
    /// identity of another provider), the remove is refused unless `force` (the ruling after Task 32); with `force`
    /// such a user keeps the account, is marked in `_credentials.lost_method_at`, and so gets a password by the mail
    /// reset (R13).
    ///
    /// # Errors
    ///
    /// `forbidden` (a user who is not a superuser), `not_found`, `invalid_request` (an id of another form),
    /// `last_sign_in_method` (409, with the count of such users, when not `force`), `storage`.
    pub fn provider_remove(&self, actor: &Actor, id: &str, force: bool) -> AuthResult<()> {
        self.provider_remove_from(actor, id, force, &Source::default())
    }

    /// [`Auth::provider_remove`] with the source of a request.
    ///
    /// # Errors
    ///
    /// As [`Auth::provider_remove`].
    pub fn provider_remove_from(&self, actor: &Actor, id: &str, force: bool, source: &Source) -> AuthResult<()> {
        superuser_only(actor)?;
        if !is_provider_id(id) {
            return Err(invalid("the provider id is a-z, then a-z, 0-9 and '_', at most 32 characters"));
        }
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let (actor, id, source, now) = (actor.clone(), id.to_string(), source.clone(), self.timer.now_ms());
        let auth = self.arc()?;
        let (_, ended) = self
            .db
            .system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
                let actor = actor_in(tx, &actor, now).map_err(|error| kept.refuse(error))?;
                superuser_only(&actor).map_err(|error| kept.refuse(error))?;
                let exists: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM _oauth_providers WHERE id = ?1)", [&id], |row| row.get(0))?;
                if !exists {
                    return Err(kept.refuse(not_found()));
                }
                let (only, ended) = lose_only_method(&auth, tx, &id, force, now).map_err(|error| match error {
                    Lost::Refused(error) => kept.refuse(error),
                    Lost::Write(error) => error,
                })?;
                tx.execute("DELETE FROM _oauth_providers WHERE id = ?1", [&id])?;
                let identities = tx.execute("DELETE FROM _oauth_identities WHERE provider = ?1", [&id])?;
                tx.execute("DELETE FROM _oauth_flows WHERE provider = ?1", [&id])?;
                let detail = json!({"provider": id, "identities": identities, "forced": force, "onlyMethod": only});
                note_from(tx, "provider.removed", None, &actor, now, detail, &source)?;
                Ok(ended)
            })
            .map_err(|error| refusal.or(error, storage))?;
        self.after_end(ended);
        Ok(())
    }

    /// Each provider row, in id order, with no secret (R51, `provider.list`).
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn providers(&self) -> AuthResult<Vec<Provider>> {
        let rows = self
            .db
            .auth_read(|conn| {
                conn.prepare(&format!("SELECT {COLUMNS} FROM _oauth_providers ORDER BY id"))?
                    .query_map([], provider_of)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)?;
        rows.into_iter().map(into_provider).collect()
    }

    /// The enabled providers as R1 and R19 show them.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn provider_views(&self) -> AuthResult<Vec<ProviderView>> {
        Ok(self
            .providers()?
            .into_iter()
            .filter(|provider| provider.enabled)
            .map(|provider| ProviderView { id: provider.id, kind: provider.kind.text().to_string(), name: provider.name })
            .collect())
    }

    /// The Apple fields of the provider `id`; `None` for a provider that is not Apple, or no row.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn provider_apple(&self, id: &str) -> AuthResult<Option<AppleFields>> {
        let key = id.to_string();
        let text: Option<Option<String>> = self
            .db
            .auth_read(move |conn| conn.query_row("SELECT apple FROM _oauth_providers WHERE id = ?1", [key], |row| row.get(0)).optional())
            .map_err(storage)?;
        text.flatten().map(|text| ferrobase_json::from_str(&text).map_err(storage)).transpose()
    }

    /// The client secret of the provider `id`: the variable of the environment, else the stored one.
    ///
    /// # Errors
    ///
    /// `not_found` (no row), `not_configured` (no secret from any source), `storage` (a sealed value that does not
    /// open).
    pub fn provider_secret(&self, id: &str) -> AuthResult<Zeroizing<String>> {
        let key = id.to_string();
        let row: Option<Option<Vec<u8>>> = self
            .db
            .auth_read(move |conn| {
                conn.query_row("SELECT client_secret FROM _oauth_providers WHERE id = ?1", [key], |row| row.get(0)).optional()
            })
            .map_err(storage)?;
        let Some(sealed) = row else { return Err(not_found()) };
        if let Some(secret) = self.settings.provider_secrets.get(id) {
            return Ok(secret.clone());
        }
        let Some(sealed) = sealed else {
            return Err(AuthError::new("not_configured", 503, "the provider has no client secret"));
        };
        let plain = self.master().wrap_key(WrapLabel::Oauth).open(TABLE, id.as_bytes(), &sealed)?;
        let text = String::from_utf8(plain.to_vec()).map_err(|_| AuthError::storage("a stored client secret is not text"))?;
        Ok(Zeroizing::new(text))
    }
}

/// `forbidden` for a user who is not a superuser, `not_allowed` for a package (plan mail-1b, item M5); the CLI and the
/// server pass.
fn superuser_only(actor: &Actor) -> AuthResult<()> {
    match actor {
        Actor::User { superuser: false, .. } => Err(AuthError::new("forbidden", 403, "only a superuser can change the providers")),
        Actor::Package { .. } => Err(AuthError::new("not_allowed", 403, "a package cannot change the providers")),
        Actor::User { .. } | Actor::Cli { .. } | Actor::System => Ok(()),
    }
}

/// The JSON of `providers` for the answers of R51 and `provider.list`.
///
/// # Errors
///
/// `storage` when a row does not serialize.
pub fn providers_json(providers: &[Provider]) -> AuthResult<Value> {
    Ok(json!({"providers": serde_json::to_value(providers).map_err(storage)?}))
}
