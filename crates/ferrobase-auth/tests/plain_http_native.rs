//! `PlainHttpPeers` (the seam that `ferrobase dev` uses): over plain HTTP, from a peer that is not loopback, a request
//! with an `Origin` is `insecure_transport`, and a request with no `Origin` passes only from a listed peer. The rule
//! reads the transport (the `TlsTransport` marker) and the socket peer, never the `Origin` as a proof and never the
//! public URL. The router is called directly with a peer address of the test, so no guard of a listener comes before it.
use std::net::{IpAddr, SocketAddr};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, header},
};
use ferrobase_auth::{
    http::{HttpState, PlainHttpPeers, TlsTransport, api},
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use serde_json::{Value, json};
use tower::ServiceExt;

const SIGN_IN: &str = "/api/auth/sign-in";
/// The public URL that `dev` has by default: a loopback origin over plain HTTP.
const LOOPBACK_URL: &str = "http://127.0.0.1:8080";
const HTTPS_URL: &str = "https://dev.example.test";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn listed() -> PlainHttpPeers {
    PlainHttpPeers::LoopbackAnd(vec![ip("10.9.9.9")])
}

/// How one sign-in arrives.
struct Arrival<'a> {
    peer: &'a str,
    origin: Option<&'a str>,
    tls: bool,
}

/// The status and the error code of one sign-in of `user`, sent to a router of `auth` with `policy`.
async fn sign_in(auth: &TestAuth, policy: PlainHttpPeers, arrival: Arrival<'_>, user: &TestUser) -> (u16, String) {
    let router = api(HttpState::new(auth.auth().clone(), auth.hub().clone()).with_plain_http(policy));
    let body = json!({"name": user.email, "password": user.password});
    let mut request = Request::post(SIGN_IN).header(header::CONTENT_TYPE, "application/json");
    if let Some(origin) = arrival.origin {
        request = request.header(header::ORIGIN, origin);
    }
    let mut request = request.body(Body::from(serde_json::to_vec(&body).unwrap())).unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::new(ip(arrival.peer), 50_000)));
    if arrival.tls {
        request.extensions_mut().insert(TlsTransport);
    }
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    (status, json["error"]["code"].as_str().unwrap_or_default().to_string())
}

fn plain<'a>(peer: &'a str, origin: Option<&'a str>) -> Arrival<'a> {
    Arrival { peer, origin, tls: false }
}

async fn start(url: &str) -> (TestAuth, TestUser) {
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", url)).await;
    let user = auth.make_user("member").await;
    (auth, user)
}

#[tokio::test]
async fn any_takes_each_peer_over_plain_http() {
    let (auth, user) = start(LOOPBACK_URL).await;
    assert_eq!(sign_in(&auth, PlainHttpPeers::Any, plain("10.9.9.9", None), &user).await, (200, String::new()));
    assert_eq!(sign_in(&auth, PlainHttpPeers::Any, plain("10.9.9.8", Some(LOOPBACK_URL)), &user).await, (200, String::new()));
}

#[tokio::test]
async fn a_native_client_passes_from_loopback_and_from_a_listed_peer_only() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for (peer, expected) in [
        ("127.0.0.1", (200, "")),
        ("::1", (200, "")),
        ("::ffff:127.0.0.1", (200, "")),
        ("10.9.9.9", (200, "")),
        ("::ffff:10.9.9.9", (200, "")),
        ("10.9.9.8", (403, "insecure_transport")),
        ("192.168.1.77", (403, "insecure_transport")),
    ] {
        let (status, code) = sign_in(&auth, listed(), plain(peer, None), &user).await;
        assert_eq!((status, code.as_str()), expected, "{peer}");
    }
}

/// The probe of the review: an `Origin` that the hub allows does not open the rule. A browser from a peer that is not
/// loopback is refused over plain HTTP, listed or not, with the public URL of `dev` by default.
#[tokio::test]
async fn a_browser_from_a_peer_that_is_not_loopback_is_refused_over_plain_http() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for peer in ["10.9.9.8", "10.9.9.9", "::ffff:10.9.9.9"] {
        let (status, code) = sign_in(&auth, listed(), plain(peer, Some(LOOPBACK_URL)), &user).await;
        assert_eq!((status, code.as_str()), (403, "insecure_transport"), "{peer}");
    }
    // The browser of this host keeps the rule of 1c: the public URL is loopback, so it signs in.
    assert_eq!(sign_in(&auth, listed(), plain("127.0.0.1", Some(LOOPBACK_URL)), &user).await, (200, String::new()));
}

/// The public URL is not the transport: an `https` public URL does not open plain HTTP to a peer that is not listed.
#[tokio::test]
async fn an_https_public_url_does_not_open_a_plain_http_request() {
    let (auth, user) = start(HTTPS_URL).await;
    assert_eq!(sign_in(&auth, listed(), plain("10.9.9.8", None), &user).await, (403, "insecure_transport".to_string()));
    assert_eq!(sign_in(&auth, listed(), plain("10.9.9.8", Some(HTTPS_URL)), &user).await, (403, "insecure_transport".to_string()));
    assert_eq!(sign_in(&auth, listed(), plain("10.9.9.9", None), &user).await, (200, String::new()));
}

/// A request that a TLS listener marked is not limited by the list: the transport is the proof.
#[tokio::test]
async fn a_request_over_tls_is_not_limited() {
    let (auth, user) = start(HTTPS_URL).await;
    let tls = |peer, origin| Arrival { peer, origin, tls: true };
    assert_eq!(sign_in(&auth, listed(), tls("10.9.9.8", None), &user).await, (200, String::new()));
    assert_eq!(sign_in(&auth, listed(), tls("10.9.9.8", Some(HTTPS_URL)), &user).await, (200, String::new()));
}
