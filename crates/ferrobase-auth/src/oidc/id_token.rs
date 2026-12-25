//! The checks of an ID token (spec 20.3). The signature with a key of the provider's set; an `alg` of RS256, PS256,
//! ES256 or EdDSA that the provider's metadata also names (never `none`, never an HMAC algorithm); `iss` equal to the
//! row's issuer; `aud` with the client id, and `azp` equal to it when `aud` has more than one value; `exp` not past by
//! more than 60 s; `iat` at most 10 minutes old; the flow's `nonce`; a `sub` of 1 to 255 characters.
//!
//! The times are checked by this module on the server's clock, not by `jsonwebtoken`, which reads the system clock: a
//! test moves the server's clock.
use std::collections::HashSet;

use data_encoding::BASE64URL_NOPAD;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, errors::ErrorKind, jwk::JwkSet};
use serde_json::Value;
use subtle::ConstantTimeEq as _;

/// The algorithms that the server accepts, before the metadata's list cuts them.
pub const ALGORITHMS: [&str; 4] = ["RS256", "PS256", "ES256", "EdDSA"];

/// The leeway of `exp` and of an `iat` in the future, in seconds.
pub const LEEWAY_S: i64 = 60;

/// The greatest age of `iat`, in seconds.
pub const MAX_AGE_S: i64 = 10 * 60;

/// The longest `sub`, in characters.
pub const MAX_SUBJECT: usize = 255;

/// What an ID token must say.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    /// The provider row's issuer.
    pub issuer: &'a str,
    /// The provider row's client id.
    pub client_id: &'a str,
    /// The flow's nonce.
    pub nonce: &'a str,
    /// The time of the server's clock, in milliseconds.
    pub now: i64,
    /// `id_token_signing_alg_values_supported` of the provider's metadata.
    pub algs: &'a [String],
}

/// The check that an ID token failed. The log names it; the answer is `provider_error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdTokenFault {
    /// No key of the set verifies the signature.
    Signature,
    /// The `alg` is not one of [`ALGORITHMS`] that the metadata names.
    Alg,
    /// `iss` is not the issuer.
    Issuer,
    /// `aud` does not hold the client id.
    Audience,
    /// `aud` has more than one value and `azp` is not the client id, or `azp` is another client.
    Azp,
    /// `exp` is past by more than the leeway, or missing.
    Expired,
    /// `iat` is older than 10 minutes, in the future past the leeway, or missing.
    IssuedAt,
    /// `nonce` is not the flow's.
    Nonce,
    /// `sub` is not text of 1 to 255 characters.
    Subject,
    /// The token is not three parts of base64url with JSON objects.
    Malformed,
}

impl IdTokenFault {
    /// The name of the check, for the log.
    #[must_use]
    pub fn check(self) -> &'static str {
        match self {
            IdTokenFault::Signature => "signature",
            IdTokenFault::Alg => "alg",
            IdTokenFault::Issuer => "iss",
            IdTokenFault::Audience => "aud",
            IdTokenFault::Azp => "azp",
            IdTokenFault::Expired => "exp",
            IdTokenFault::IssuedAt => "iat",
            IdTokenFault::Nonce => "nonce",
            IdTokenFault::Subject => "sub",
            IdTokenFault::Malformed => "form",
        }
    }
}

/// A JSON object of one base64url part.
fn object_of(part: &str) -> Option<serde_json::Map<String, Value>> {
    let bytes = BASE64URL_NOPAD.decode(part.as_bytes()).ok()?;
    match ferrobase_json::from_slice(&bytes).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Checks `token` against `keys` and `expected`, and gives its `sub`.
///
/// # Errors
///
/// The first check that fails, in this order: the form, the `alg`, the signature, `iss`, `aud`, `azp`, `exp`, `iat`,
/// `nonce`, `sub`.
pub fn verify(token: &str, keys: &JwkSet, expected: &Expected<'_>) -> Result<String, IdTokenFault> {
    let parts: Vec<&str> = token.split('.').collect();
    let [header, payload, signature] = parts.as_slice() else { return Err(IdTokenFault::Malformed) };
    let header = object_of(header).ok_or(IdTokenFault::Malformed)?;
    // The claims are read from this parse through ferrobase_json, which refuses the token keys of serde_json.
    let claims = object_of(payload).ok_or(IdTokenFault::Malformed)?;
    BASE64URL_NOPAD.decode(signature.as_bytes()).map_err(|_| IdTokenFault::Malformed)?;
    // The `alg` is read by hand before any key is used: `none` and an HMAC algorithm never reach a verifier.
    let alg_name = header.get("alg").and_then(Value::as_str).ok_or(IdTokenFault::Alg)?;
    if !ALGORITHMS.contains(&alg_name) || !expected.algs.iter().any(|named| named == alg_name) {
        return Err(IdTokenFault::Alg);
    }
    let alg: Algorithm = alg_name.parse().map_err(|_| IdTokenFault::Alg)?;
    let kid = header.get("kid").and_then(Value::as_str);
    let jwk = match kid {
        Some(kid) => keys.find(kid),
        // With no `kid`, the one key of the set, when it has one.
        None => match keys.keys.as_slice() {
            [only] => Some(only),
            _ => None,
        },
    }
    .ok_or(IdTokenFault::Signature)?;
    // A key that names another algorithm does not verify this one.
    if let Some(stated) = jwk.common.key_algorithm
        && stated.to_string() != alg_name
    {
        return Err(IdTokenFault::Alg);
    }
    let key = DecodingKey::from_jwk(jwk).map_err(|_| IdTokenFault::Signature)?;
    let mut validation = Validation::new(alg);
    validation.set_audience(&[expected.client_id]);
    validation.set_issuer(&[expected.issuer]);
    validation.leeway = u64::try_from(LEEWAY_S).unwrap_or(60);
    // The times are checked below on the server's clock.
    validation.validate_exp = false;
    validation.validate_nbf = false;
    validation.required_spec_claims = ["iss", "aud", "sub"].iter().map(ToString::to_string).collect::<HashSet<_>>();
    // `jsonwebtoken` checks the signature and the claims of the spec only; its own parse of the claims builds no
    // `Value` (`IgnoredAny`), and the checks below read `claims`.
    jsonwebtoken::decode::<serde::de::IgnoredAny>(token, &key, &validation).map_err(|error| match error.kind() {
        ErrorKind::InvalidSignature | ErrorKind::InvalidEcdsaKey | ErrorKind::InvalidEddsaKey | ErrorKind::InvalidRsaKey(_) => {
            IdTokenFault::Signature
        }
        ErrorKind::InvalidKeyFormat => IdTokenFault::Signature,
        ErrorKind::InvalidAlgorithm | ErrorKind::MissingAlgorithm | ErrorKind::InvalidAlgorithmName => IdTokenFault::Alg,
        ErrorKind::InvalidIssuer => IdTokenFault::Issuer,
        ErrorKind::InvalidAudience => IdTokenFault::Audience,
        ErrorKind::InvalidSubject => IdTokenFault::Subject,
        ErrorKind::MissingRequiredClaim(claim) => match claim.as_str() {
            "iss" => IdTokenFault::Issuer,
            "aud" => IdTokenFault::Audience,
            "sub" => IdTokenFault::Subject,
            _ => IdTokenFault::Malformed,
        },
        _ => IdTokenFault::Malformed,
    })?;
    // `azp`: required to be the client when `aud` has more than one value; never another client.
    let audiences = match claims.get("aud") {
        Some(Value::Array(list)) => list.len(),
        _ => 1,
    };
    match claims.get("azp") {
        Some(azp) if azp.as_str() != Some(expected.client_id) => return Err(IdTokenFault::Azp),
        None if audiences > 1 => return Err(IdTokenFault::Azp),
        _ => {}
    }
    let now = expected.now.div_euclid(1000);
    let exp = claims.get("exp").and_then(Value::as_i64).ok_or(IdTokenFault::Expired)?;
    if exp < now.saturating_sub(LEEWAY_S) {
        return Err(IdTokenFault::Expired);
    }
    let iat = claims.get("iat").and_then(Value::as_i64).ok_or(IdTokenFault::IssuedAt)?;
    if iat < now.saturating_sub(MAX_AGE_S) || iat > now.saturating_add(LEEWAY_S) {
        return Err(IdTokenFault::IssuedAt);
    }
    let nonce = claims.get("nonce").and_then(Value::as_str).ok_or(IdTokenFault::Nonce)?;
    if !bool::from(nonce.as_bytes().ct_eq(expected.nonce.as_bytes())) {
        return Err(IdTokenFault::Nonce);
    }
    let subject = claims.get("sub").and_then(Value::as_str).ok_or(IdTokenFault::Subject)?;
    if subject.is_empty() || subject.chars().count() > MAX_SUBJECT {
        return Err(IdTokenFault::Subject);
    }
    Ok(subject.to_string())
}
