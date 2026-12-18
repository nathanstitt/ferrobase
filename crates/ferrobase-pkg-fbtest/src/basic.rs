//! The route `/api/fbtest/basic` of the test package (plan dav-1a, Task 6): it gives the Basic header of a request to
//! `PackageAuth::verify_basic`, so that a test sees each answer of the handle on a real binary.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use data_encoding::BASE64;
use ferrobase_auth::app_passwords::BasicProtocol;
use ferrobase_auth::basic::{BasicMethod, BasicRefusal, VerifiedUser};
use ferrobase_packages::rust_package::PackageContext;
use serde_json::{Value, json};
use zeroize::Zeroizing;

/// The challenge of each 401.
const CHALLENGE: &str = r#"Basic realm="fbtest", charset="UTF-8""#;

/// `GET /api/fbtest/basic?protocol=dav|mail`: the Basic header to `verify_basic` with the socket peer; 200
/// `{"user", "role", "method", "appPassword"}`, 401 with `WWW-Authenticate: Basic realm="fbtest", charset="UTF-8"`, 429 or
/// 503 with `Retry-After`, 500 for storage. No header or another scheme: 401 with the challenge.
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    Router::new().route("/api/fbtest/basic", get(basic)).with_state(cx.clone())
}

async fn basic(
    State(cx): State<Arc<PackageContext>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some((name, password)) = credentials(&headers) else { return unauthorized() };
    let Some(protocol) = query.get("protocol").and_then(|text| BasicProtocol::parse(text)) else {
        return failure(StatusCode::BAD_REQUEST, "protocol_invalid", "the query `protocol` is `dav` or `mail`");
    };
    let Some(auth) = cx.auth() else {
        return failure(StatusCode::INTERNAL_SERVER_ERROR, "no_auth", "the context of this package has no auth");
    };
    match auth.verify_basic(&name, &password, protocol, peer.ip()).await {
        Ok(user) => (StatusCode::OK, Json(verified_body(&user))).into_response(),
        Err(refusal) => refused(&refusal),
    }
}

/// The name and the password of a Basic header: the text after `Basic ` is base64 (standard) of `name:password`, and the
/// first `:` splits it. `None` for no header, another scheme, text that does not decode, and text with no `:`. The header
/// is never logged and the password is cleared when it drops.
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

/// The body of a 200: the user, the role, the method, and the id of the app password (`null` for the account password).
fn verified_body(user: &VerifiedUser) -> Value {
    let (method, app_password) = match &user.method {
        BasicMethod::AppPassword { id } => ("app_password", json!(id)),
        BasicMethod::Password => ("password", Value::Null),
    };
    json!({ "user": user.id.as_str(), "role": user.role, "method": method, "appPassword": app_password })
}

/// The answer for a refusal of the handle: 401 with the challenge, 429 or 503 with `Retry-After`, 500 for storage. The
/// text of a storage fault names no credential (the handle promises it), and the answer still leaves it out.
fn refused(refusal: &BasicRefusal) -> Response {
    match refusal {
        BasicRefusal::Invalid => unauthorized(),
        BasicRefusal::Throttled { retry_after } => retry(StatusCode::TOO_MANY_REQUESTS, *retry_after, "throttled"),
        BasicRefusal::Busy { retry_after } => retry(StatusCode::SERVICE_UNAVAILABLE, *retry_after, "busy"),
        BasicRefusal::Storage(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, "storage", "the check could not read its data"),
    }
}

fn unauthorized() -> Response {
    let mut response = failure(StatusCode::UNAUTHORIZED, "unauthorized", "sign in with Basic");
    response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static(CHALLENGE));
    response
}

fn retry(status: StatusCode, seconds: u64, code: &'static str) -> Response {
    let mut response = failure(status, code, "try again later");
    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    response
}

fn failure(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_of(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    fn basic_of(text: &str) -> HeaderMap {
        header_of(&format!("Basic {}", BASE64.encode(text.as_bytes())))
    }

    fn parsed(headers: &HeaderMap) -> Option<(String, String)> {
        credentials(headers).map(|(name, password)| (name, password.to_string()))
    }

    /// The header gives the name and the password; the first `:` splits, so a password can hold `:`; the scheme has no case.
    #[test]
    fn a_basic_header_is_split_at_the_first_colon() {
        assert_eq!(parsed(&basic_of("a@b.test:pw")), Some(("a@b.test".to_string(), "pw".to_string())));
        assert_eq!(parsed(&basic_of("a:b:c")), Some(("a".to_string(), "b:c".to_string())));
        assert_eq!(parsed(&basic_of(":")), Some((String::new(), String::new())));
        let lower = header_of(&format!("basic {}", BASE64.encode(b"a:b")));
        assert_eq!(parsed(&lower), Some(("a".to_string(), "b".to_string())));
    }

    /// No header, another scheme, text that does not decode, text with no `:` and text that is no UTF-8 give `None`.
    #[test]
    fn a_header_that_is_no_basic_credential_gives_none() {
        assert_eq!(parsed(&HeaderMap::new()), None);
        assert_eq!(parsed(&header_of("Bearer x")), None);
        assert_eq!(parsed(&header_of(&format!("Bearer {}", BASE64.encode(b"a:b")))), None, "the scheme counts");
        assert_eq!(parsed(&header_of("Basic")), None);
        assert_eq!(parsed(&header_of("Basic !!!")), None);
        assert_eq!(parsed(&basic_of("no colon")), None);
        let binary = header_of(&format!("Basic {}", BASE64.encode(&[0xff, b':', 0xfe])));
        assert_eq!(parsed(&binary), None);
    }

    fn header_text(response: &Response, name: header::HeaderName) -> Option<String> {
        response.headers().get(name).and_then(|value| value.to_str().ok()).map(ToString::to_string)
    }

    /// Each refusal has its status and its header: 401 the challenge, 429 and 503 the seconds, 500 neither.
    #[test]
    fn each_refusal_has_its_status_and_header() {
        let invalid = refused(&BasicRefusal::Invalid);
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(header_text(&invalid, header::WWW_AUTHENTICATE).as_deref(), Some(CHALLENGE));

        let throttled = refused(&BasicRefusal::Throttled { retry_after: 7 });
        assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(header_text(&throttled, header::RETRY_AFTER).as_deref(), Some("7"));

        let busy = refused(&BasicRefusal::Busy { retry_after: 3 });
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(header_text(&busy, header::RETRY_AFTER).as_deref(), Some("3"));

        let storage = refused(&BasicRefusal::Storage("a fault".to_string()));
        assert_eq!(storage.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!((header_text(&storage, header::WWW_AUTHENTICATE), header_text(&storage, header::RETRY_AFTER)), (None, None));
    }
}
