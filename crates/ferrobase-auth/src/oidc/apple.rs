//! Apple's client secret (spec 20.1): a JWT that the server signs with ES256 from the team's key. The row's `apple`
//! field holds the team id and the key id; the key (the `.p8` file of Apple, a PEM of a PKCS #8 EC P-256 key) is the
//! provider's client secret. The secret lives 1 hour.
use data_encoding::BASE64;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::json;
use zeroize::Zeroizing;

use crate::{AuthError, AuthResult};

/// The audience of Apple's client secret.
pub const AUDIENCE: &str = "https://appleid.apple.com";

/// The life of a client secret, in seconds.
pub const LIFE_S: i64 = 3600;

/// The lines around the base64 text of a PKCS #8 key.
const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const END: &str = "-----END PRIVATE KEY-----";

fn bad_key() -> AuthError {
    AuthError::new("invalid_request", 400, "the client secret of an Apple provider is the team's key: the PEM text of its .p8 file")
}

/// The DER bytes of the PEM text `pem`. The text can be on one line with `\n` escapes, as a `.env` file holds it.
fn der_of(pem: &str) -> AuthResult<Zeroizing<Vec<u8>>> {
    let text = Zeroizing::new(pem.replace("\\n", "\n"));
    let body = text.trim().strip_prefix(BEGIN).and_then(|rest| rest.strip_suffix(END)).ok_or_else(bad_key)?;
    let compact: Zeroizing<String> = Zeroizing::new(body.chars().filter(|c| !c.is_whitespace()).collect());
    BASE64.decode(compact.as_bytes()).map(Zeroizing::new).map_err(|_| bad_key())
}

/// The client secret of Apple for `client_id`, at `now` (milliseconds of the server's clock): the header has `alg`
/// ES256 and `kid` = `key_id`; the claims are `iss` = `team_id`, `sub` = `client_id`, `aud` = Apple, `iat` and `exp`
/// one hour later.
///
/// # Errors
///
/// `invalid_request` when `key_pem` is not a PEM of a PKCS #8 EC P-256 key.
pub fn client_secret(team_id: &str, key_id: &str, client_id: &str, key_pem: &str, now: i64) -> AuthResult<Zeroizing<String>> {
    let der = der_of(key_pem)?;
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(key_id.to_string());
    let iat = now.div_euclid(1000);
    let claims = json!({"iss": team_id, "iat": iat, "exp": iat.saturating_add(LIFE_S), "aud": AUDIENCE, "sub": client_id});
    jsonwebtoken::encode(&header, &claims, &EncodingKey::from_ec_der(&der)).map(Zeroizing::new).map_err(|_| bad_key())
}
