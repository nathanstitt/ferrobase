//! GitHub as a plain OAuth2 provider (spec 20.1): GitHub has no OIDC for user sign-in. The endpoints are fixed. The
//! identity is the numeric `id` of the user-info answer, as decimal text, with the fixed issuer `https://github.com`;
//! never `login`, which a person can change. The access token serves the one user-info call and is stored nowhere.
//! No email of the answer is read (D25).
use serde_json::Value;
use zeroize::Zeroizing;

use super::{
    client::ProviderHttp,
    flow::{CallbackQuery, FlowRow, IdentityFuture, IdentitySource, ProviderIdentity, s256},
    provider_failed,
    providers::GITHUB_ISSUER,
};
use crate::AuthResult;

/// The fixed authorization endpoint of GitHub.
pub const AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";

/// The fixed token endpoint of GitHub.
pub const TOKEN_URL: &str = "https://github.com/login/oauth/access_token";

/// The fixed user-info endpoint of GitHub.
pub const USER_URL: &str = "https://api.github.com/user";

/// The three endpoints of GitHub. A server uses [`GithubEndpoints::default`]; only the tests point them at the test
/// provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubEndpoints {
    /// The authorization endpoint.
    pub authorize: String,
    /// The token endpoint.
    pub token: String,
    /// The user-info endpoint.
    pub user: String,
}

impl Default for GithubEndpoints {
    fn default() -> GithubEndpoints {
        GithubEndpoints { authorize: AUTHORIZE_URL.to_string(), token: TOKEN_URL.to_string(), user: USER_URL.to_string() }
    }
}

/// A `github` provider (spec 20.1), with its client secret.
pub struct GitHub {
    endpoints: GithubEndpoints,
    secret: Zeroizing<String>,
    redirect_uri: String,
}

impl GitHub {
    /// The source of a `github` provider with `endpoints`, the client secret `secret` and the one redirect URI.
    #[must_use]
    pub fn new(endpoints: GithubEndpoints, secret: Zeroizing<String>, redirect_uri: String) -> GitHub {
        GitHub { endpoints, secret, redirect_uri }
    }
}

/// The subject of a user-info answer: its numeric `id` (a positive integer of JSON), as decimal text.
fn subject_of(user: &Value) -> Option<String> {
    user.get("id").and_then(Value::as_u64).filter(|id| *id > 0).map(|id| id.to_string())
}

impl IdentitySource for GitHub {
    fn authorize_url(&self, flow: &FlowRow, redirect_uri: &str) -> AuthResult<String> {
        let mut url = url::Url::parse(&self.endpoints.authorize)
            .map_err(|error| provider_failed(format!("the GitHub authorize URL is not a URL: {error}")))?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &flow.provider.client_id)
                .append_pair("redirect_uri", redirect_uri);
            // The server asks for no scope by default; GitHub's user-info call needs none.
            if !flow.provider.scopes.is_empty() {
                query.append_pair("scope", &flow.provider.scopes);
            }
            // No nonce: GitHub gives no ID token.
            query
                .append_pair("state", &flow.state)
                .append_pair("code_challenge", &s256(&flow.verifier))
                .append_pair("code_challenge_method", "S256");
        }
        Ok(url.to_string())
    }

    fn identity<'a>(&'a self, http: &'a ProviderHttp, flow: &'a FlowRow, query: &'a CallbackQuery, _now: i64) -> IdentityFuture<'a> {
        Box::pin(async move {
            // GitHub sends no `iss`; one that it sends must be its issuer (RFC 9207).
            if let Some(iss) = &query.iss
                && iss != GITHUB_ISSUER
            {
                return Err(provider_failed(format!("the redirect names the issuer {iss:?}, not {GITHUB_ISSUER:?}")));
            }
            let code = query.code.as_deref().filter(|code| !code.is_empty()).ok_or_else(|| provider_failed("the redirect has no code"))?;
            let token_url = http.checked_url(&self.endpoints.token)?;
            let form: Vec<(&str, &str)> = vec![
                ("grant_type", "authorization_code"),
                ("client_id", &flow.provider.client_id),
                ("client_secret", &self.secret),
                ("code", code),
                ("redirect_uri", &self.redirect_uri),
                ("code_verifier", &flow.verifier),
            ];
            let answer = http.post_form(&token_url, &form, None).await?;
            // GitHub answers a refusal with 200 and `error`; the error name is not a secret.
            let Some(token) = answer.get("access_token").and_then(Value::as_str).filter(|token| !token.is_empty()) else {
                let error = answer.get("error").and_then(Value::as_str).unwrap_or("no access_token");
                return Err(provider_failed(format!("the token answer of GitHub has no access token: {error}")));
            };
            let token = Zeroizing::new(token.to_string());
            drop(answer);
            let user_url = http.checked_url(&self.endpoints.user)?;
            let user = http.get_json_bearer(&user_url, &token).await?;
            let subject = subject_of(&user).ok_or_else(|| provider_failed("the user-info answer of GitHub has no numeric id"))?;
            Ok(ProviderIdentity { issuer: GITHUB_ISSUER.to_string(), subject })
        })
    }
}
