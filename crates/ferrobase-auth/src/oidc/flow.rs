//! The provider flow (spec 20.2, 20.3; R34 to R38). R34 makes a flow row with a `state`, a `nonce` and a PKCE verifier
//! of the server (sealed with the master key's sub-key `ferrobase/1/wrap/oauth`), and the S256 challenge of the client.
//! R35 sets the flow cookie and sends the browser to the provider. R36 checks the redirect of the provider (the row of
//! `state`, the cookie of the same browser, RFC 9207 `iss`), reads the identity, and gives the app a one-time code after
//! `#`. R37 takes the code with the client's verifier: a sign-in (then the MFA rule of spec 19.1), an invite accept, a
//! link, or a new proof. A user is found and linked by the issuer and the subject only (D25); no email claim finds a
//! user, and a provider never makes one.
use std::{fmt, future::Future, pin::Pin, sync::Arc};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{Clock, Op, Row, UserId, Value as DataValue, WriteError};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use super::{
    apple,
    client::ProviderHttp,
    discovery::{Metadata, discover, jwks},
    github::GitHub,
    id_token::{Expected, verify},
    provider_failed,
    providers::{Provider, ProviderKind, is_provider_id},
};
use crate::{
    AuthError, AuthResult,
    account::{IdentityView, check_name},
    events::{EventFields, Source, record_in},
    links::Template,
    mail_tokens::{self, MailTokenKind},
    manage::Refusal,
    mfa::SecondFactor,
    random,
    secrets::WrapLabel,
    service::{Auth, Caller, Request, SignedIn},
    sessions::{source_of, storage, user_row},
    stepup::{FirstFactor, Proof, ReauthProof},
};

/// The flow cookie of R35 (spec 20.3).
pub const FLOW_COOKIE: &str = "__Host-fb_oauth";

/// The path of R35 and R36 below the public URL.
const GO_PATH: &str = "/api/auth/oauth/go";
const CALLBACK_PATH: &str = "/api/auth/oauth/callback";

/// The life of a flow row (10 minutes) and of the one-time code of R36 (60 seconds), in milliseconds.
const FLOW_MS: i64 = 10 * 60 * 1000;
const CODE_MS: i64 = 60 * 1000;

/// The prefix of the one-time code of R36 (spec 7).
const CODE_PREFIX: &str = "fb_code_";

/// The table of the flows.
const TABLE: &str = "_oauth_flows";

/// The most bytes of the code that a provider sends to R36.
const PROVIDER_CODE_BYTES: usize = 2048;

/// The mark of a flow whose R36 runs: its `result` before the identity is known.
const CLAIMED: &str = "{}";

/// The purpose of a flow (spec 20.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowPurpose {
    /// A sign-in of a linked user.
    SignIn,
    /// A link of a new identity to the signed-in user (with step-up).
    Link,
    /// The accept of an invite.
    Invite,
    /// A new proof of the signed-in user (spec 19.3).
    Reauth,
}

impl FlowPurpose {
    /// The text of the purpose in the row.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            FlowPurpose::SignIn => "sign_in",
            FlowPurpose::Link => "link",
            FlowPurpose::Invite => "invite",
            FlowPurpose::Reauth => "reauth",
        }
    }

    fn of(text: &str) -> AuthResult<FlowPurpose> {
        match text {
            "sign_in" => Ok(FlowPurpose::SignIn),
            "link" => Ok(FlowPurpose::Link),
            "invite" => Ok(FlowPurpose::Invite),
            "reauth" => Ok(FlowPurpose::Reauth),
            _ => Err(AuthError::storage("a flow row has an unknown purpose")),
        }
    }
}

fn secret_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Zeroizing<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(|text| text.map(Zeroizing::new))
}

/// The body of R34.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OauthStart {
    /// The provider id.
    pub provider: String,
    /// What the flow is for.
    pub purpose: FlowPurpose,
    /// The S256 value of the client's PKCE verifier: 43 characters of base64url.
    pub client_challenge: String,
    /// True for a native app: R36 returns to `auth.urls.oauthReturnNative`.
    #[serde(default)]
    pub native: bool,
    /// The invite token, for the purpose `invite` only.
    #[serde(default, deserialize_with = "secret_text")]
    pub invite_token: Option<Zeroizing<String>>,
}

impl fmt::Debug for OauthStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OauthStart").field("provider", &self.provider).field("purpose", &self.purpose).finish_non_exhaustive()
    }
}

/// The query of R36, as the provider sends it.
#[derive(Default)]
pub struct CallbackQuery {
    /// The code of the provider.
    pub code: Option<Zeroizing<String>>,
    /// The `state` of the flow.
    pub state: Option<String>,
    /// The issuer of the answer (RFC 9207).
    pub iss: Option<String>,
    /// An error of the provider.
    pub error: Option<String>,
}

impl fmt::Debug for CallbackQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallbackQuery").field("iss", &self.iss).field("error", &self.error).finish_non_exhaustive()
    }
}

impl CallbackQuery {
    /// The query text of R36. A name given two times leaves the query with no `state`, so it fails.
    #[must_use]
    pub fn parse(query: Option<&str>) -> CallbackQuery {
        let mut parsed = CallbackQuery::default();
        let mut twice = false;
        for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
            let slot = match key.as_ref() {
                "code" => {
                    twice |= parsed.code.is_some();
                    parsed.code = Some(Zeroizing::new(value.into_owned()));
                    continue;
                }
                "state" => &mut parsed.state,
                "iss" => &mut parsed.iss,
                "error" => &mut parsed.error,
                _ => continue,
            };
            twice |= slot.is_some();
            *slot = Some(value.into_owned());
        }
        if twice {
            parsed.state = None;
        }
        parsed
    }
}

/// A flow at R35 or R36: its row, with the open verifier, and its provider.
pub struct FlowRow {
    /// The `state` (the flow id of R35).
    pub state: Zeroizing<String>,
    /// The provider row.
    pub provider: Provider,
    /// What the flow is for.
    pub purpose: FlowPurpose,
    /// The user of a `link` or `reauth` flow.
    pub user: Option<String>,
    /// The nonce of the ID token.
    pub nonce: String,
    /// The server's PKCE verifier.
    pub verifier: Zeroizing<String>,
    /// True for a native flow.
    pub native: bool,
}

impl fmt::Debug for FlowRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlowRow").field("provider", &self.provider.id).field("purpose", &self.purpose).finish_non_exhaustive()
    }
}

/// An identity at a provider (spec 20.2): the pair that links a user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderIdentity {
    /// The issuer.
    pub issuer: String,
    /// The subject.
    pub subject: String,
}

/// The answer of R37.
#[derive(Debug, Clone)]
pub enum Exchanged {
    /// `sign_in`, `invite`: a session, or a pending step.
    SignedIn(SignedIn),
    /// `link`: the new link.
    Linked(IdentityView),
    /// `reauth`: the new proof.
    Proved(Proof),
}

/// The future of [`IdentitySource::identity`].
pub type IdentityFuture<'a> = Pin<Box<dyn Future<Output = AuthResult<ProviderIdentity>> + Send + 'a>>;

/// The code of one kind of provider: where the browser goes, and how the redirect gives an identity: [`Oidc`], and
/// [`GitHub`].
pub trait IdentitySource: Send + Sync {
    /// The URL of the provider for `flow`, with `redirect_uri`.
    ///
    /// # Errors
    ///
    /// `provider_error`.
    fn authorize_url(&self, flow: &FlowRow, redirect_uri: &str) -> AuthResult<String>;

    /// The identity of the redirect `query` of `flow`, at the time `now` (milliseconds).
    fn identity<'a>(&'a self, http: &'a ProviderHttp, flow: &'a FlowRow, query: &'a CallbackQuery, now: i64) -> IdentityFuture<'a>;
}

/// A generic OIDC provider (spec 20.1), with its discovery document and its client secret.
pub struct Oidc {
    metadata: Arc<Metadata>,
    secret: Zeroizing<String>,
    redirect_uri: String,
}

/// A clock at one time, for the key set cache of one check.
struct At(i64);

impl Clock for At {
    fn now_ms(&self) -> i64 {
        self.0
    }

    /// The time of this clock does not move: a time at or before it has come, a later one never comes.
    fn sleep_until(&self, at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        if at_ms <= self.0 { Box::pin(std::future::ready(())) } else { Box::pin(std::future::pending()) }
    }
}

/// The base64url of the SHA-256 of `text`: the S256 challenge of a PKCE verifier (RFC 7636).
pub(crate) fn s256(text: &str) -> String {
    BASE64URL_NOPAD.encode(&random::sha256(text))
}

/// The `kid` of the header of a JWT, if it has one.
fn kid_of(token: &str) -> Option<String> {
    let header = token.split('.').next()?;
    let bytes = BASE64URL_NOPAD.decode(header.as_bytes()).ok()?;
    let value: Value = ferrobase_json::from_slice(&bytes).ok()?;
    value.get("kid")?.as_str().map(ToString::to_string)
}

impl IdentitySource for Oidc {
    fn authorize_url(&self, flow: &FlowRow, redirect_uri: &str) -> AuthResult<String> {
        let mut url = self.metadata.authorization_endpoint.clone();
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &flow.provider.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", &flow.provider.scopes)
            .append_pair("state", &flow.state)
            .append_pair("nonce", &flow.nonce)
            .append_pair("code_challenge", &s256(&flow.verifier))
            .append_pair("code_challenge_method", "S256");
        Ok(url.to_string())
    }

    fn identity<'a>(&'a self, http: &'a ProviderHttp, flow: &'a FlowRow, query: &'a CallbackQuery, now: i64) -> IdentityFuture<'a> {
        Box::pin(async move {
            let issuer = flow.provider.issuer.as_str();
            // RFC 9207, the mix-up defence: an `iss` must be the issuer, and a provider that says it sends one must.
            match (&query.iss, self.metadata.iss_parameter) {
                (Some(iss), _) if iss != issuer => {
                    return Err(provider_failed(format!("the redirect names the issuer {iss:?}, not {issuer:?}")));
                }
                (None, true) => {
                    return Err(provider_failed(format!("the redirect of {issuer} has no iss, and its metadata says it sends one")));
                }
                _ => {}
            }
            let code = query.code.as_deref().filter(|code| !code.is_empty()).ok_or_else(|| provider_failed("the redirect has no code"))?;
            let methods = &self.metadata.token_auth_methods;
            let basic = methods.iter().any(|method| method == "client_secret_basic");
            if !basic && !methods.iter().any(|method| method == "client_secret_post") {
                return Err(provider_failed(format!("{issuer} takes neither client_secret_basic nor client_secret_post: {methods:?}")));
            }
            let mut form: Vec<(&str, &str)> = vec![
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &self.redirect_uri),
                ("code_verifier", &flow.verifier),
            ];
            if !basic {
                form.push(("client_id", &flow.provider.client_id));
                form.push(("client_secret", &self.secret));
            }
            let credentials = basic.then_some((flow.provider.client_id.as_str(), self.secret.as_str()));
            let answer = http.post_form(&self.metadata.token_endpoint, &form, credentials).await?;
            let token = answer
                .get("id_token")
                .and_then(Value::as_str)
                .ok_or_else(|| provider_failed(format!("the token answer of {issuer} has no id_token")))?;
            let keys = jwks(http, &self.metadata, kid_of(token).as_deref(), &At(now)).await?;
            let expected =
                Expected { issuer, client_id: &flow.provider.client_id, nonce: &flow.nonce, now, algs: &self.metadata.id_token_algs };
            let subject = verify(token, &keys, &expected)
                .map_err(|fault| provider_failed(format!("the ID token of {issuer} failed the check {}", fault.check())))?;
            Ok(ProviderIdentity { issuer: issuer.to_string(), subject })
        })
    }
}

/// The id of a link (R6, R38): 16 bytes of the SHA-256 of the issuer and the subject, in base64url (22 characters).
#[must_use]
pub fn identity_id(issuer: &str, subject: &str) -> String {
    let mut text = String::with_capacity(issuer.len() + subject.len() + 1);
    text.push_str(issuer);
    text.push('\n');
    text.push_str(subject);
    BASE64URL_NOPAD.encode(&random::sha256(&text)[..16])
}

/// True for 43 characters of base64url: a `state`, a challenge, a flow id.
fn is_b64_43(text: &str) -> bool {
    text.len() == 43 && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn invalid(message: &str) -> AuthError {
    AuthError::new("invalid_request", 400, message.to_string())
}

/// `invalid_token` (400) of a flow or a code that is wrong, used or expired (spec 11.3).
fn invalid_code() -> AuthError {
    AuthError::new("invalid_token", 400, "the code of the provider flow is wrong, used or expired")
}

fn no_bearer() -> AuthError {
    AuthError::new("invalid_token", 401, "this purpose needs the bearer of a signed-in user")
}

fn not_found() -> AuthError {
    AuthError::new("not_found", 404, "there is no such provider")
}

fn identity_in_use() -> AuthError {
    AuthError::new("identity_in_use", 409, "another user has this identity of the provider")
}

/// The return URL of `template` with no fragment: each return of R36 is this text, then `#code=` or `#error=`.
fn return_base(template: &Template) -> &str {
    template.as_str().split_once('#').map_or(template.as_str(), |(base, _)| base)
}

/// The return URL of `template` with `#error=<code>` in place of its fragment.
fn error_url(template: &Template, code: &str) -> String {
    format!("{}#error={code}", return_base(template))
}

/// The provider row `id` when it is enabled.
fn enabled_provider(conn: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<Provider>> {
    let row: Option<(String, String, String, String, String, String)> = conn
        .query_row("SELECT id, kind, name, issuer, client_id, scopes FROM _oauth_providers WHERE id = ?1 AND enabled = 1", [id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
        })
        .optional()?;
    Ok(row.map(|(id, kind, name, issuer, client_id, scopes)| Provider {
        id,
        kind: if kind == "github" { ProviderKind::Github } else { ProviderKind::Oidc },
        name,
        issuer,
        client_id,
        scopes,
        enabled: true,
    }))
}

/// The row of `state_hash` that is open at `now`, with its verifier opened by `open`: the provider row (enabled), the
/// purpose, the user, the nonce, the verifier, the native flag.
fn flow_in(
    tx: &Transaction<'_>,
    state: &str,
    now: i64,
    open: impl FnOnce(&[u8], &[u8]) -> AuthResult<Zeroizing<Vec<u8>>>,
) -> Result<Option<FlowRow>, WriteError> {
    /// The provider, the purpose, the user, the nonce, the sealed verifier and the native flag of a row.
    type Found = (String, String, Option<String>, String, Vec<u8>, bool);
    let state_hash = random::sha256(state);
    let row: Option<Found> = tx
        .query_row(
            "SELECT provider, purpose, user, nonce, verifier, native FROM _oauth_flows WHERE state_hash = ?1 AND expires_at > ?2",
            params![state_hash.as_slice(), now],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .optional()?;
    let Some((provider, purpose, user, nonce, sealed, native)) = row else { return Ok(None) };
    let Some(provider) = enabled_provider(tx, &provider)? else { return Ok(None) };
    let plain = open(state_hash.as_slice(), &sealed).map_err(|error| WriteError::Storage(error.message))?;
    let verifier =
        Zeroizing::new(String::from_utf8(plain.to_vec()).map_err(|_| WriteError::Storage("a flow verifier is not text".into()))?);
    let purpose = FlowPurpose::of(&purpose).map_err(|error| WriteError::Storage(error.message))?;
    Ok(Some(FlowRow { state: Zeroizing::new(state.to_string()), provider, purpose, user, nonce, verifier, native }))
}

/// What R37 took out of its flow row.
struct Taken {
    provider: String,
    purpose: FlowPurpose,
    user: Option<String>,
    invite_hash: Option<Vec<u8>>,
    challenge: String,
    identity: ProviderIdentity,
}

impl Auth {
    /// The return template of a flow: `auth.urls.oauthReturnNative` for a native flow, else `auth.urls.oauthReturn`.
    fn return_template(&self, native: bool) -> Option<&Template> {
        if native { self.settings.urls.oauth_return_native.as_ref() } else { self.settings.urls.oauth_return.as_ref() }
    }

    /// The return URL of a flow with no fragment (`returnTo` of R34): the client checks that the URL that it gets back
    /// starts with this text and a `#` before it takes its verifier (review 36, item 1). `None` with no template.
    #[must_use]
    pub fn oauth_return_to(&self, native: bool) -> Option<String> {
        self.return_template(native).map(|template| return_base(template).to_string())
    }

    /// The redirect URI of each flow: the public URL and the path of R36 (spec 20.3).
    fn redirect_uri(&self) -> String {
        format!("{}{CALLBACK_PATH}", self.settings.public_origin())
    }

    /// The code of the kind of `provider`, with its discovery document and its client secret.
    async fn source_for(&self, provider: &Provider) -> AuthResult<Box<dyn IdentitySource>> {
        match provider.kind {
            ProviderKind::Oidc => {
                let http = self.provider_http()?;
                let metadata = discover(&http, &provider.issuer, self.timer.as_ref()).await?;
                let id = provider.id.clone();
                let (secret, apple) = self.blocking(move |auth| Ok((auth.provider_secret(&id)?, auth.provider_apple(&id)?))).await?;
                // Apple: the stored secret is the team's key, and the client secret is a JWT signed with it (spec 20.1).
                let secret = match apple {
                    Some(fields) => {
                        apple::client_secret(&fields.team_id, &fields.key_id, &provider.client_id, &secret, self.timer.now_ms())
                            .map_err(|_| provider_failed(format!("the key of the Apple provider {} does not sign", provider.id)))?
                    }
                    None => secret,
                };
                Ok(Box::new(Oidc { metadata, secret, redirect_uri: self.redirect_uri() }))
            }
            ProviderKind::Github => {
                let http = self.provider_http()?;
                let id = provider.id.clone();
                let secret = self.blocking(move |auth| auth.provider_secret(&id)).await?;
                Ok(Box::new(GitHub::new(http.github().clone(), secret, self.redirect_uri())))
            }
        }
    }

    /// R34 (spec 20.3): a new flow row of 10 minutes for the enabled provider `args.provider`, and the URL of R35. A
    /// `link` or `reauth` flow holds the caller's user (the route checks step-up for `link`); an `invite` flow holds the
    /// hash of the invite token, which must be valid now.
    ///
    /// # Errors
    ///
    /// `invalid_request`, `invalid_token` (the invite; 401 with no caller for `link` and `reauth`), `not_found` (the
    /// provider), `not_configured` (no return template), `not_allowed`, `user_disabled`, `storage`.
    pub fn oauth_start(&self, caller: Option<&Caller>, args: OauthStart) -> AuthResult<String> {
        let OauthStart { provider, purpose, client_challenge, native, invite_token } = args;
        if !is_provider_id(&provider) {
            return Err(invalid("provider is a provider id: a-z, then a-z, 0-9 and '_', at most 32 characters"));
        }
        if !is_b64_43(&client_challenge) {
            return Err(invalid("clientChallenge is the S256 value of a PKCE verifier: 43 characters of base64url"));
        }
        let invite_hash = match (purpose, invite_token) {
            (FlowPurpose::Invite, Some(token)) => {
                mail_tokens::peek(self, MailTokenKind::Invite, &token)?;
                Some(random::sha256(&token))
            }
            (FlowPurpose::Invite, None) => return Err(invalid("the purpose invite needs inviteToken")),
            (_, Some(_)) => return Err(invalid("inviteToken is for the purpose invite only")),
            (_, None) => None,
        };
        if self.return_template(native).is_none() {
            return Err(AuthError::new("not_configured", 503, "the app set no return URL template of the provider flow (auth.urls)"));
        }
        let user = match purpose {
            FlowPurpose::Link | FlowPurpose::Reauth => {
                let caller = caller.ok_or_else(no_bearer)?;
                if caller.kind != SessionKind::User {
                    return Err(AuthError::new("not_allowed", 403, "this kind of session cannot start this flow"));
                }
                Some(caller.user.to_string())
            }
            FlowPurpose::SignIn | FlowPurpose::Invite => None,
        };
        let (state, nonce, verifier) = (random::token("")?, random::token("")?, random::token("")?);
        let state_hash = random::sha256(&state);
        let now = self.timer.now_ms();
        let auth = self.arc()?;
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let nonce_text = nonce.to_string();
        self.db
            .system_write(Vec::new(), move |tx| {
                if enabled_provider(tx, &provider)?.is_none() {
                    return Err(kept.refuse(not_found()));
                }
                if let Some(user) = &user {
                    match user_row(tx, user)? {
                        None => return Err(kept.refuse(AuthError::new("session_ended", 401, "the session ended"))),
                        Some((_, true)) => return Err(kept.refuse(AuthError::new("user_disabled", 403, "the user is disabled"))),
                        Some(_) => {}
                    }
                }
                // Sealed on the writer with the key of this moment (plan Correction 22): a rotation cannot miss it.
                let sealed = auth
                    .master()
                    .wrap_key(WrapLabel::Oauth)
                    .seal(TABLE, state_hash.as_slice(), verifier.as_bytes())
                    .map_err(|error| kept.refuse(error))?;
                tx.execute(
                    "INSERT INTO _oauth_flows (state_hash, provider, purpose, user, invite_hash, nonce, verifier, browser_hash, \
                     client_challenge, native, code_hash, result, expires_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, NULL, NULL, ?10)",
                    params![
                        state_hash.as_slice(),
                        provider,
                        purpose.text(),
                        user,
                        invite_hash.map(Vec::from),
                        nonce_text,
                        sealed,
                        client_challenge,
                        native,
                        now.saturating_add(FLOW_MS)
                    ],
                )?;
                Ok(())
            })
            .map_err(|error| refusal.or(error, storage))?;
        Ok(format!("{}{GO_PATH}?flow={}", self.settings.public_origin(), state.as_str()))
    }

    /// R35 (spec 20.3): the URL of the provider for the flow `flow` (its `state`), and the `Set-Cookie` line of the
    /// flow cookie, whose hash the row keeps. A flow passes R35 one time.
    ///
    /// # Errors
    ///
    /// `invalid_request` (an unknown, used or expired flow; a disabled or gone provider), `provider_error`,
    /// `not_configured`, `storage`. The route answers each as 400 plain text.
    pub async fn oauth_go(&self, flow: &str) -> AuthResult<(String, String)> {
        let refused = || invalid("the flow is unknown, used or expired");
        if !is_b64_43(flow) {
            return Err(refused());
        }
        let (state, now) = (flow.to_string(), self.timer.now_ms());
        let provider: Option<Provider> = self
            .db
            .auth_read({
                let state_hash = random::sha256(&state);
                move |conn| {
                    let provider: Option<String> = conn
                        .query_row(
                            "SELECT provider FROM _oauth_flows WHERE state_hash = ?1 AND expires_at > ?2 AND browser_hash IS NULL",
                            params![state_hash.as_slice(), now],
                            |row| row.get(0),
                        )
                        .optional()?;
                    match provider {
                        Some(id) => enabled_provider(conn, &id),
                        None => Ok(None),
                    }
                }
            })
            .map_err(storage)?;
        let provider = provider.ok_or_else(refused)?;
        // The document is read before the flow is used, so a failed read leaves the flow for another try.
        let source = self.source_for(&provider).await?;
        let cookie = random::token("")?;
        let browser_hash = random::sha256(&cookie);
        let auth = self.arc()?;
        let (_, row) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let state_hash = random::sha256(&state);
                let set = tx.execute(
                    "UPDATE _oauth_flows SET browser_hash = ?1 WHERE state_hash = ?2 AND browser_hash IS NULL AND expires_at > ?3",
                    params![browser_hash.as_slice(), state_hash.as_slice(), now],
                )?;
                if set == 0 {
                    return Ok(None);
                }
                let master = auth.master();
                flow_in(tx, &state, now, |row, sealed| master.wrap_key(WrapLabel::Oauth).open(TABLE, row, sealed))
            })
            .map_err(storage)?;
        let row = row.ok_or_else(refused)?;
        let url = source.authorize_url(&row, &self.redirect_uri())?;
        let set_cookie = format!("{FLOW_COOKIE}={}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=600", cookie.as_str());
        Ok((url, set_cookie))
    }

    /// R36 (spec 20.3): the return URL of the app. With a row of `state`, the flow cookie of the same browser, no error
    /// of the provider and a right `iss`, the server reads the identity (the token request and the checks of the ID
    /// token), stores it, and returns `#code=<a one-time code of 60 s>`; else `#error=<code>`. A failure after the cookie
    /// check ends the flow.
    ///
    /// # Errors
    ///
    /// `not_configured` when the app set no return template at all; each other failure is in the fragment.
    pub async fn oauth_callback(&self, query: &CallbackQuery, flow_cookie: Option<&str>) -> AuthResult<String> {
        let fallback = self
            .return_template(false)
            .or_else(|| self.return_template(true))
            .cloned()
            .ok_or_else(|| AuthError::new("not_configured", 503, "the app set no return URL template of the provider flow"))?;
        let Some(state) = query.state.clone().filter(|state| is_b64_43(state)) else {
            return Ok(error_url(&fallback, "invalid_token"));
        };
        if query.code.as_ref().is_some_and(|code| code.len() > PROVIDER_CODE_BYTES) {
            return Ok(error_url(&fallback, "invalid_token"));
        }
        let (now, state_hash) = (self.timer.now_ms(), random::sha256(&state));
        let found: Option<(bool, Option<Vec<u8>>)> = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT native, browser_hash FROM _oauth_flows WHERE state_hash = ?1 AND expires_at > ?2",
                    params![state_hash.as_slice(), now],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
            })
            .map_err(storage)?;
        let Some((native, browser_hash)) = found else { return Ok(error_url(&fallback, "invalid_token")) };
        let template = self.return_template(native).cloned().unwrap_or(fallback);
        // The flow cookie of the browser that passed R35. Another browser's request leaves the flow as it is.
        let same_browser = match (flow_cookie, &browser_hash) {
            (Some(cookie), Some(hash)) => bool::from(random::sha256(cookie).as_slice().ct_eq(hash.as_slice())),
            _ => false,
        };
        let Some(browser_hash) = browser_hash.filter(|_| same_browser) else { return Ok(error_url(&template, "invalid_token")) };
        let auth = self.arc()?;
        let claimed_state = state.clone();
        let (_, row) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let state_hash = random::sha256(&claimed_state);
                let set = tx.execute(
                    "UPDATE _oauth_flows SET result = ?1 WHERE state_hash = ?2 AND browser_hash = ?3 AND result IS NULL \
                     AND code_hash IS NULL AND expires_at > ?4",
                    params![CLAIMED, state_hash.as_slice(), browser_hash, now],
                )?;
                if set == 0 {
                    return Ok(None);
                }
                let master = auth.master();
                flow_in(tx, &claimed_state, now, |row, sealed| master.wrap_key(WrapLabel::Oauth).open(TABLE, row, sealed))
            })
            .map_err(storage)?;
        let Some(row) = row else { return Ok(error_url(&template, "invalid_token")) };
        let identity = async {
            if query.error.is_some() {
                return Err(provider_failed(format!("{} answered the flow with an error", row.provider.issuer)));
            }
            let source = self.source_for(&row.provider).await?;
            let http = self.provider_http()?;
            source.identity(&http, &row, query, self.timer.now_ms()).await
        }
        .await;
        let ended = |auth: &Auth, state: &str| {
            let state_hash = random::sha256(state);
            let deleted = auth.db.system_write(Vec::new(), move |tx| {
                tx.execute("DELETE FROM _oauth_flows WHERE state_hash = ?1", [state_hash.as_slice()])?;
                Ok(())
            });
            if let Err(error) = deleted {
                tracing::warn!(%error, "a failed provider flow could not be deleted; the trim deletes it at its end");
            }
        };
        let identity = match identity {
            Ok(identity) => identity,
            Err(error) => {
                ended(self, &state);
                let code = if error.code == "invalid_token" { "invalid_token" } else { "provider_error" };
                return Ok(error_url(&template, code));
            }
        };
        let code = random::token(CODE_PREFIX)?;
        let (code_hash, result) = (random::sha256(&code), serde_json::to_string(&identity).map_err(storage)?);
        let now = self.timer.now_ms();
        let (_, stored) = self
            .db
            .system_write(Vec::new(), move |tx| {
                let state_hash = random::sha256(&state);
                Ok(tx.execute(
                    "UPDATE _oauth_flows SET result = ?1, code_hash = ?2, expires_at = ?3 WHERE state_hash = ?4 AND result = ?5",
                    params![result, code_hash.as_slice(), now.saturating_add(CODE_MS), state_hash.as_slice(), CLAIMED],
                )?)
            })
            .map_err(storage)?;
        if stored == 0 {
            return Ok(error_url(&template, "invalid_token"));
        }
        Ok(template.fill(&code))
    }

    /// R37 (spec 20.3): the one-time code of R36 with the client's verifier, whose S256 value must be the flow's
    /// challenge. The code is used by the first try, right or wrong. `sign_in`: the linked user, then the MFA rule of
    /// spec 19.1. `invite`: the invite is used, the identity linked, `name` set, then spec 19.1. `link`: the identity is
    /// linked to the caller, who must be the flow's user. `reauth`: a new proof of the caller (with `second` when the
    /// user has TOTP).
    ///
    /// # Errors
    ///
    /// `insecure_transport`, `invalid_request`, `invalid_token`, `identity_not_linked`, `identity_in_use`,
    /// `user_disabled`, `forbidden`, `invalid_code` (a second factor), `rate_limited`, `storage`.
    pub async fn oauth_exchange(
        &self,
        caller: Option<&Caller>,
        code: &str,
        client_verifier: &str,
        name: Option<&str>,
        second: Option<SecondFactor<'_>>,
        request: &Request<'_>,
    ) -> AuthResult<Exchanged> {
        // With no caller the flow ends in a session (`sign_in`, `invite`): a browser that cannot keep the cookie is
        // refused before the code is used up.
        if caller.is_none() {
            self.secure_transport(request)?;
        }
        let verifier_fits = (43..=128).contains(&client_verifier.len())
            && client_verifier.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'));
        if !verifier_fits {
            return Err(invalid("clientVerifier is a PKCE verifier: 43 to 128 characters of A-Z, a-z, 0-9, '-', '.', '_', '~'"));
        }
        if let Some(name) = name {
            check_name(name)?;
        }
        if !code.starts_with(CODE_PREFIX) {
            return Err(invalid_code());
        }
        let (code_hash, now) = (random::sha256(code), self.timer.now_ms());
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let (_, taken) = self
            .db
            .system_write(Vec::new(), move |tx| {
                type Found = (Vec<u8>, String, String, Option<String>, Option<Vec<u8>>, String, Option<String>);
                let found: Option<Found> = tx
                    .query_row(
                        "SELECT state_hash, provider, purpose, user, invite_hash, client_challenge, result FROM _oauth_flows \
                         WHERE code_hash = ?1 AND expires_at > ?2",
                        params![code_hash.as_slice(), now],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
                    )
                    .optional()?;
                let Some((state_hash, provider, purpose, user, invite_hash, challenge, result)) = found else {
                    return Err(kept.refuse(invalid_code()));
                };
                // One use: the first try ends the flow, whatever it brings.
                tx.execute("DELETE FROM _oauth_flows WHERE state_hash = ?1", [state_hash])?;
                let identity: ProviderIdentity = result
                    .and_then(|text| ferrobase_json::from_str(&text).ok())
                    .ok_or_else(|| kept.refuse(AuthError::storage("a flow with a code has no identity")))?;
                if enabled_provider(tx, &provider)?.is_none() {
                    return Err(kept.refuse(invalid_code()));
                }
                let purpose = FlowPurpose::of(&purpose).map_err(|error| kept.refuse(error))?;
                Ok(Taken { provider, purpose, user, invite_hash, challenge, identity })
            })
            .map_err(|error| refusal.or(error, storage))?;
        if !bool::from(s256(client_verifier).as_bytes().ct_eq(taken.challenge.as_bytes())) {
            return Err(invalid_code());
        }
        let source = source_of(request);
        match taken.purpose {
            FlowPurpose::SignIn => {
                let ProviderIdentity { issuer, subject } = taken.identity;
                let user: Option<String> = self
                    .db
                    .auth_read(move |conn| {
                        conn.query_row("SELECT user FROM _oauth_identities WHERE issuer = ?1 AND subject = ?2", [issuer, subject], |row| {
                            row.get(0)
                        })
                        .optional()
                    })
                    .map_err(storage)?;
                let user =
                    user.ok_or_else(|| AuthError::new("identity_not_linked", 403, "the identity of the provider belongs to no user"))?;
                crate::mfa::after_first_factor(self, &UserId::from(user), &taken.provider, request).map(Exchanged::SignedIn)
            }
            FlowPurpose::Invite => {
                let hash = taken.invite_hash.ok_or_else(|| AuthError::storage("an invite flow has no invite hash"))?;
                let user = self.accept_with_provider(&hash, &taken.provider, taken.identity, name, &source)?;
                crate::mfa::after_first_factor(self, &UserId::from(user), "invite", request).map(Exchanged::SignedIn)
            }
            FlowPurpose::Link => {
                let caller = Self::flow_caller(caller, taken.user.as_deref())?;
                self.link_identity(caller, &taken.provider, taken.identity, &source).map(Exchanged::Linked)
            }
            FlowPurpose::Reauth => {
                let caller = Self::flow_caller(caller, taken.user.as_deref())?;
                let first = FirstFactor::Provider { issuer: &taken.identity.issuer, subject: &taken.identity.subject };
                self.reauth(caller, ReauthProof { first, second }, request).await.map(Exchanged::Proved)
            }
        }
    }

    /// The caller of a `link` or `reauth` exchange: a bearer of the flow's user (spec 20.3).
    fn flow_caller<'c>(caller: Option<&'c Caller>, user: Option<&str>) -> AuthResult<&'c Caller> {
        let caller = caller.ok_or_else(no_bearer)?;
        if caller.kind != SessionKind::User || Some(caller.user.as_str()) != user {
            return Err(AuthError::new("forbidden", 403, "the flow belongs to another user"));
        }
        Ok(caller)
    }

    /// The link of `identity` of `provider` to the caller's user, with the event `identity.linked`. A link that the
    /// user has already is given back as it is.
    fn link_identity(&self, caller: &Caller, provider: &str, identity: ProviderIdentity, source: &Source) -> AuthResult<IdentityView> {
        let (now, refusal) = (self.timer.now_ms(), Refusal::default());
        let (kept, user, session, provider, source) =
            (refusal.clone(), caller.user.to_string(), caller.session.clone(), provider.to_string(), source.clone());
        let (_, view) = self
            .db
            .system_write(Vec::new(), move |tx| {
                match user_row(tx, &user)? {
                    None => return Err(kept.refuse(AuthError::new("session_ended", 401, "the session ended"))),
                    Some((_, true)) => return Err(kept.refuse(AuthError::new("user_disabled", 403, "the user is disabled"))),
                    Some(_) => {}
                }
                if let Some(view) = insert_identity(tx, &identity, &provider, &user, now).map_err(|error| kept.refuse(error))? {
                    return Ok(view);
                }
                let fields = EventFields {
                    at: now,
                    user: Some(&user),
                    actor: None,
                    session: Some(&session),
                    api_token: None,
                    source: &source,
                    detail: json!({"provider": provider}),
                };
                record_in(tx, "identity.linked", fields)?;
                Ok(IdentityView { id: identity_id(&identity.issuer, &identity.subject), provider, created_at: now })
            })
            .map_err(|error| refusal.or(error, storage))?;
        Ok(view)
    }

    /// The accept of the invite whose token hash is `hash` with `identity` (spec 16.1, 20.2): the invite is used, the
    /// identity linked, the name set, in one write with the events `invite.accepted` and `identity.linked`. The user's
    /// id.
    fn accept_with_provider(
        &self,
        hash: &[u8],
        provider: &str,
        identity: ProviderIdentity,
        name: Option<&str>,
        source: &Source,
    ) -> AuthResult<String> {
        let now = self.timer.now_ms();
        let (key, kind) = (hash.to_vec(), MailTokenKind::Invite);
        let row: Option<(String, String)> = self
            .db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT user, sent_to FROM _auth_tokens WHERE hash = ?1 AND kind = ?2 AND expires_at > ?3",
                    params![key, kind.as_str(), now],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
            })
            .map_err(storage)?;
        let (user, sent_to) = row.ok_or_else(mail_tokens::invalid_token)?;
        let view = self.user_view(&user).map_err(|_| mail_tokens::invalid_token())?;
        let verified = !sent_to.is_empty() && view.email.as_deref() == Some(sent_to.as_str());
        let mut set = Row::new();
        if let Some(name) = name {
            set.insert("name".into(), DataValue::Text(name.to_string()));
        }
        if verified {
            set.insert("email_verified".into(), DataValue::Bool(true));
        }
        let ops =
            if set.is_empty() { Vec::new() } else { vec![Op::Update { collection: crate::ops::users()?, id: user.clone().into(), set }] };
        let refusal = Refusal::default();
        let first = {
            let (kept, id) = (refusal.clone(), user.clone());
            move |tx: &Transaction<'_>| match user_row(tx, &id)? {
                None => Err(kept.refuse(mail_tokens::invalid_token())),
                Some((_, true)) => Err(kept.refuse(AuthError::new("user_disabled", 403, "the user is disabled"))),
                Some(_) => Ok(()),
            }
        };
        let (kept, target, provider, source, hash) = (refusal.clone(), user.clone(), provider.to_string(), source.clone(), hash.to_vec());
        self.db
            .system_write_checked(first, ops, move |tx| {
                let used = mail_tokens::consume_hash(tx, MailTokenKind::Invite, &hash, now).map_err(|error| kept.refuse(error))?;
                if used.user != target {
                    return Err(kept.refuse(mail_tokens::invalid_token()));
                }
                if insert_identity(tx, &identity, &provider, &target, now).map_err(|error| kept.refuse(error))?.is_some() {
                    return Err(kept.refuse(identity_in_use()));
                }
                for (event, detail) in [
                    ("invite.accepted", json!({"emailVerified": verified, "provider": provider})),
                    ("identity.linked", json!({"provider": provider})),
                ] {
                    let fields =
                        EventFields { at: now, user: Some(&target), actor: None, session: None, api_token: None, source: &source, detail };
                    record_in(tx, event, fields)?;
                }
                Ok(())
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
        Ok(user)
    }

    /// R38 (spec 20.2): removes the caller's link `id`, with the event `identity.unlinked`. A user with no password
    /// keeps the last link (`last_sign_in_method`).
    ///
    /// # Errors
    ///
    /// `not_found`, `last_sign_in_method` (409), `not_allowed`, `storage`.
    pub fn identity_unlink(&self, caller: &Caller, id: &str) -> AuthResult<()> {
        self.identity_unlink_from(caller, id, &Source::default())
    }

    /// [`Auth::identity_unlink`] with the source of a request.
    ///
    /// # Errors
    ///
    /// As [`Auth::identity_unlink`].
    pub fn identity_unlink_from(&self, caller: &Caller, id: &str, source: &Source) -> AuthResult<()> {
        if caller.kind != SessionKind::User {
            return Err(AuthError::new("not_allowed", 403, "this kind of session cannot remove a link"));
        }
        let (now, refusal) = (self.timer.now_ms(), Refusal::default());
        let (kept, user, session, id, source) =
            (refusal.clone(), caller.user.to_string(), caller.session.clone(), id.to_string(), source.clone());
        self.db
            .system_write(Vec::new(), move |tx| {
                let links: Vec<(String, String, String)> = tx
                    .prepare("SELECT issuer, subject, provider FROM _oauth_identities WHERE user = ?1")?
                    .query_map([&user], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let Some((issuer, subject, provider)) =
                    links.iter().find(|(issuer, subject, _)| identity_id(issuer, subject) == id).cloned()
                else {
                    return Err(kept.refuse(AuthError::new("not_found", 404, "there is no such link")));
                };
                let has_password: bool = tx
                    .query_row("SELECT password IS NOT NULL FROM _credentials WHERE user = ?1", [&user], |row| row.get(0))
                    .optional()?
                    .unwrap_or(false);
                // Only a working link is another sign-in method: its provider is enabled (review 33, item 2), and its
                // issuer is the provider's issuer (review 34, item 1).
                let others: i64 = tx.query_row(
                    "SELECT count(*) FROM _oauth_identities i JOIN _oauth_providers p ON p.id = i.provider \
                     WHERE i.user = ?1 AND p.enabled = 1 AND i.issuer = p.issuer AND NOT (i.issuer = ?2 AND i.subject = ?3)",
                    [&user, &issuer, &subject],
                    |row| row.get(0),
                )?;
                if !has_password && others == 0 {
                    return Err(kept.refuse(AuthError::new(
                        "last_sign_in_method",
                        409,
                        "this link is the last sign-in method of the user: set a password first",
                    )));
                }
                tx.execute("DELETE FROM _oauth_identities WHERE issuer = ?1 AND subject = ?2 AND user = ?3", [&issuer, &subject, &user])?;
                let fields = EventFields {
                    at: now,
                    user: Some(&user),
                    actor: None,
                    session: Some(&session),
                    api_token: None,
                    source: &source,
                    detail: json!({"provider": provider}),
                };
                record_in(tx, "identity.unlinked", fields)
            })
            .map_err(|error| refusal.or(error, storage))?;
        Ok(())
    }
}

/// Links `identity` of `provider` to `user` in `tx`. When the identity is linked already: to `user`, its view (no new
/// row); to another user, `identity_in_use`. `None` when the row was made.
fn insert_identity(
    tx: &Transaction<'_>,
    identity: &ProviderIdentity,
    provider: &str,
    user: &str,
    now: i64,
) -> AuthResult<Option<IdentityView>> {
    let existing: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT user, provider, created_at FROM _oauth_identities WHERE issuer = ?1 AND subject = ?2",
            [&identity.issuer, &identity.subject],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(storage)?;
    match existing {
        Some((owner, provider, created_at)) if owner == user => {
            Ok(Some(IdentityView { id: identity_id(&identity.issuer, &identity.subject), provider, created_at }))
        }
        Some(_) => Err(identity_in_use()),
        None => {
            tx.execute(
                "INSERT INTO _oauth_identities (issuer, subject, provider, user, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![identity.issuer, identity.subject, provider, user, now],
            )
            .map_err(storage)?;
            Ok(None)
        }
    }
}
