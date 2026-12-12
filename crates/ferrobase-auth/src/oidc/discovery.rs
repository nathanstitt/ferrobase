//! OIDC discovery and the keys of a provider (spec 20.3). The document `<issuer>/.well-known/openid-configuration` must
//! name the issuer exactly; it and the key set are kept for 1 hour on the server's clock, and an unknown `kid` reads the
//! key set again at most one time in 5 minutes.
use std::sync::{Arc, PoisonError};

use ferrobase_data::Clock;
use serde::Deserialize;
use url::Url;

use super::{JwkSet, client::ProviderHttp, provider_failed};
use crate::AuthResult;

/// How long a document and a key set are kept.
pub const KEEP_MS: i64 = 60 * 60 * 1000;

/// The least time between two reads of a key set for an unknown `kid`.
pub const REFETCH_MS: i64 = 5 * 60 * 1000;

/// The part of a discovery document that the server uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    /// The issuer, equal to the provider row's issuer.
    pub issuer: String,
    /// Where the browser goes.
    pub authorization_endpoint: Url,
    /// Where the server sends the code.
    pub token_endpoint: Url,
    /// The key set of the ID tokens.
    pub jwks_uri: Url,
    /// `id_token_signing_alg_values_supported`.
    pub id_token_algs: Vec<String>,
    /// `authorization_response_iss_parameter_supported` (RFC 9207).
    pub iss_parameter: bool,
    /// `token_endpoint_auth_methods_supported`; the default of the standard is `client_secret_basic`.
    pub token_auth_methods: Vec<String>,
}

#[derive(Deserialize)]
struct Document {
    issuer: Option<String>,
    authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
    jwks_uri: Option<String>,
    id_token_signing_alg_values_supported: Option<Vec<String>>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

/// True when an entry read at `at` is still fresh at `now`. A clock that went back before `at` reads it again.
fn fresh(at: i64, now: i64, keep: i64) -> bool {
    (0..keep).contains(&now.saturating_sub(at))
}

/// The discovery document of `issuer` (from the cache when it is fresh).
///
/// # Errors
///
/// `provider_error`: the request failed, the document is not of the form, an endpoint is not an allowed URL, or its
/// `issuer` is not `issuer` exactly.
pub async fn discover(http: &ProviderHttp, issuer: &str, clock: &dyn Clock) -> AuthResult<Arc<Metadata>> {
    let now = clock.now_ms();
    if let Some(cached) = http.documents.lock().unwrap_or_else(PoisonError::into_inner).get(issuer)
        && fresh(cached.at, now, KEEP_MS)
    {
        return Ok(cached.metadata.clone());
    }
    let url = format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'));
    let body = http.get_json(&url).await?;
    let document: Document = serde_json::from_value(body)
        .map_err(|error| provider_failed(format!("the discovery document of {issuer} is not of the form: {error}")))?;
    if document.issuer.as_deref() != Some(issuer) {
        return Err(provider_failed(format!(
            "the discovery document names the issuer {:?}, not {issuer:?}: they must be equal exactly",
            document.issuer
        )));
    }
    let endpoint = |name: &str, value: Option<String>| -> AuthResult<Url> {
        let text = value.ok_or_else(|| provider_failed(format!("the discovery document of {issuer} has no {name}")))?;
        http.checked_url(&text)
    };
    let metadata = Arc::new(Metadata {
        issuer: issuer.to_string(),
        authorization_endpoint: endpoint("authorization_endpoint", document.authorization_endpoint)?,
        token_endpoint: endpoint("token_endpoint", document.token_endpoint)?,
        jwks_uri: endpoint("jwks_uri", document.jwks_uri)?,
        id_token_algs: document
            .id_token_signing_alg_values_supported
            .ok_or_else(|| provider_failed(format!("the discovery document of {issuer} has no id_token_signing_alg_values_supported")))?,
        iss_parameter: document.authorization_response_iss_parameter_supported,
        token_auth_methods: document.token_endpoint_auth_methods_supported.unwrap_or_else(|| vec!["client_secret_basic".to_string()]),
    });
    let mut documents = http.documents.lock().unwrap_or_else(PoisonError::into_inner);
    documents.insert(issuer.to_string(), super::client::CachedMetadata { at: now, metadata: metadata.clone() });
    Ok(metadata)
}

/// The key set of `metadata`. A fresh set is used as it is, unless `kid` is not in it: then the set is read again, at
/// most one time in [`REFETCH_MS`]. A key that the server cannot read is left out of the set.
///
/// # Errors
///
/// `provider_error`: the request failed, or the answer has no list `keys`.
pub async fn jwks(http: &ProviderHttp, metadata: &Metadata, kid: Option<&str>, clock: &dyn Clock) -> AuthResult<Arc<JwkSet>> {
    let now = clock.now_ms();
    let place = metadata.jwks_uri.as_str().to_string();
    let mut refetch = false;
    if let Some(cached) = http.keys.lock().unwrap_or_else(PoisonError::into_inner).get(&place)
        && fresh(cached.at, now, KEEP_MS)
    {
        let known = kid.is_none_or(|kid| cached.keys.find(kid).is_some());
        let may_read = cached.refetched_at.is_none_or(|at| !fresh(at, now, REFETCH_MS));
        if known || !may_read {
            return Ok(cached.keys.clone());
        }
        refetch = true;
    }
    let body = http.get_json(&place).await?;
    let Some(entries) = body.get("keys").and_then(serde_json::Value::as_array) else {
        return Err(provider_failed(format!("the key set {place} has no list keys")));
    };
    // A key of a type that the server does not read is left out: the provider may publish more kinds of keys.
    let keys = entries.iter().filter_map(|entry| serde_json::from_value(entry.clone()).ok()).collect();
    let keys = Arc::new(JwkSet { keys });
    let mut cache = http.keys.lock().unwrap_or_else(PoisonError::into_inner);
    cache.insert(place, super::client::CachedKeys { at: now, refetched_at: refetch.then_some(now), keys: keys.clone() });
    Ok(keys)
}
