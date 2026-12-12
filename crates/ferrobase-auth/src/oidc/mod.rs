//! Sign-in with an external provider (spec 20): the HTTPS client of the provider requests, OIDC discovery and the keys
//! of a provider, the checks of an ID token, the provider rows of R51 to R53, the flow of R34 to R38, GitHub as a plain
//! OAuth2 provider, and Apple's client secret.
pub mod apple;
pub mod client;
pub mod discovery;
pub mod flow;
pub mod github;
pub mod id_token;
pub mod providers;

pub use jsonwebtoken::jwk::JwkSet;

use crate::AuthError;

/// The one answer of each failure of a provider (spec 11.3): the log has the detail, the answer does not.
#[must_use]
pub fn provider_error() -> AuthError {
    AuthError::new("provider_error", 502, "the provider refused, or its answer failed a check")
}

/// [`provider_error`] after a log line with `detail`. The detail names a URL or a check, never a secret.
pub(crate) fn provider_failed(detail: impl std::fmt::Display) -> AuthError {
    tracing::warn!(detail = %detail, "a request to a provider failed");
    provider_error()
}
