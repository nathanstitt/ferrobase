//! The Basic sign-in of a DAV request (spec 11). The header value and the password are never logged, and the password is
//! cleared when it drops.

use std::net::IpAddr;

use axum::http::{HeaderMap, header};
use data_encoding::BASE64;
use ferrobase_auth::app_passwords::BasicProtocol;
use ferrobase_auth::basic::{BasicRefusal, VerifiedUser};
use zeroize::Zeroizing;

use crate::error::DavError;
use crate::state::DavState;

/// The name and the password of a Basic header: the text after `Basic ` is base64 (standard) of `name:password`, and the
/// first `:` splits it. `None` for no header, another scheme, text that does not decode, and text with no `:`.
fn credentials(headers: &HeaderMap) -> Option<(String, Zeroizing<String>)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = Zeroizing::new(BASE64.decode(encoded.trim().as_bytes()).ok()?);
    let text = std::str::from_utf8(&decoded).ok()?;
    let (name, password) = text.split_once(':')?;
    Some((name.to_owned(), Zeroizing::new(password.to_owned())))
}

/// The 401 of this state: the challenge with the realm of the settings.
fn unauthorized(state: &DavState) -> DavError {
    DavError::Unauthorized { realm: state.settings.realm.clone() }
}

/// The refusal of the verify handle as a `DavError`: 401 with the challenge, 429 or 503 with `Retry-After`, 500 for a
/// fault of the storage (its text names no credential, and the answer leaves it out).
fn refusal(realm: &str, refusal: BasicRefusal) -> DavError {
    match refusal {
        BasicRefusal::Invalid => DavError::Unauthorized { realm: realm.to_string() },
        BasicRefusal::Throttled { retry_after } => DavError::Throttled { retry_after },
        BasicRefusal::Busy { retry_after } => DavError::Busy { retry_after },
        BasicRefusal::Storage(_) => {
            tracing::error!(event = "dav_signin_storage", "the Basic check could not read its data");
            server_error()
        }
    }
}

/// A 500 with no detail.
pub(crate) fn server_error() -> DavError {
    DavError::Status { status: 500, precondition: None, code: "server_error" }
}

/// The user of a request (spec 11), or the refusal as a `DavError` (401 + challenge, 429, 503, 500). No header, another
/// scheme and a header that does not decode are 401. `peer` is the address of the connection (`ConnectInfo`), which the
/// throttle counts.
///
/// # Errors
/// The refusal, as above.
pub async fn basic_user(state: &DavState, headers: &HeaderMap, peer: IpAddr) -> Result<VerifiedUser, DavError> {
    let Some((name, password)) = credentials(headers) else { return Err(unauthorized(state)) };
    let Some(auth) = state.cx.auth() else {
        tracing::error!(event = "dav_no_auth", "the context of the package has no auth");
        return Err(server_error());
    };
    auth.verify_basic(&name, &password, BasicProtocol::Dav, peer).await.map_err(|error| refusal(&state.settings.realm, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn header_of(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    fn parsed(headers: &HeaderMap) -> Option<(String, String)> {
        credentials(headers).map(|(name, password)| (name, password.to_string()))
    }

    /// The first `:` splits, the scheme has no case; no header, another scheme and bad text give `None`.
    #[test]
    fn a_basic_header_is_read_and_others_are_none() {
        let basic = |text: &str| header_of(&format!("Basic {}", BASE64.encode(text.as_bytes())));
        assert_eq!(parsed(&basic("a@b.test:p:w")), Some(("a@b.test".to_string(), "p:w".to_string())));
        assert_eq!(parsed(&header_of(&format!("bAsIc {}", BASE64.encode(b"a:b")))), Some(("a".to_string(), "b".to_string())));
        assert_eq!(parsed(&HeaderMap::new()), None);
        assert_eq!(parsed(&header_of("Bearer x")), None);
        assert_eq!(parsed(&header_of(&format!("Bearer {}", BASE64.encode(b"a:b")))), None);
        assert_eq!(parsed(&header_of("Basic !!!")), None);
        assert_eq!(parsed(&basic("no colon")), None);
    }

    /// Each refusal of the verify handle has its status and its header: 401 with the challenge of the realm, 429 and 503
    /// with `Retry-After`, 500 with neither and no text of the fault.
    #[test]
    fn each_refusal_has_its_status() {
        let response = |refused: BasicRefusal| refusal("Home", refused).into_response();
        let header = |response: &axum::response::Response, name| {
            response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_string)
        };
        let invalid = response(BasicRefusal::Invalid);
        assert_eq!(invalid.status(), 401);
        assert_eq!(header(&invalid, header::WWW_AUTHENTICATE).as_deref(), Some(r#"Basic realm="Home", charset="UTF-8""#));
        let throttled = response(BasicRefusal::Throttled { retry_after: 7 });
        assert_eq!((throttled.status().as_u16(), header(&throttled, header::RETRY_AFTER).as_deref()), (429, Some("7")));
        let busy = response(BasicRefusal::Busy { retry_after: 3 });
        assert_eq!((busy.status().as_u16(), header(&busy, header::RETRY_AFTER).as_deref()), (503, Some("3")));
        let storage = response(BasicRefusal::Storage("a fault of the disk".to_string()));
        assert_eq!(storage.status(), 500);
        assert_eq!((header(&storage, header::WWW_AUTHENTICATE), header(&storage, header::RETRY_AFTER)), (None, None));
    }
}
