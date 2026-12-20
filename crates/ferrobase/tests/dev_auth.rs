//! Sign-in in `ferrobase dev` after part 1c (spec 19 of 5e, Task 35, S19): the rule for a native sign-in over plain
//! HTTP (a request with no `Origin` comes from the loopback host or from a device of `--lan`), the rule of 1c for a
//! browser, and a token that a phone on the LAN address uses. The users are made through the control socket of the
//! session, as the CLI makes them (`common::token_for` makes one). Each wait is on an answer; `HANG_GUARD` is a failure.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[path = "common/dev.rs"]
#[expect(dead_code, reason = "the harness is shared with the other tests of the dev session")]
mod dev;

use std::{net::IpAddr, sync::Arc};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, header},
};
use dev::{Harness, copy_app, repo};
use ferrobase::dev::{lan::Lan, tls::prepare};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tower::ServiceExt;

const LOCALHOST: &str = "127.0.0.1";
/// The address of a phone that the session lists, and one that it does not.
const LISTED: &str = "10.9.9.9";
const UNLISTED: &str = "10.9.9.8";
/// A public URL of a LAN address over plain HTTP: the rule of 1c refuses a browser for it.
const PLAIN_LAN_URL: &str = "http://192.168.1.5:8080";
const SIGN_IN: &str = "/api/auth/sign-in";
const PASSWORD: &str = "a long password of a test user";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn example() -> std::path::PathBuf {
    repo().join("example")
}

/// A session on a copy of the example app whose "LAN" listener answers `devices`, with the options that `edit` changes.
async fn start(devices: &[&str], edit: impl FnOnce(&mut ferrobase::dev::session::SessionOptions)) -> Harness {
    let devices: Vec<IpAddr> = devices.iter().map(|device| ip(device)).collect();
    Harness::start(&example(), &[], move |options| {
        options.lan = Some(Lan { address: ip(LOCALHOST), devices });
        edit(options);
    })
    .await
}

/// Makes the user `name` through the control socket of the session, and gives its email.
async fn make_user(h: &Harness, name: &str) -> String {
    let (data, name) = (h.data.clone(), name.to_string());
    ferrobase_log::spawn_blocking(move || {
        common::token_for(&data, &name);
        format!("{name}@example.test")
    })
    .await
    .unwrap()
}

/// What an answer of the auth router says: its status, its error code (empty with none), and its body.
struct Answer {
    status: u16,
    code: String,
    body: Value,
    cookie: Option<String>,
}

fn sign_in_request(email: &str, origin: Option<&str>) -> Request<Body> {
    let mut request = Request::post(SIGN_IN).header(header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    request.body(Body::from(json!({"name": email, "password": PASSWORD}).to_string())).unwrap()
}

/// A sign-in of `email` sent to the auth router of the session alone (no guard of a listener before it), as a
/// connection from `peer`.
async fn sign_in_from(h: &Harness, peer: &str, email: &str, origin: Option<&str>) -> Answer {
    let mut request = sign_in_request(email, origin);
    request.extensions_mut().insert(ConnectInfo(std::net::SocketAddr::new(ip(peer), 50_000)));
    let response =
        tokio::time::timeout(HANG_GUARD, h.api.clone().oneshot(request)).await.expect("no answer within the hang guard").unwrap();
    let status = response.status().as_u16();
    let cookie = response.headers().get(header::SET_COOKIE).and_then(|value| value.to_str().ok()).map(ToString::to_string);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    Answer { status, code: body["error"]["code"].as_str().unwrap_or_default().to_string(), body, cookie }
}

/// The status and the body of one HTTP request over `stream` (plain or TLS), with a JSON body.
async fn exchange<S: AsyncReadExt + AsyncWriteExt + Unpin>(stream: &mut S, host: &str, headers: &[(&str, String)], body: &str) -> Answer {
    let mut head =
        format!("POST {SIGN_IN} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    // A close with no TLS close_notify is an error of rustls after the answer; the bytes before it are the answer.
    let _ = tokio::time::timeout(HANG_GUARD, stream.read_to_end(&mut raw)).await.expect("no answer within the hang guard");
    let text = String::from_utf8_lossy(&raw).to_string();
    let status = text.split(' ').nth(1).unwrap_or_else(|| panic!("no status: {text:?}")).parse().unwrap();
    let cookie = text.lines().find(|line| line.to_ascii_lowercase().starts_with("set-cookie:")).map(ToString::to_string);
    // The answer is `Connection: close`, with a length or chunks: the JSON object is the part from the first `{`.
    let json_text = text.split_once("\r\n\r\n").map(|(_, body)| body).and_then(|body| body.find('{').map(|at| &body[at..])).unwrap_or("");
    let end = json_text.rfind('}').map_or(0, |at| at + 1);
    let body: Value = serde_json::from_str(&json_text[..end]).unwrap_or_default();
    Answer { status, code: body["error"]["code"].as_str().unwrap_or_default().to_string(), body, cookie }
}

#[tokio::test]
async fn a_native_sign_in_over_http_from_loopback_is_accepted() {
    let h = start(&[LISTED], |_| {}).await;
    let email = make_user(&h, "alice").await;
    let answer = sign_in_from(&h, LOCALHOST, &email, None).await;
    assert_eq!((answer.status, answer.code.as_str()), (200, ""), "{:?}", answer.body);
    assert!(answer.body["accessToken"].is_string() && answer.body["refreshToken"].is_string(), "{:?}", answer.body);
    assert!(answer.cookie.is_none(), "a native sign-in gets no cookie");
    // The same through the whole router of the loopback listener (its guard first).
    let response = h.request(sign_in_request(&email, None)).await;
    assert_eq!(response.status().as_u16(), 200);
    h.stop().await;
}

/// The "LAN" listener of the test is a second loopback port, so its peer is loopback too: the sign-in through it passes
/// the guard of the device list and the rule of the auth router. A device that the session lists, and is not loopback,
/// passes the auth router alone.
#[tokio::test]
async fn a_native_sign_in_from_a_listed_device_is_accepted() {
    let h = start(&[LOCALHOST, LISTED], |_| {}).await;
    let email = make_user(&h, "alice").await;
    let lan = h.lan_port.unwrap();
    let mut stream = TcpStream::connect((LOCALHOST, lan)).await.unwrap();
    let body = json!({"name": email, "password": PASSWORD}).to_string();
    let answer = exchange(&mut stream, &format!("{LOCALHOST}:{lan}"), &[], &body).await;
    assert_eq!((answer.status, answer.code.as_str()), (200, ""), "{:?}", answer.body);
    let from_device = sign_in_from(&h, LISTED, &email, None).await;
    assert_eq!((from_device.status, from_device.code.as_str()), (200, ""), "{:?}", from_device.body);
    h.stop().await;
}

/// S19: the auth router is called alone, with no guard before it: a peer that is not loopback and not listed gets the
/// refusal of 1c for an insecure transport, so the rule does not depend on the guard.
#[tokio::test]
async fn a_native_sign_in_from_an_unlisted_peer_is_refused() {
    let h = start(&[LISTED], |_| {}).await;
    let email = make_user(&h, "alice").await;
    let answer = sign_in_from(&h, UNLISTED, &email, None).await;
    assert_eq!((answer.status, answer.code.as_str()), (403, "insecure_transport"), "{:?}", answer.body);
    assert!(answer.body.get("accessToken").is_none() && answer.cookie.is_none(), "{:?}", answer.body);
    h.stop().await;
}

/// The review probe, on the session: an `Origin` that the hub allows (the loopback listener's own) does not make an
/// unlisted peer a browser that passes. The auth router alone refuses it, with the default public URL.
#[tokio::test]
async fn an_unlisted_peer_with_an_allowed_origin_is_refused() {
    let h = start(&[LISTED], |_| {}).await;
    let email = make_user(&h, "alice").await;
    let origin = format!("http://{LOCALHOST}:{}", h.port);
    let answer = sign_in_from(&h, UNLISTED, &email, Some(&origin)).await;
    assert_eq!((answer.status, answer.code.as_str()), (403, "insecure_transport"), "{:?}", answer.body);
    assert!(answer.body.get("accessToken").is_none() && answer.cookie.is_none(), "{:?}", answer.body);
    h.stop().await;
}

/// A browser on a LAN address over plain HTTP gets no token and no cookie, also from a listed device, with the DEFAULT
/// public URL (the loopback URL of the listener) that `dev` ships.
#[tokio::test]
async fn a_browser_on_the_lan_listener_with_the_default_public_url_is_refused() {
    let h = start(&[LISTED], |_| {}).await;
    let email = make_user(&h, "alice").await;
    let origin = format!("http://{LOCALHOST}:{}", h.port);
    let answer = sign_in_from(&h, LISTED, &email, Some(&origin)).await;
    assert_eq!((answer.status, answer.code.as_str()), (403, "insecure_transport"), "{:?}", answer.body);
    assert!(answer.body.get("accessToken").is_none() && answer.cookie.is_none(), "{:?}", answer.body);
    // The same device signs in as a native client.
    let native = sign_in_from(&h, LISTED, &email, None).await;
    assert_eq!(native.status, 200, "{:?}", native.body);
    h.stop().await;
}

/// An `https` public URL is not the transport of a request: a plain HTTP request of a peer that is not listed is refused
/// by the auth router also when the public URL is `https`.
#[tokio::test]
async fn an_https_public_url_does_not_open_a_plain_http_request_of_an_unlisted_peer() {
    let h =
        start(&[LISTED], |options| options.settings.auth.flags.push(("http.publicUrl".to_string(), format!("https://{LOCALHOST}")))).await;
    let email = make_user(&h, "alice").await;
    let native = sign_in_from(&h, UNLISTED, &email, None).await;
    assert_eq!((native.status, native.code.as_str()), (403, "insecure_transport"), "{:?}", native.body);
    let origin = format!("https://{LOCALHOST}");
    let browser = sign_in_from(&h, UNLISTED, &email, Some(&origin)).await;
    assert_eq!(browser.status, 403, "{:?}", browser.body);
    assert!(browser.body.get("accessToken").is_none() && browser.cookie.is_none(), "{:?}", browser.body);
    h.stop().await;
}

/// The marker of the TLS transport reaches the auth router through the router of a TLS listener: a native request of a
/// device on the TLS listener signs in with the whole guard in front, and the same peer on the plain router of the same
/// lists is refused by the auth router (the peer is in the lists of the guard, not in the device list of the auth rule).
/// The test machine has no second address, so the peer is set in the request (`ConnectInfo`) and the listener is not
/// opened: the test calls the routers that the listeners serve.
#[tokio::test]
async fn the_tls_marker_reaches_the_auth_router_from_a_peer_that_is_not_loopback() {
    let h = start(&[LISTED], |_| {}).await;
    let email = make_user(&h, "alice").await;
    let send = |router: axum::Router| {
        let email = email.clone();
        let port = h.port;
        async move {
            let mut request = sign_in_request(&email, None);
            request.headers_mut().insert(header::HOST, format!("{LOCALHOST}:{port}").parse().unwrap());
            request.extensions_mut().insert(ConnectInfo(std::net::SocketAddr::new(ip(UNLISTED), 50_000)));
            let response =
                tokio::time::timeout(HANG_GUARD, router.oneshot(request)).await.expect("no answer within the hang guard").unwrap();
            response.status().as_u16()
        }
    };
    assert_eq!(send(h.tls_router.clone()).await, 200, "the TLS router lost the marker");
    assert_eq!(send(h.plain_peers.clone()).await, 403, "the plain router must refuse the same peer");
    h.stop().await;
}

/// The rule of 1c: a browser (a request with an `Origin`) is refused when the public URL is plain HTTP on a host that is
/// not local. The origin here is the loopback listener's own (the hub lets it in), so the refusal is the rule and not an
/// origin check.
#[tokio::test]
async fn a_browser_sign_in_over_http_on_the_lan_address_is_refused_with_insecure_transport() {
    let h = start(&[LISTED], |options| options.settings.auth.flags.push(("http.publicUrl".to_string(), PLAIN_LAN_URL.to_string()))).await;
    let email = make_user(&h, "alice").await;
    let origin = format!("http://{LOCALHOST}:{}", h.port);
    let answer = sign_in_from(&h, LOCALHOST, &email, Some(&origin)).await;
    assert_eq!((answer.status, answer.code.as_str()), (403, "insecure_transport"), "{:?}", answer.body);
    assert!(answer.cookie.is_none(), "{:?}", answer.cookie);
    // A native client of a listed device still signs in on the same public URL.
    let native = sign_in_from(&h, LISTED, &email, None).await;
    assert_eq!(native.status, 200, "{:?}", native.body);
    h.stop().await;
}

/// A browser over TLS: the public URL is `https` (the harness picks the TLS port after the options, so the URL has no
/// port), and the session answers through its HTTPS listener with the cookie.
#[tokio::test]
async fn a_browser_sign_in_over_tls_with_a_public_url_of_the_tls_listener_is_accepted() {
    let ca_dir = dev::private_tempdir();
    let (ca, certificate) = prepare(&ca_dir.path().join("dev-ca"), None, time::OffsetDateTime::now_utc()).unwrap();
    let (dir, app, data) = copy_app(&example(), &[]);
    let tls = Some((ca.cert_pem().to_string(), certificate));
    let h = Harness::start_on_tls(&app, &data, vec![dir], tls, |options| {
        options.settings.auth.flags.push(("http.publicUrl".to_string(), format!("https://{LOCALHOST}")));
    })
    .await;
    let email = make_user(&h, "alice").await;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.cert_der().clone()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(ferrobase::dev::tls::provider())
        .with_protocol_versions(rustls::DEFAULT_VERSIONS)
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let port = h.tls_port.unwrap();
    let tcp = TcpStream::connect((LOCALHOST, port)).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost".to_string()).unwrap();
    let mut stream =
        tokio::time::timeout(HANG_GUARD, connector.connect(name, tcp)).await.expect("no handshake within the hang guard").unwrap();
    let body = json!({"name": email, "password": PASSWORD}).to_string();
    let origin = format!("https://localhost:{port}");
    let answer = exchange(&mut stream, &format!("localhost:{port}"), &[("Origin", origin)], &body).await;
    assert_eq!((answer.status, answer.code.as_str()), (200, ""), "{:?}", answer.body);
    assert!(answer.cookie.is_some_and(|line| line.contains("__Host-fb_refresh=")), "a browser over TLS gets the refresh cookie");
    assert!(answer.body["accessToken"].is_string(), "{:?}", answer.body);
    h.stop().await;
}

/// Spec 28, question 3: the `iss` of a token is the public URL, and the check of a token does not compare it with the
/// `Host` of the request. A token of the loopback public URL opens a socket on the "LAN" listener, whose host and port
/// are not the public URL's. (When 1c compared `iss` with the `Host`, this test would fail.)
#[tokio::test]
async fn a_token_is_accepted_on_a_host_that_is_not_the_public_url() {
    let h = start(&[LOCALHOST], |_| {}).await;
    let email = make_user(&h, "alice").await;
    let answer = sign_in_from(&h, LOCALHOST, &email, None).await;
    assert_eq!(answer.status, 200, "{:?}", answer.body);
    let token = answer.body["accessToken"].as_str().unwrap().to_string();
    let lan = h.lan_port.unwrap();
    assert_ne!(lan, h.port, "the LAN listener has a port of its own");
    let (_client, ready) = Client::connect_with_token(lan, &token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    h.stop().await;
}
