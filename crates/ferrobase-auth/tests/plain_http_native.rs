//! `PlainHttpNative` (the seam that `ferrobase dev` uses): a request with no `Origin` over a plain-HTTP public URL comes
//! from a loopback peer or a listed peer, or it is `insecure_transport`. The router is called directly with a peer
//! address of the test, so no guard of a listener comes before it.
use std::net::{IpAddr, SocketAddr};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, header},
};
use ferrobase_auth::{
    http::{HttpState, PlainHttpNative, api},
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use serde_json::{Value, json};
use tower::ServiceExt;

const SIGN_IN: &str = "/api/auth/sign-in";
const PLAIN: &str = "http://192.168.1.5:8080";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

/// The status and the error code of one sign-in of `user`, sent to a router of `auth` with `policy` from `peer`, with the
/// `Origin` `origin`.
async fn sign_in(auth: &TestAuth, policy: PlainHttpNative, peer: &str, origin: Option<&str>, user: &TestUser) -> (u16, String) {
    let router = api(HttpState::new(auth.auth().clone(), auth.hub().clone()).with_plain_http_native(policy));
    let body = json!({"name": user.email, "password": user.password});
    let mut request = Request::post(SIGN_IN).header(header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    let mut request = request.body(Body::from(serde_json::to_vec(&body).unwrap())).unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::new(ip(peer), 50_000)));
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    (status, json["error"]["code"].as_str().unwrap_or_default().to_string())
}

#[tokio::test]
async fn any_takes_each_peer_over_plain_http() {
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", PLAIN)).await;
    let user = auth.make_user("member").await;
    assert_eq!(sign_in(&auth, PlainHttpNative::Any, "10.9.9.9", None, &user).await, (200, String::new()));
}

#[tokio::test]
async fn peers_take_a_loopback_peer_and_a_listed_peer_only() {
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", PLAIN)).await;
    let user = auth.make_user("member").await;
    let policy = || PlainHttpNative::Peers(vec![ip("10.9.9.9")]);
    for (peer, expected) in [
        ("127.0.0.1", (200, "")),
        ("::1", (200, "")),
        ("10.9.9.9", (200, "")),
        ("::ffff:10.9.9.9", (200, "")),
        ("10.9.9.8", (403, "insecure_transport")),
        ("192.168.1.77", (403, "insecure_transport")),
    ] {
        let (status, code) = sign_in(&auth, policy(), peer, None, &user).await;
        assert_eq!((status, code.as_str()), expected, "{peer}");
    }
}

/// The policy is for plain HTTP only: over `https` an unlisted peer signs in (the transport is the proof).
#[tokio::test]
async fn peers_do_not_limit_a_native_client_over_https() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let policy = PlainHttpNative::Peers(vec![ip("10.9.9.9")]);
    assert_eq!(sign_in(&auth, policy, "10.9.9.8", None, &user).await, (200, String::new()));
}

/// A browser has its own rule (1c): the policy neither opens nor closes it. A listed peer with an `Origin` over plain
/// HTTP of a non-local host is still `insecure_transport`.
#[tokio::test]
async fn peers_leave_the_rule_of_a_browser_as_it_is() {
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", PLAIN)).await;
    let user = auth.make_user("member").await;
    let policy = PlainHttpNative::Peers(vec![ip("10.9.9.9")]);
    assert_eq!(sign_in(&auth, policy, "10.9.9.9", Some(PLAIN), &user).await, (403, "insecure_transport".to_string()));
}
