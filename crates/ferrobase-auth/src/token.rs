//! The access token (spec 7.1): a JWT written by hand, `base64url(header) . base64url(claims) . base64url(signature)`,
//! signed with ed25519. The check compares the header with the one header text that this server writes, with only the
//! `kid` free; it never reads `alg` to select code (RFC 8725). Times in the claims are seconds.
use data_encoding::BASE64URL_NOPAD;
use ferrobase_sync::auth::{AuthRefusal, SessionKind};
use serde::{Deserialize, Serialize};

use crate::keys::SigningKeys;

/// The text of the header before the `kid`.
const HEADER_START: &str = r#"{"alg":"EdDSA","typ":"at+jwt","kid":""#;
/// The text of the header after the `kid`.
const HEADER_END: &str = r#""}"#;

/// The characters of a `kid`: base64url.
fn is_kid(kid: &str) -> bool {
    !kid.is_empty() && kid.len() <= 16 && kid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The claims of an access token. There is no role and no scope in the token (D6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessClaims {
    /// The origin of the public URL.
    pub iss: String,
    /// The database id, as decimal text.
    pub aud: String,
    /// The user id.
    pub sub: String,
    /// The session id.
    pub sid: String,
    /// The generation of the pair (G114): the refresh token of the same answer has this generation. Required.
    #[serde(rename = "gen")]
    pub generation: i64,
    /// The kind of the session: `user`, `impersonation` or `package`. The kind of a session never changes, so the token
    /// carries it and a route reads no row for it (review 10, item 6).
    pub knd: String,
    /// When the token was made, in seconds.
    pub iat: i64,
    /// When the token stops working, in seconds. At `exp` it is expired (no leeway).
    pub exp: i64,
}

/// The access token of `claims`, signed with the signing key of `keys`.
#[must_use]
pub fn sign_access(keys: &SigningKeys, claims: &AccessClaims) -> String {
    // The claims are plain strings and numbers: they always serialize.
    let claims = serde_json::to_vec(claims).unwrap_or_default();
    let (input, signature) = keys.sign_with(|kid| {
        let header = format!("{HEADER_START}{kid}{HEADER_END}");
        format!("{}.{}", BASE64URL_NOPAD.encode(header.as_bytes()), BASE64URL_NOPAD.encode(&claims))
    });
    format!("{input}.{}", BASE64URL_NOPAD.encode(&signature))
}

/// The `kid` of the header of `token`, when the header is the one header text that this server writes. The signature
/// is not checked: the caller uses the `kid` only to load the keys again (spec 10).
#[must_use]
pub fn kid_of(token: &str) -> Option<String> {
    let header = token.split('.').next()?;
    let text = String::from_utf8(BASE64URL_NOPAD.decode(header.as_bytes()).ok()?).ok()?;
    text.strip_prefix(HEADER_START).and_then(|rest| rest.strip_suffix(HEADER_END)).filter(|kid| is_kid(kid)).map(str::to_string)
}

/// The claims of `token` when it is an access token of this server: the header is the one header text with a `kid`
/// that `keys` holds, the signature verifies, `iss` and `aud` are the given values, `sub` and `sid` are not empty, `knd`
/// is `user`, `impersonation` or `package`, `gen` is there and not below 0,
/// `exp` is not before `iat` and at most `max_life_s` seconds after it, and `exp` is after `now_ms`.
///
/// # Errors
///
/// [`AuthRefusal::InvalidToken`] for each failure but the time; [`AuthRefusal::TokenExpired`] when a token that is
/// otherwise right is at or past `exp`.
pub fn verify_access(
    keys: &SigningKeys,
    token: &str,
    iss: &str,
    aud: &str,
    max_life_s: i64,
    now_ms: i64,
) -> Result<AccessClaims, AuthRefusal> {
    fn invalid<E>(_: E) -> AuthRefusal {
        AuthRefusal::InvalidToken
    }
    let mut parts = token.split('.');
    let (Some(header), Some(claims), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(AuthRefusal::InvalidToken);
    };
    let header_text = String::from_utf8(BASE64URL_NOPAD.decode(header.as_bytes()).map_err(invalid)?).map_err(invalid)?;
    let kid = header_text
        .strip_prefix(HEADER_START)
        .and_then(|rest| rest.strip_suffix(HEADER_END))
        .filter(|kid| is_kid(kid))
        .ok_or(AuthRefusal::InvalidToken)?;
    let signature = BASE64URL_NOPAD.decode(signature.as_bytes()).map_err(invalid)?;
    let signed = &token[..header.len() + 1 + claims.len()];
    if !keys.verify(kid, signed.as_bytes(), &signature) {
        return Err(AuthRefusal::InvalidToken);
    }
    let claims: AccessClaims = ferrobase_json::from_slice(&BASE64URL_NOPAD.decode(claims.as_bytes()).map_err(invalid)?).map_err(invalid)?;
    // An API token is not a JWT: a token of that kind is not a token of this server.
    let known_kind = SessionKind::parse(&claims.knd).is_some_and(|kind| kind != SessionKind::ApiToken);
    if claims.iss != iss || claims.aud != aud || claims.sub.is_empty() || claims.sid.is_empty() || claims.generation < 0 || !known_kind {
        return Err(AuthRefusal::InvalidToken);
    }
    // A life longer than the longest that this server gives is not a token of this server (review 9, item 5).
    if claims.exp < claims.iat || claims.exp.saturating_sub(claims.iat) > max_life_s {
        return Err(AuthRefusal::InvalidToken);
    }
    if now_ms >= claims.exp.saturating_mul(1000) {
        return Err(AuthRefusal::TokenExpired);
    }
    Ok(claims)
}
