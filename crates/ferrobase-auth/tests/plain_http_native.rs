//! `PlainHttpPeers`: over plain HTTP, from a peer that is not loopback, the rule of `serve` (`LoopbackAndProxies`)
//! lets in only a peer in a trusted proxy range, and the rule of `dev` (`LoopbackAnd`) refuses a request with an
//! `Origin` and lets in a request with no `Origin` only from a listed peer. The rule reads the transport (the
//! `TlsTransport` marker) and the socket peer, never `X-Forwarded-For`, never the `Origin` as a proof and never the
//! public URL. The router is called directly with a peer address of the test, so no guard of a listener comes before it.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
use std::net::{IpAddr, SocketAddr};

use axum::{
    Router,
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

/// The rule of `serve` with two trusted proxy ranges.
fn proxies() -> PlainHttpPeers {
    PlainHttpPeers::LoopbackAndProxies(vec!["10.0.0.0/8".parse().unwrap(), "fd00::/8".parse().unwrap()])
}

/// How one sign-in arrives.
struct Arrival<'a> {
    peer: &'a str,
    origin: Option<&'a str>,
    forwarded: Option<&'a str>,
    tls: bool,
}

/// The status and the error code of one sign-in of `user`, sent to `router`.
async fn send(router: Router, arrival: Arrival<'_>, user: &TestUser) -> (u16, String) {
    let body = json!({"name": user.email, "password": user.password});
    let mut request = Request::post(SIGN_IN).header(header::CONTENT_TYPE, "application/json");
    if let Some(origin) = arrival.origin {
        request = request.header(header::ORIGIN, origin);
    }
    if let Some(forwarded) = arrival.forwarded {
        request = request.header("x-forwarded-for", forwarded);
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

/// One sign-in of `user` to a router of `auth` with `policy`.
async fn sign_in(auth: &TestAuth, policy: PlainHttpPeers, arrival: Arrival<'_>, user: &TestUser) -> (u16, String) {
    send(api(HttpState::new(auth.auth().clone(), auth.hub().clone()).with_plain_http(policy)), arrival, user).await
}

/// One sign-in of `user` to a router of `auth` that was given no rule.
async fn sign_in_default(auth: &TestAuth, arrival: Arrival<'_>, user: &TestUser) -> (u16, String) {
    send(api(HttpState::new(auth.auth().clone(), auth.hub().clone())), arrival, user).await
}

fn plain<'a>(peer: &'a str, origin: Option<&'a str>) -> Arrival<'a> {
    Arrival { peer, origin, forwarded: None, tls: false }
}

fn forwarded<'a>(peer: &'a str, header: &'a str) -> Arrival<'a> {
    Arrival { peer, origin: None, forwarded: Some(header), tls: false }
}

async fn start(url: &str) -> (TestAuth, TestUser) {
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", url)).await;
    let user = auth.make_user("member").await;
    (auth, user)
}

/// P1 (the rule of `serve`): over plain HTTP, loopback and a peer in a trusted proxy range pass, with or without an
/// `Origin` (a proxy forwards browsers too). An IPv4 peer in IPv6 form counts as the IPv4 address.
#[tokio::test]
async fn loopback_and_a_trusted_proxy_pass_over_plain_http() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for (peer, origin) in [
        ("127.0.0.1", None),
        ("::1", Some(LOOPBACK_URL)),
        ("10.1.2.3", None),
        ("10.1.2.3", Some(LOOPBACK_URL)),
        ("::ffff:10.1.2.3", None),
        ("fd00::7", None),
    ] {
        assert_eq!(sign_in(&auth, proxies(), plain(peer, origin), &user).await, (200, String::new()), "{peer} {origin:?}");
    }
}

/// P2: over plain HTTP, each other peer is `insecure_transport`, a browser and a native client, also an IPv4 peer in
/// IPv6 form and a link-local peer.
#[tokio::test]
async fn a_peer_outside_the_trusted_ranges_is_refused_over_plain_http() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for (peer, origin) in
        [("192.168.1.77", None), ("192.168.1.77", Some(LOOPBACK_URL)), ("::ffff:192.0.2.1", None), ("fe80::1", None), ("11.0.0.1", None)]
    {
        let (status, code) = sign_in(&auth, proxies(), plain(peer, origin), &user).await;
        assert_eq!((status, code.as_str()), (403, "insecure_transport"), "{peer} {origin:?}");
    }
}

/// P3: the rule reads the socket peer, never `X-Forwarded-For`: a peer outside the ranges that names a loopback or a
/// trusted address in the header is refused. The twin: a trusted proxy passes whatever client its header names.
#[tokio::test]
async fn x_forwarded_for_does_not_change_the_peer_of_the_rule() {
    let (auth, user) = start(LOOPBACK_URL).await;
    for header in ["127.0.0.1", "10.1.2.3", "127.0.0.1, 10.1.2.3"] {
        let (status, code) = sign_in(&auth, proxies(), forwarded("192.0.2.9", header), &user).await;
        assert_eq!((status, code.as_str()), (403, "insecure_transport"), "{header}");
    }
    assert_eq!(sign_in(&auth, proxies(), forwarded("10.1.2.3", "192.0.2.9"), &user).await, (200, String::new()));
}

/// P4: a request that a TLS listener marked passes from each peer with the rule of `serve`: the transport is the
/// proof, so the rule composes with a TLS listener.
#[tokio::test]
async fn a_request_over_tls_passes_the_rule_of_serve() {
    let (auth, user) = start(HTTPS_URL).await;
    let tls = |peer, origin| Arrival { peer, origin, forwarded: None, tls: true };
    assert_eq!(sign_in(&auth, proxies(), tls("192.0.2.9", None), &user).await, (200, String::new()));
    assert_eq!(sign_in(&auth, proxies(), tls("192.0.2.9", Some(HTTPS_URL)), &user).await, (200, String::new()));
}

/// P5: a router that was given no rule takes loopback only (it fails closed), and so does the rule of `serve` with no
/// trusted range. The twins: loopback passes.
#[tokio::test]
async fn with_no_rule_or_no_range_only_loopback_passes() {
    let (auth, user) = start(LOOPBACK_URL).await;
    assert_eq!(sign_in_default(&auth, plain("10.1.2.3", None), &user).await, (403, "insecure_transport".to_string()));
    assert_eq!(sign_in_default(&auth, plain("127.0.0.1", None), &user).await, (200, String::new()));
    let no_range = PlainHttpPeers::LoopbackAndProxies(Vec::new());
    assert_eq!(sign_in(&auth, no_range.clone(), plain("10.1.2.3", None), &user).await, (403, "insecure_transport".to_string()));
    assert_eq!(sign_in(&auth, no_range, plain("::1", None), &user).await, (200, String::new()));
}

/// P6: an open range holds each peer (the start of `serve` warns about it, Task 3).
#[tokio::test]
async fn an_open_range_lets_each_peer_in() {
    let (auth, user) = start(LOOPBACK_URL).await;
    let open = PlainHttpPeers::LoopbackAndProxies(vec!["0.0.0.0/0".parse().unwrap(), "::/0".parse().unwrap()]);
    assert_eq!(sign_in(&auth, open.clone(), plain("192.0.2.9", None), &user).await, (200, String::new()));
    assert_eq!(sign_in(&auth, open, plain("2001:db8::9", None), &user).await, (200, String::new()));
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
    let tls = |peer, origin| Arrival { peer, origin, forwarded: None, tls: true };
    assert_eq!(sign_in(&auth, listed(), tls("10.9.9.8", None), &user).await, (200, String::new()));
    assert_eq!(sign_in(&auth, listed(), tls("10.9.9.8", Some(HTTPS_URL)), &user).await, (200, String::new()));
}
