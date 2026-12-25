//! The checks of each request to `/api/auth` (spec 11, 11.1, 14.2) and the extractors that the routes share.
//!
//! `guard` runs before each route: it finds the client address, counts class G, and for each method other than GET
//! checks the content type, the `Origin`, `Sec-Fetch-Site` and the body size. Check 4 of spec 11.1 (a cookie needs an
//! `Origin`) is [`cookie_needs_origin`], which the cookie routes call.
use std::{
    fmt,
    net::{IpAddr, SocketAddr},
};

use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, FromRequest, FromRequestParts, MatchedPath, Path, Request, State},
    http::{HeaderMap, HeaderName, Method, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use ferrobase_sync::server::origin_is_allowed;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use super::{
    ApiTokenUse, HttpState, ROUTES,
    address::{client_address, limit_key},
    error::api_headers,
};
use crate::{
    AuthError, AuthResult,
    sessions::refusal,
    throttle::{LimitClass, ThrottleKey},
};

/// The largest request body (spec 11): 64 KiB.
pub const BODY_LIMIT: usize = 64 * 1024;

/// The most characters of a user agent that the server keeps (spec 5.2).
pub const USER_AGENT_CHARS: usize = 256;

/// The client address that `guard` found, in the extensions of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddress(pub IpAddr);

fn invalid_request(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

fn origin_refused(message: &str) -> AuthError {
    AuthError::new("origin_refused", 403, message)
}

fn too_large() -> AuthError {
    AuthError::new("too_large", 413, format!("the body is larger than {} KiB", BODY_LIMIT / 1024))
}

/// The middleware of each route of `/api/auth`. Each answer gets `no-store` and `nosniff`.
pub(crate) async fn guard(State(state): State<HttpState>, request: Request, next: Next) -> Response {
    let mut response = match check(&state, request).await {
        Ok(request) => next.run(request).await,
        Err(error) => error.into_response(),
    };
    api_headers(&mut response);
    response
}

async fn check(state: &HttpState, mut request: Request) -> AuthResult<Request> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip())
        .ok_or_else(|| AuthError::storage("the request has no peer address: the router is served without connect info"))?;
    plain_http_peer_allowed(state, peer, &request)?;
    let forwarded = forwarded_for(request.headers());
    let ip = client_address(peer, forwarded.as_deref(), &state.settings.trusted_proxies);
    request.extensions_mut().insert(ClientAddress(ip));
    state.throttle.check(LimitClass::G, &ThrottleKey::Address(limit_key(ip)))?;
    // The checks read one value of each; a second value could differ from the one that a check read (review of
    // Task 7, item 5).
    for name in [header::ORIGIN, HeaderName::from_static("sec-fetch-site"), header::CONTENT_TYPE] {
        if request.headers().get_all(&name).iter().nth(1).is_some() {
            return Err(invalid_request(format!("the request has more than one {name} header")));
        }
    }
    let api_token = api_token_route(state, &request);
    api_token_policy(state, api_token).await?;
    let limited = limited_route(state, &request);
    limited_kind_policy(state, limited).await?;
    if request.method() == Method::GET || request.method() == Method::HEAD {
        return Ok(request);
    }
    let headers = request.headers();
    content_type_is_json(headers)?;
    if let Some(origin) = headers.get(header::ORIGIN)
        && !origin.to_str().is_ok_and(|origin| origin_is_allowed(&state.hub, origin))
    {
        return Err(origin_refused("the origin of the request is not allowed"));
    }
    if let Some(site) = headers.get("sec-fetch-site")
        && !matches!(site.as_bytes(), b"same-origin" | b"none")
    {
        return Err(origin_refused("the request comes from another site"));
    }
    let declared = headers.get(header::CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|value| value.parse::<u64>().ok());
    if declared.is_some_and(|length| length > BODY_LIMIT as u64) {
        return Err(too_large());
    }
    let (parts, body) = request.into_parts();
    // A body past the limit, or one that did not arrive whole: neither is read further.
    let bytes = axum::body::to_bytes(body, BODY_LIMIT).await.map_err(|_| too_large())?;
    Ok(Request::from_parts(parts, Body::from(bytes)))
}

/// [`super::PlainHttpPeers`], for each request to `/api/auth` (with a bearer or with none: a sign-in gives a token):
/// over plain HTTP (the request has no [`super::TlsTransport`] marker), a peer that the rule does not allow is refused.
/// The check reads the transport of the request and the peer of the connection: not the `Origin` as a proof of
/// anything, not the public URL, and not the client address of [`client_address`], which a proxy header can change.
///
/// # Errors
///
/// `insecure_transport` (403).
fn plain_http_peer_allowed(state: &HttpState, peer: IpAddr, request: &Request) -> AuthResult<()> {
    let tls = request.extensions().get::<super::TlsTransport>().is_some();
    if state.plain_http.allows(peer, tls, request.headers().contains_key(header::ORIGIN)) {
        return Ok(());
    }
    Err(AuthError::new("insecure_transport", 403, INSECURE_TRANSPORT))
}

/// The message of `insecure_transport`.
pub const INSECURE_TRANSPORT: &str =
    "over plain http this server takes a session only from this host, a trusted proxy, or a native client of a listed device; use https";

/// The check of an API token on its route (spec 12.7, 22), before the body is read: on a route of [`ROUTES`] that
/// reads a bearer, an API token is `not_allowed` where the route's `api_token` column is `No`; else the token is checked
/// (an unknown, revoked or expired token is `invalid_token`), it needs the scopes of the column (`insufficient_scope`),
/// and the scope `admin` needs a user who is a superuser now (`forbidden`). The route checks the token again.
async fn api_token_policy(state: &HttpState, found: Option<(Zeroizing<String>, &'static super::RouteInfo)>) -> AuthResult<()> {
    let Some((text, route)) = found else { return Ok(()) };
    if route.api_token == ApiTokenUse::No {
        return super::api_token_allows(route.id, ferrobase_sync::auth::Scopes::default());
    }
    let found = state.auth.blocking(move |auth| auth.api_token_find(&text, false).map_err(|error| refusal(&error))).await?;
    super::api_token_allows(route.id, found.identity.scopes.unwrap_or_default())?;
    if route.api_token.needs_admin() && !found.superuser {
        return Err(AuthError::new("forbidden", 403, "the scope admin works only while the user is a superuser"));
    }
    Ok(())
}

/// The column `limited` of [`ROUTES`] (spec 21, decision D5): on each route of the table, a bearer of an impersonation
/// session or of a package session is `not_allowed` unless the column lets that kind call the route, whatever the
/// route's kind (also a route with no caller check, so that no new route forgets it). Before the body is read. A bearer
/// that does not verify is left to the route; an API token is left to [`api_token_policy`].
async fn limited_kind_policy(state: &HttpState, found: Option<(Zeroizing<String>, super::LimitedKinds)>) -> AuthResult<()> {
    let Some((text, limited)) = found else { return Ok(()) };
    match state.auth.bearer_kind(&text).await {
        Some(kind) if !limited.allows(kind) => Err(kind_not_allowed(kind)),
        _ => Ok(()),
    }
}

/// The refusal of a session of `kind` on a route that its kind cannot call.
pub(crate) fn kind_not_allowed(kind: ferrobase_sync::auth::SessionKind) -> AuthError {
    AuthError::new("not_allowed", 403, format!("a session of the kind {} cannot call this route", kind.as_str()))
}

/// The bearer of `request` (not an API token) and the column `limited` of its route of [`ROUTES`].
fn limited_route(state: &HttpState, request: &Request) -> Option<(Zeroizing<String>, super::LimitedKinds)> {
    let text = bearer_text(request.headers())?;
    if crate::api_tokens::parse(&state.settings.api_token_prefix, &text).is_some() {
        return None;
    }
    let matched = request.extensions().get::<MatchedPath>()?;
    let path = matched.as_str().strip_prefix("/api/auth").unwrap_or(matched.as_str());
    // Axum serves HEAD with the GET route, so HEAD has the column of that route.
    let method = if request.method() == Method::HEAD { &Method::GET } else { request.method() };
    let route = ROUTES.iter().find(|route| route.method == method && route.path == path)?;
    Some((text, route.limited))
}

/// The API token of `request` and its route of [`ROUTES`] that reads a bearer, or `None`.
fn api_token_route(state: &HttpState, request: &Request) -> Option<(Zeroizing<String>, &'static super::RouteInfo)> {
    let text = bearer_text(request.headers())?;
    crate::api_tokens::parse(&state.settings.api_token_prefix, &text)?;
    let matched = request.extensions().get::<MatchedPath>()?;
    let path = matched.as_str().strip_prefix("/api/auth").unwrap_or(matched.as_str());
    let route = ROUTES.iter().find(|route| route.method == request.method() && route.path == path && route.reads_bearer())?;
    Some((text, route))
}

/// The token of `Authorization: Bearer <token>`, or `None` (the [`Bearer`] extractor refuses a header of another form).
fn bearer_text(headers: &HeaderMap) -> Option<Zeroizing<String>> {
    let text = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = text.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| Zeroizing::new(token.trim().to_string()))
}

/// Each `X-Forwarded-For` header in order, joined with `,`. A header that is not text counts as an entry that is no
/// address. The routes of an app read it too, so that their limit has the same client address.
#[must_use]
pub fn forwarded_for(headers: &HeaderMap) -> Option<String> {
    let values: Vec<&str> = headers.get_all("x-forwarded-for").iter().map(|value| value.to_str().unwrap_or("")).collect();
    (!values.is_empty()).then(|| values.join(","))
}

/// Check 1 of spec 11.1: `Content-Type` is `application/json`, with any parameters.
fn content_type_is_json(headers: &HeaderMap) -> AuthResult<()> {
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"));
    if json { Ok(()) } else { Err(AuthError::new("unsupported_media_type", 415, "the body must be JSON (Content-Type: application/json)")) }
}

/// Check 4 of spec 11.1, for a route that reads the refresh cookie (R3, R4): a request with the cookie `name` and no
/// `Origin` is refused. A browser sends `Origin` with each request that is not a GET, so the cookie never goes with a
/// request that hides where it comes from.
///
/// # Errors
///
/// `origin_refused` (403).
pub fn cookie_needs_origin(headers: &HeaderMap, name: &str) -> AuthResult<()> {
    let has_cookie = headers.get_all(header::COOKIE).iter().any(|value| {
        value.to_str().is_ok_and(|text| text.split(';').any(|pair| pair.trim().split_once('=').is_some_and(|(key, _)| key.trim() == name)))
    });
    if has_cookie && !headers.contains_key(header::ORIGIN) {
        return Err(origin_refused("a request with the session cookie must have an Origin header"));
    }
    Ok(())
}

/// A JSON body of type `T`. A body that does not parse, or that has a field that is missing or of a wrong type, is
/// `invalid_request`; the message never quotes a value of the body.
pub struct JsonBody<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for JsonBody<T> {
    type Rejection = AuthError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(request, state).await.map_err(|_| too_large())?;
        // The check runs here too (and again in `parse_unique`) so that its refusal gets its own message; the message
        // names no key, as the error of the check names only a fixed token.
        ferrobase_json::check_text(&bytes).map_err(|_| invalid_request("the body has a key that is reserved"))?;
        // A key given two times in one object is not valid JSON here (review 10, item 8).
        let value = crate::json::parse_unique(&bytes).map_err(|error| {
            let what = match error.classify() {
                serde_json::error::Category::Eof => "the body is empty or ends early",
                _ => "the body is not valid JSON, or has a key two times in one object",
            };
            invalid_request(format!("{what} (line {}, column {})", error.line(), error.column()))
        })?;
        // serde reads a struct from an array too; a body of spec 12 is always an object.
        if !value.is_object() {
            return Err(invalid_request("the body must be a JSON object"));
        }
        T::deserialize(value).map(JsonBody).map_err(|_| invalid_request("a field of the body is missing or has a wrong type"))
    }
}

/// An optional JSON body of type `T`: an empty body is `None`; another body is read as [`JsonBody`] reads it.
pub struct MaybeJsonBody<T>(pub Option<T>);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for MaybeJsonBody<T> {
    type Rejection = AuthError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(request, state).await.map_err(|_| too_large())?;
        if bytes.is_empty() {
            return Ok(MaybeJsonBody(None));
        }
        let request = Request::new(Body::from(bytes));
        JsonBody::<T>::from_request(request, state).await.map(|JsonBody(value)| MaybeJsonBody(Some(value)))
    }
}

/// A bearer token: a secret. It has no `Debug` that prints it.
pub struct BearerToken(Zeroizing<String>);

impl BearerToken {
    /// The text of the token.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerToken(..)")
    }
}

/// The `Authorization: Bearer <token>` of a request, or `None` with no `Authorization` header. A header that is not
/// text, has another scheme or an empty token is `invalid_token` (401).
#[derive(Debug)]
pub struct Bearer(pub Option<BearerToken>);

impl<S: Send + Sync> FromRequestParts<S> for Bearer {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let Some(value) = parts.headers.get(header::AUTHORIZATION) else { return Ok(Bearer(None)) };
        let invalid = || AuthError::new("invalid_token", 401, "the Authorization header must be \"Bearer <token>\"");
        let text = value.to_str().map_err(|_| invalid())?;
        let (scheme, token) = text.split_once(' ').ok_or_else(invalid)?;
        let token = token.trim();
        if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
            return Err(invalid());
        }
        Ok(Bearer(Some(BearerToken(Zeroizing::new(token.to_string())))))
    }
}

/// What a route keeps of the client: its address, its user agent (at most [`USER_AGENT_CHARS`] characters), and
/// whether it is a browser (the request has an `Origin`).
#[derive(Debug, Clone)]
pub struct ClientInfo {
    /// The client address of `guard`.
    pub ip: IpAddr,
    /// The user agent, cut.
    pub user_agent: String,
    /// True when the request has an `Origin` header.
    pub browser: bool,
}

impl<S: Send + Sync> FromRequestParts<S> for ClientInfo {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ClientAddress(ip) = parts
            .extensions
            .get::<ClientAddress>()
            .copied()
            .ok_or_else(|| AuthError::storage("the request has no client address: the route is outside the guard"))?;
        let user_agent = parts.headers.get(header::USER_AGENT).map_or_default(|value| {
            String::from_utf8_lossy(value.as_bytes()).chars().filter(|c| !c.is_control()).take(USER_AGENT_CHARS).collect()
        });
        Ok(ClientInfo { ip, user_agent, browser: parts.headers.contains_key(header::ORIGIN) })
    }
}

/// A ULID of the path (`/sessions/{id}`). Another text is `invalid_request`.
#[derive(Debug, Clone)]
pub struct UlidId(pub String);

impl<S: Send + Sync> FromRequestParts<S> for UlidId {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(id) =
            Path::<String>::from_request_parts(parts, state).await.map_err(|_| invalid_request("the id of the path is not a ULID"))?;
        if ferrobase_data::is_ulid(&id) { Ok(UlidId(id)) } else { Err(invalid_request("the id of the path is not a ULID")) }
    }
}

/// A session id of the path (`/sessions/{id}`): 22 characters of base64url (16 random bytes, spec 5.2). Another text
/// is `invalid_request`.
#[derive(Debug, Clone)]
pub struct SessionIdPath(pub String);

impl<S: Send + Sync> FromRequestParts<S> for SessionIdPath {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let refused = || invalid_request("the id of the path is not a session id");
        let Path(id) = Path::<String>::from_request_parts(parts, state).await.map_err(|_| refused())?;
        let fits = id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if fits { Ok(SessionIdPath(id)) } else { Err(refused()) }
    }
}

/// The id of a link of the path (`/identities/{id}`): 22 characters of base64url (R6, R38). Another text is
/// `invalid_request`.
#[derive(Debug, Clone)]
pub struct IdentityIdPath(pub String);

impl<S: Send + Sync> FromRequestParts<S> for IdentityIdPath {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let refused = || invalid_request("the id of the path is not the id of a link");
        let Path(id) = Path::<String>::from_request_parts(parts, state).await.map_err(|_| refused())?;
        let fits = id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if fits { Ok(IdentityIdPath(id)) } else { Err(refused()) }
    }
}

/// A provider id of the path (`/admin/providers/{id}`): `[a-z][a-z0-9_]{0,31}`. Another text is `invalid_request`.
#[derive(Debug, Clone)]
pub struct ProviderIdPath(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ProviderIdPath {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let refused = || invalid_request("the id of the path is not a provider id: a-z, then a-z, 0-9 and '_', at most 32");
        let Path(id) = Path::<String>::from_request_parts(parts, state).await.map_err(|_| refused())?;
        if crate::oidc::providers::is_provider_id(&id) { Ok(ProviderIdPath(id)) } else { Err(refused()) }
    }
}

/// `invalid_request` when `value` of `field` has more than `max_bytes` bytes. The message names the field and the
/// limit, not the value.
///
/// # Errors
///
/// `invalid_request` (400).
pub fn limit_text(field: &str, value: &str, max_bytes: usize) -> AuthResult<()> {
    if value.len() > max_bytes {
        return Err(invalid_request(format!("the field {field} has more than {max_bytes} bytes")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn a_cookie_needs_an_origin() {
        let name = "__Host-fb_refresh";
        let headers = |pairs: &[(header::HeaderName, &str)]| {
            let mut map = HeaderMap::new();
            for (key, value) in pairs {
                map.append(key.clone(), HeaderValue::from_str(value).unwrap());
            }
            map
        };
        let refused = cookie_needs_origin(&headers(&[(header::COOKIE, "a=1; __Host-fb_refresh=x")]), name).unwrap_err();
        assert_eq!(refused.code, "origin_refused");
        // The positive controls: with an `Origin`; another cookie only; no cookie.
        cookie_needs_origin(&headers(&[(header::COOKIE, "__Host-fb_refresh=x"), (header::ORIGIN, "http://localhost")]), name).unwrap();
        cookie_needs_origin(&headers(&[(header::COOKIE, "__Host-fb_refresh_other=x; b=2")]), name).unwrap();
        cookie_needs_origin(&headers(&[]), name).unwrap();
    }

    #[test]
    fn the_content_type_must_be_json() {
        let with = |value: &str| {
            let mut map = HeaderMap::new();
            map.insert(header::CONTENT_TYPE, HeaderValue::from_str(value).unwrap());
            content_type_is_json(&map)
        };
        assert!(with("application/json").is_ok());
        assert!(with("APPLICATION/JSON ; charset=utf-8").is_ok());
        for refused in ["text/plain", "application/jsonx", "application/x-www-form-urlencoded", "multipart/form-data", ""] {
            assert_eq!(with(refused).unwrap_err().code, "unsupported_media_type", "{refused}");
        }
        assert!(content_type_is_json(&HeaderMap::new()).is_err());
    }

    /// The options of a delete body (R44) read through [`JsonBody`], or the code of its refusal.
    async fn delete_options(body: &str) -> Result<serde_json::Value, (&'static str, String)> {
        let request = Request::new(Body::from(body.to_owned()));
        let read = JsonBody::<super::super::admin_routes::DeleteBody>::from_request(request, &()).await;
        read.and_then(|JsonBody(body)| body.options()).map(serde_json::Value::Object).map_err(|error| (error.code, error.message))
    }

    /// A body whose `options` (a JSON value) is the `RawValue` token object is `invalid_request`: the read must not put
    /// the JSON of its string in its place. A key that only looks like the token is kept as it is.
    #[tokio::test]
    async fn a_json_body_with_the_raw_value_token_key_is_invalid_request() {
        let token = delete_options(r#"{"options":{"$serde_json::private::RawValue":"{\"a\":1}"}}"#).await;
        assert_eq!(token, Err(("invalid_request", "the body has a key that is reserved".to_owned())), "the token key");
        let similar = delete_options(r#"{"options":{"$serde_json::private::RawValue ":"{\"a\":1}"}}"#).await;
        assert_eq!(similar, Ok(serde_json::json!({"$serde_json::private::RawValue ": "{\"a\":1}"})), "a similar key");
    }
}
