//! The routers of TLS (plan 1e-8 rulings 10 and 11): the router of the TLS listener (the `TlsTransport` marker and HSTS)
//! and the router of `tls.httpPort` (the HTTP-01 answer, the refusal of a session, and the redirect to HTTPS). The port 80
//! router never serves the app.
use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware,
    response::Response,
};
use ferrobase_auth::http::{PlainHttpPeers, TlsTransport, guard::INSECURE_TRANSPORT};
use ferrobase_tls::acme::Challenges;

use crate::routes_http::refuse;

/// The HSTS value (spec 11.2).
pub const HSTS: &str = "max-age=31536000";

/// Adds `Strict-Transport-Security` to each answer that has none.
pub fn hsts_layer(router: Router) -> Router {
    router.layer(middleware::map_response(|mut response: Response| async move {
        if !response.headers().contains_key(header::STRICT_TRANSPORT_SECURITY) {
            response.headers_mut().insert(header::STRICT_TRANSPORT_SECURITY, HeaderValue::from_static(HSTS));
        }
        response
    }))
}

/// The router of the TLS listener: `app` with the `TlsTransport` marker on each request and HSTS on each answer (ruling 10).
pub fn tls_router(app: Router) -> Router {
    hsts_layer(app.layer(middleware::map_request(|mut request: Request| async move {
        request.extensions_mut().insert(TlsTransport);
        request
    })))
}

/// The path below which a validator asks for the answer of an HTTP-01 challenge (RFC 8555 section 8.3).
const CHALLENGE_PREFIX: &str = "/.well-known/acme-challenge/";
/// The most bytes of a token (RFC 8555 gives no limit; the base64url tokens of the services are far shorter).
const MAX_TOKEN_BYTES: usize = 128;

struct Http01 {
    challenges: Challenges,
    plain_http: PlainHttpPeers,
    domains: Vec<String>,
    tls_port: u16,
}

/// The router of `tls.httpPort` (ruling 11).
pub fn http01_router(challenges: Challenges, plain_http: PlainHttpPeers, domains: Vec<String>, tls_port: u16) -> Router {
    hsts_layer(Router::new().fallback(handle).with_state(Arc::new(Http01 { challenges, plain_http, domains, tls_port })))
}

async fn handle(
    State(state): State<Arc<Http01>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET
        && let Some(token) = uri.path().strip_prefix(CHALLENGE_PREFIX)
    {
        return challenge_answer(&state.challenges, token);
    }
    // A request with a session is never redirected: a redirect would teach the client that plain HTTP works, and the
    // client would send the credential again.
    if carries_session(&headers, uri.path()) && !state.plain_http.allows(peer.ip(), false, headers.contains_key(header::ORIGIN)) {
        return refuse(403, "insecure_transport", INSECURE_TRANSPORT);
    }
    redirect(&state, &headers, &uri)
}

/// `200` with the key authorization of a live challenge, else `404`.
fn challenge_answer(challenges: &Challenges, token: &str) -> Response {
    let valid = !token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && token.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    let Some(answer) = valid.then(|| challenges.answer(token)).flatten() else {
        return refuse(404, "not_found", "no such challenge");
    };
    let mut response = Response::new(Body::from(answer));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    response
}

/// True for a request that gives or reads a session: an `Authorization` header, `/api/auth` and below it, or `/ws`.
fn carries_session(headers: &HeaderMap, path: &str) -> bool {
    headers.contains_key(header::AUTHORIZATION) || path == "/api/auth" || path.starts_with("/api/auth/") || path == "/ws"
}

/// The name of the `Host` header, in lower case and with no port. A name in brackets (an IP address) gives none.
fn requested_host(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::HOST)?.to_str().ok()?;
    if value.starts_with('[') {
        return None;
    }
    let name = value.split(':').next()?;
    Some(name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase())
}

/// `308` to HTTPS on a listed host: the host of the request when `domains` lists it, else the first domain. The path and
/// the query stay as given.
fn redirect(state: &Http01, headers: &HeaderMap, uri: &Uri) -> Response {
    let Some(first) = state.domains.first() else { return refuse(404, "not_found", "no such page") };
    let asked = requested_host(headers);
    let host = asked.as_ref().and_then(|name| state.domains.iter().find(|domain| *domain == name)).unwrap_or(first);
    let port = if state.tls_port == 443 { String::new() } else { format!(":{}", state.tls_port) };
    let target = uri.path_and_query().map_or("/", |parts| parts.as_str());
    let target = if target.starts_with('/') { target } else { "/" };
    let Ok(location) = HeaderValue::from_str(&format!("https://{host}{port}{target}")) else {
        return refuse(400, "invalid_request", "the request target is not valid");
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::PERMANENT_REDIRECT;
    response.headers_mut().insert(header::LOCATION, location);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, routing::get};
    use tower::ServiceExt as _;

    const OUTSIDE: &str = "192.0.2.9:50000";

    fn plain(ranges: &[&str]) -> PlainHttpPeers {
        PlainHttpPeers::LoopbackAndProxies(ranges.iter().map(|range| range.parse().unwrap()).collect())
    }

    fn router(challenges: Challenges, plain_http: PlainHttpPeers, domains: &[&str], tls_port: u16) -> Router {
        http01_router(challenges, plain_http, domains.iter().map(|name| (*name).to_owned()).collect(), tls_port)
    }

    async fn send(router: &Router, peer: &str, request: axum::http::request::Builder) -> axum::http::Response<Body> {
        let mut request = request.body(Body::empty()).unwrap();
        request.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        router.clone().oneshot(request).await.unwrap()
    }

    async fn text(response: axum::http::Response<Body>) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn header_of<'a>(response: &'a axum::http::Response<Body>, name: &str) -> Option<&'a str> {
        response.headers().get(name).map(|value| value.to_str().unwrap())
    }

    fn session_requests() -> Vec<axum::http::request::Builder> {
        vec![
            Request::get("/api/notes/x").header("host", "a.example").header("authorization", "Bearer x"),
            Request::post("/api/auth/sign-in").header("host", "a.example"),
            Request::get("/api/auth").header("host", "a.example"),
            Request::get("/ws")
                .header("host", "a.example")
                .header("connection", "upgrade")
                .header("upgrade", "websocket")
                .header("sec-websocket-version", "13")
                .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ]
    }

    /// H1: a session from an outside peer on port 80 gets 403 and never a redirect; a loopback peer and a trusted peer
    /// get the redirect, which is no use to a session but is the normal answer.
    #[tokio::test]
    async fn port_80_refuses_a_session_from_an_outside_peer() {
        let app = router(Challenges::default(), plain(&["10.0.0.0/8"]), &["a.example"], 443);
        for request in session_requests() {
            let response = send(&app, OUTSIDE, request).await;
            assert_eq!(response.status(), 403);
            assert!(response.headers().get("location").is_none(), "no redirect of a session");
            let body = text(response).await;
            let json: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(json["error"]["code"], "insecure_transport", "{body}");
        }
        for peer in ["127.0.0.1:50000", "10.1.2.3:50000", "[::1]:50000"] {
            for request in session_requests() {
                let response = send(&app, peer, request).await;
                assert_eq!(response.status(), 308, "{peer}");
                assert_eq!(header_of(&response, "location").map(|value| value.starts_with("https://a.example/")), Some(true), "{peer}");
            }
        }
        let response = send(&app, OUTSIDE, Request::get("/api/authority").header("host", "a.example")).await;
        assert_eq!(response.status(), 308, "the twin: `/api/authority` is not below `/api/auth`");
        let response = send(&app, OUTSIDE, Request::get("/api/notes/x").header("host", "a.example")).await;
        assert_eq!(response.status(), 308, "the twin: no session, no refusal");
    }

    /// H2: the redirect goes to a listed host only, keeps the path and the query, and names a port that is not 443.
    #[tokio::test]
    async fn port_80_redirects_the_rest() {
        let app = router(Challenges::default(), plain(&[]), &["a.example", "b.example"], 443);
        let go = |app: Router, host: Option<&'static str>, target: &'static str| async move {
            let mut request = Request::get(target);
            if let Some(host) = host {
                request = request.header("host", host);
            }
            let response = send(&app, OUTSIDE, request).await;
            assert_eq!(header_of(&response, "strict-transport-security"), Some("max-age=31536000"));
            assert_eq!(response.status(), 308);
            let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
            assert_eq!(text(response).await, "", "the body is empty");
            location
        };
        assert_eq!(go(app.clone(), Some("a.example"), "/a/b?c=d").await, "https://a.example/a/b?c=d");
        assert_eq!(go(app.clone(), Some("evil.example"), "/a/b?c=d").await, "https://a.example/a/b?c=d");
        assert_eq!(go(app.clone(), Some("B.Example:80"), "/a/b?c=d").await, "https://b.example/a/b?c=d");
        assert_eq!(go(app.clone(), Some("evil.example:80"), "/").await, "https://a.example/");
        assert_eq!(go(app.clone(), None, "/x").await, "https://a.example/x");
        assert_eq!(go(app.clone(), Some("[::1]:80"), "/x").await, "https://a.example/x");
        assert_eq!(go(app.clone(), Some("a.example"), "//evil.example/x").await, "https://a.example//evil.example/x", "no open redirect");
        assert_eq!(go(app.clone(), Some("a.example"), "*").await, "https://a.example/");
        let odd = router(Challenges::default(), plain(&[]), &["a.example", "b.example"], 8443);
        assert_eq!(go(odd, Some("a.example"), "/a/b?c=d").await, "https://a.example:8443/a/b?c=d");
    }

    /// H3: a live token gets its answer from each peer; an unknown token and a bad token get 404; a POST is no answer.
    #[tokio::test]
    async fn port_80_answers_the_challenge() {
        let challenges = Challenges::default();
        challenges.put("tok-1_A", "tok-1_A.thumb");
        let app = router(challenges.clone(), plain(&[]), &["a.example"], 443);
        let live = Request::get("/.well-known/acme-challenge/tok-1_A").header("host", "a.example");
        let response = send(&app, OUTSIDE, live).await;
        assert_eq!(response.status(), 200);
        assert!(header_of(&response, "content-type").is_some_and(|value| value.starts_with("text/plain")));
        assert_eq!(text(response).await, "tok-1_A.thumb");
        for target in [
            "/.well-known/acme-challenge/unknown",
            "/.well-known/acme-challenge/a/b",
            "/.well-known/acme-challenge/tok-1_A.",
            "/.well-known/acme-challenge/tok.1",
            "/.well-known/acme-challenge/",
            "/.well-known/acme-challenge/%74ok-1_A",
        ] {
            let response = send(&app, OUTSIDE, Request::get(target).header("host", "a.example")).await;
            assert_eq!(response.status(), 404, "{target}");
        }
        let long = format!("/.well-known/acme-challenge/{}", "a".repeat(129));
        assert_eq!(send(&app, OUTSIDE, Request::get(long).header("host", "a.example")).await.status(), 404, "a token of 129 bytes");
        let post = Request::post("/.well-known/acme-challenge/tok-1_A").header("host", "a.example");
        let response = send(&app, OUTSIDE, post).await;
        assert_eq!(response.status(), 308, "a POST is not the answer");
        challenges.remove("tok-1_A");
        let live = Request::get("/.well-known/acme-challenge/tok-1_A").header("host", "a.example");
        assert_eq!(send(&app, OUTSIDE, live).await.status(), 404, "a withdrawn challenge");
    }

    /// H4: the TLS router marks each request and adds HSTS to each answer, and keeps an HSTS that a handler sets.
    #[tokio::test]
    async fn the_tls_router_marks_and_adds_hsts() {
        async fn marked(request: Request) -> String {
            request.extensions().get::<TlsTransport>().is_some().to_string()
        }
        async fn own() -> ([(&'static str, &'static str); 1], &'static str) {
            ([("strict-transport-security", "max-age=1")], "own")
        }
        let app = Router::new().route("/marked", get(marked)).route("/own", get(own));
        let plain_app = app.clone();
        let response = plain_app.oneshot(Request::get("/marked").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(text(response).await, "false", "the twin: no marker without the TLS router");
        let app = tls_router(app);
        let response = app.clone().oneshot(Request::get("/marked").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(header_of(&response, "strict-transport-security"), Some(HSTS));
        assert_eq!(text(response).await, "true");
        let response = app.clone().oneshot(Request::get("/own").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(header_of(&response, "strict-transport-security"), Some("max-age=1"));
        let response = app.oneshot(Request::get("/missing").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), 404);
        assert_eq!(header_of(&response, "strict-transport-security"), Some(HSTS), "a 404 has HSTS too");
    }
}
