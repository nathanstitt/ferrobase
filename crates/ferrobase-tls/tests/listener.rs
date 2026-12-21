//! Tests of the resolver and the TLS listener (part 1e-8, Task 3): the certificate of a name, the ALPN rules, the head
//! limit after the handshake, the cut of the HTTP/2 preface, the handshake limit and the bound of the queue.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::routing::get;
use axum::serve::ListenerExt;
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_tls::certified::{Certified, parse_chain_and_key};
use ferrobase_tls::listener::{ListenerLimits, TlsIo, TlsListener, bind_all, keep_socket, server_config};
use ferrobase_tls::resolver::{ACME_TLS_ALPN, CertResolver};
use rcgen::{CertificateParams, CustomExtension, KeyPair};
use rustls::ClientConfig;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing.
const LEAF_KEY_PEM: &str = include_str!("fixtures/test-only-leaf.pem");
const OTHER_KEY_PEM: &str = include_str!("fixtures/test-only-other.pem");

/// The hour of the twins: a limit that no test reaches.
const HOUR: Duration = Duration::from_secs(3_600);

/// The preface of HTTP/2 (RFC 9113, section 3.4).
const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// A certificate of a test with its DER, to tell which certificate a handshake gave.
struct Leaf {
    der: CertificateDer<'static>,
    certified: Certified,
}

/// A self-signed leaf of `name` on a fixed key. With `acme` it has the identifier extension of TLS-ALPN-01.
fn leaf(name: &str, key_pem: &str, acme: bool) -> Leaf {
    let key = KeyPair::from_pem(key_pem).expect("key");
    let mut params = CertificateParams::new(vec![name.to_owned()]).expect("params");
    if acme {
        params.custom_extensions.push(CustomExtension::new_acme_identifier(&[7; 32]));
    }
    let cert = params.self_signed(&key).expect("cert");
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    // `rustls` cannot check the pair of a certificate with a critical extension that it does not know, so the
    // validation certificate is built with no check, as the ACME code of a later task builds it.
    let certified = if acme {
        let signing = rustls::crypto::ring::sign::any_supported_type(&key_der).expect("a signing key");
        let key = Arc::new(rustls::sign::CertifiedKey::new(vec![cert.der().clone()], signing));
        Certified { key, not_before_ms: 0, not_after_ms: i64::MAX }
    } else {
        parse_chain_and_key(cert.pem().as_bytes(), key_der).expect("certified")
    };
    Leaf { der: cert.der().clone(), certified }
}

/// A client that accepts each certificate: the tests check which certificate the server picked, so a failed handshake
/// is always a decision of the server. The signature is not checked either: the validation certificate has a critical
/// extension that the verifier of webpki refuses to parse, as a real validator must read it itself.
#[derive(Debug)]
struct AcceptAll;

impl ServerCertVerifier for AcceptAll {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ferrobase_tls::provider().signature_verification_algorithms.supported_schemes()
    }
}

fn connector(alpn: &[&[u8]]) -> TlsConnector {
    let mut config = ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAll))
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    TlsConnector::from(Arc::new(config))
}

/// Runs `future` and fails the test when it does not end within `HANG_GUARD` (a failure path only).
async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ended within HANG_GUARD")
}

/// A TLS client: the handshake with the server name `sni` and the ALPN list `alpn`.
async fn connect(addr: SocketAddr, sni: ServerName<'static>, alpn: &[&[u8]]) -> std::io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(addr).await?;
    guard(connector(alpn).connect(sni, tcp)).await
}

fn dns(name: &'static str) -> ServerName<'static> {
    ServerName::try_from(name).expect("a DNS name")
}

/// The first certificate that the server gave.
fn peer_der(stream: &TlsStream<TcpStream>) -> Vec<u8> {
    let certificates = stream.get_ref().1.peer_certificates().expect("the server gave a certificate");
    certificates.first().expect("a certificate").as_ref().to_vec()
}

fn alpn_of(stream: &TlsStream<TcpStream>) -> Option<Vec<u8>> {
    stream.get_ref().1.alpn_protocol().map(<[u8]>::to_vec)
}

/// Writes one request of HTTP/1.1 and reads the answer to its end: the status and the body.
async fn get_path(stream: &mut TlsStream<TcpStream>, path: &str) -> (u16, String) {
    let request = format!("GET {path} HTTP/1.1\r\nHost: a.example\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut answer = Vec::new();
    // The server closes with no `close_notify` after `Connection: close`: the bytes that came are the answer.
    let _ = guard(stream.read_to_end(&mut answer)).await;
    let text = String::from_utf8(answer).expect("text");
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    let status = head.split(' ').nth(1).expect("a status").parse().expect("a number");
    (status, body.to_owned())
}

/// The bytes that the server sends until it closes (an end or an error).
async fn read_until_closed(mut stream: impl AsyncReadExt + Unpin) -> Vec<u8> {
    let mut data = Vec::new();
    let _ = guard(stream.read_to_end(&mut data)).await;
    data
}

struct Served {
    addr: SocketAddr,
    handshakes: Arc<std::sync::atomic::AtomicUsize>,
    started: watch::Receiver<usize>,
    waiting: watch::Receiver<usize>,
}

/// A server on `127.0.0.1:0` whose router answers `GET /peer` with the peer address of `ConnectInfo`.
async fn serve(resolver: CertResolver, limits: ListenerLimits) -> Served {
    let tcp = bind_all(&[IpAddr::V4(Ipv4Addr::LOCALHOST)], 0, false).await.expect("bind");
    let addr = tcp.first().expect("a listener").local_addr().expect("address");
    let listener = TlsListener::new(tcp, server_config(resolver).expect("config"), limits);
    let (handshakes, started, waiting) = (listener.handshakes(), listener.started_watch(), listener.waiting_watch());
    let router = Router::new().route("/peer", get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }));
    let listener = listener.tap_io(keep_socket as fn(&mut TlsIo));
    ferrobase_spawn::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await });
    Served { addr, handshakes, started, waiting }
}

fn limits(handshake: Duration, head: Duration, pending: usize) -> ListenerLimits {
    ListenerLimits { handshake, head, pending, ..ListenerLimits::serve() }
}

/// A resolver of `a.example` and `b.example` with a certificate each, and the two leaves.
fn two_names() -> (CertResolver, Leaf, Leaf) {
    let (a, b) = (leaf("a.example", LEAF_KEY_PEM, false), leaf("b.example", OTHER_KEY_PEM, false));
    let resolver = CertResolver::new(vec!["a.example".to_owned(), "b.example".to_owned()]);
    assert!(resolver.set("a.example", a.certified.clone()));
    assert!(resolver.set("b.example", b.certified.clone()));
    (resolver, a, b)
}

#[tokio::test]
async fn b6_connect_info_reaches_the_handler() {
    let (resolver, _, _) = two_names();
    let served = serve(resolver, limits(HOUR, HOUR, 4)).await;
    let mut stream = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("handshake");
    let local = stream.get_ref().0.local_addr().expect("local address");
    let (status, body) = get_path(&mut stream, "/peer").await;
    assert_eq!(status, 200);
    assert_eq!(body, local.to_string());
}

#[tokio::test]
async fn b7_dual_stack_binds() {
    let addresses = [IpAddr::V4(Ipv4Addr::UNSPECIFIED), IpAddr::V6(Ipv6Addr::UNSPECIFIED)];
    let listeners = bind_all(&addresses, 0, true).await.expect("bind");
    assert_eq!(listeners.len(), 2, "this host binds 0.0.0.0 and :: on one port");
    let port = listeners[0].local_addr().expect("address").port();
    assert_eq!(listeners[1].local_addr().expect("address").port(), port);
    // Each family reaches its own listener: with `IPV6_V6ONLY` the `::` listener does not take the IPv4 connection.
    let v4 = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.expect("connect v4");
    let v6 = TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.expect("connect v6");
    let (_, from4) = guard(listeners[0].accept()).await.expect("accept v4");
    let (_, from6) = guard(listeners[1].accept()).await.expect("accept v6");
    assert_eq!(from4, v4.local_addr().expect("address"));
    assert_eq!(from6, v6.local_addr().expect("address"));
}

#[tokio::test]
async fn bind_all_takes_one_port_for_port_zero_and_the_given_port_otherwise() {
    let loopback = [IpAddr::V4(Ipv4Addr::LOCALHOST)];
    let first = bind_all(&loopback, 0, false).await.expect("bind");
    let port = first[0].local_addr().expect("address").port();
    assert_ne!(port, 0);
    // The port is taken now: a bind of it fails with the address in the error, also when the list is the default one.
    let error = bind_all(&loopback, port, true).await.expect_err("the port is taken");
    assert_eq!(error, ferrobase_tls::TlsError::Bind(SocketAddr::new(loopback[0], port)));
}

#[tokio::test]
async fn bind_all_with_no_listener_is_an_error() {
    let error = bind_all(&[], 0, true).await.expect_err("an empty list binds nothing");
    assert_eq!(error.code(), "bind");
    assert_eq!(error.to_string(), "cannot listen on 0.0.0.0:0");
}

#[tokio::test]
async fn the_name_picks_the_certificate() {
    let (resolver, a, b) = two_names();
    let served = serve(resolver.clone(), limits(HOUR, HOUR, 4)).await;
    let http = &[b"http/1.1".as_slice()];

    let stream = connect(served.addr, dns("a.example"), http).await.expect("a.example");
    assert_eq!(peer_der(&stream), a.der.as_ref());
    let stream = connect(served.addr, dns("b.example"), http).await.expect("b.example");
    assert_eq!(peer_der(&stream), b.der.as_ref());
    // The client sends no name for an IP address: the certificate of the first name.
    let stream = connect(served.addr, ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into()), http).await.expect("no name");
    assert_eq!(peer_der(&stream), a.der.as_ref());
    // The name of the client is compared in lower case and with one trailing dot taken away.
    let stream = connect(served.addr, dns("B.Example."), http).await.expect("B.Example.");
    assert_eq!(peer_der(&stream), b.der.as_ref());
    // An unknown name aborts the handshake.
    connect(served.addr, dns("c.example"), http).await.expect_err("c.example is not managed");
    assert!(!resolver.set("c.example", a.certified.clone()), "a name that is not managed takes no certificate");
    connect(served.addr, dns("c.example"), http).await.expect_err("c.example still fails");
}

#[tokio::test]
async fn a_name_set_after_the_start_is_served_at_the_next_handshake() {
    let (a, b) = (leaf("a.example", LEAF_KEY_PEM, false), leaf("b.example", OTHER_KEY_PEM, false));
    let resolver = CertResolver::new(vec!["a.example".to_owned(), "b.example".to_owned()]);
    assert!(resolver.current("b.example").is_none());
    assert!(resolver.set("a.example", a.certified.clone()));
    let served = serve(resolver.clone(), limits(HOUR, HOUR, 4)).await;
    let http = &[b"http/1.1".as_slice()];

    // A managed name with no certificate yet fails the handshake.
    connect(served.addr, dns("b.example"), http).await.expect_err("b.example has no certificate yet");
    assert!(resolver.set("b.example", b.certified.clone()));
    let stream = connect(served.addr, dns("b.example"), http).await.expect("b.example is set");
    assert_eq!(peer_der(&stream), b.der.as_ref());

    // A new certificate replaces the old one at the next handshake, and the watch of the name sees it.
    let watched = resolver.watch("a.example").expect("a managed name");
    let renewed = leaf("a.example", LEAF_KEY_PEM, false);
    assert!(resolver.set("A.EXAMPLE.", renewed.certified.clone()));
    assert!(watched.has_changed().expect("the sender is alive"));
    let stream = connect(served.addr, dns("a.example"), http).await.expect("a.example renewed");
    assert_eq!(peer_der(&stream), renewed.der.as_ref());
    assert!(resolver.watch("c.example").is_none());
}

#[tokio::test]
async fn single_serves_one_certificate_for_each_name_and_for_none() {
    let a = leaf("a.example", LEAF_KEY_PEM, false);
    let resolver = CertResolver::single(vec!["a.example".to_owned(), "b.example".to_owned()], a.certified.clone());
    let served = serve(resolver.clone(), limits(HOUR, HOUR, 4)).await;
    let http = &[b"http/1.1".as_slice()];
    for name in ["a.example", "b.example"] {
        let stream = connect(served.addr, dns(name), http).await.expect("a managed name");
        assert_eq!(peer_der(&stream), a.der.as_ref());
    }
    let stream = connect(served.addr, ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into()), http).await.expect("no name");
    assert_eq!(peer_der(&stream), a.der.as_ref());
    connect(served.addr, dns("c.example"), http).await.expect_err("c.example is not managed");

    let renewed = leaf("a.example", LEAF_KEY_PEM, false);
    resolver.set_all(renewed.certified.clone());
    for name in ["a.example", "b.example"] {
        let stream = connect(served.addr, dns(name), http).await.expect("a managed name");
        assert_eq!(peer_der(&stream), renewed.der.as_ref());
    }
    assert_eq!(resolver.names(), ["a.example", "b.example"]);
    assert!(!format!("{resolver:?}").contains("Certified"), "the debug text holds the names only");
}

#[tokio::test]
async fn the_alpn_rules() {
    let (resolver, a, _) = two_names();
    let validation = leaf("a.example", OTHER_KEY_PEM, true);
    let served = serve(resolver.clone(), limits(HOUR, HOUR, 8)).await;
    let acme: &[&[u8]] = &[ACME_TLS_ALPN];

    // `acme-tls/1` alone with no live challenge: the handshake fails, and the real certificate is never given.
    connect(served.addr, dns("a.example"), acme).await.expect_err("no challenge");

    // `acme-tls/1` alone with a live challenge: the validation certificate, then the stream closes with no byte.
    resolver.put_challenge("a.example", validation.certified.key.clone());
    let mut stream = connect(served.addr, dns("a.example"), acme).await.expect("a validation");
    assert_eq!(peer_der(&stream), validation.der.as_ref());
    assert_eq!(alpn_of(&stream).as_deref(), Some(ACME_TLS_ALPN));
    assert!(read_until_closed(&mut stream).await.is_empty(), "the server sends no byte of HTTP");
    // The challenge of another name does not serve this name.
    connect(served.addr, dns("b.example"), acme).await.expect_err("no challenge of b.example");

    // `acme-tls/1` beside `http/1.1`: the real certificate and `http/1.1`.
    let stream = connect(served.addr, dns("a.example"), &[ACME_TLS_ALPN, b"http/1.1"]).await.expect("both");
    assert_eq!(peer_der(&stream), a.der.as_ref());
    assert_eq!(alpn_of(&stream).as_deref(), Some(b"http/1.1".as_slice()));

    // `acme-tls/1` beside `h2`: the only protocol in common is `acme-tls/1`, with the real certificate (the list is not
    // `[acme-tls/1]` alone), and the server closes with no byte of HTTP.
    let mut stream = connect(served.addr, dns("a.example"), &[ACME_TLS_ALPN, b"h2"]).await.expect("acme and h2");
    assert_eq!(peer_der(&stream), a.der.as_ref());
    assert_eq!(alpn_of(&stream).as_deref(), Some(ACME_TLS_ALPN));
    assert!(read_until_closed(&mut stream).await.is_empty(), "the server sends no byte of HTTP");

    // Only `h2`: no protocol in common, so the handshake fails.
    connect(served.addr, dns("a.example"), &[b"h2"]).await.expect_err("h2 only");

    // `http/1.1` alone and no ALPN: a request is answered.
    for alpn in [&[b"http/1.1".as_slice()][..], &[]] {
        let mut stream = connect(served.addr, dns("a.example"), alpn).await.expect("http");
        assert_eq!(peer_der(&stream), a.der.as_ref());
        assert_eq!(get_path(&mut stream, "/peer").await.0, 200);
    }

    // After the withdraw, `acme-tls/1` alone fails again.
    resolver.withdraw("a.example");
    connect(served.addr, dns("a.example"), acme).await.expect_err("the challenge is withdrawn");
}

#[tokio::test]
async fn the_head_limit_runs_after_the_handshake() {
    let (resolver, _, _) = two_names();
    // A cut that no head can beat: the handshake ends (its limit is an hour), the client sends nothing, the server cuts.
    let served = serve(resolver.clone(), limits(HOUR, Duration::ZERO, 4)).await;
    let mut stream = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("the handshake ends");
    assert!(read_until_closed(&mut stream).await.is_empty(), "no answer comes before the cut");

    let served = serve(resolver, limits(HOUR, HOUR, 4)).await;
    let mut stream = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("the handshake ends");
    assert_eq!(get_path(&mut stream, "/peer").await.0, 200);
}

#[tokio::test]
async fn the_preface_of_http2_is_cut_after_the_handshake() {
    let (resolver, _, _) = two_names();
    // The head limit is an hour: only the check of the preface can cut the connection.
    let served = serve(resolver, limits(HOUR, HOUR, 8)).await;
    for alpn in [&[b"http/1.1".as_slice()][..], &[]] {
        let mut stream = connect(served.addr, dns("a.example"), alpn).await.expect("the handshake ends");
        stream.write_all(H2_PREFACE).await.expect("write");
        assert!(read_until_closed(&mut stream).await.is_empty(), "HTTP/2 gets no answer");

        let mut stream = connect(served.addr, dns("a.example"), alpn).await.expect("the handshake ends");
        assert_eq!(get_path(&mut stream, "/peer").await.0, 200, "the twin: HTTP/1.1 on the same listener");
    }
}

#[tokio::test]
async fn the_handshake_limit() {
    let (resolver, _, _) = two_names();
    // A client that opens TCP and sends no `ClientHello` is closed.
    let served = serve(resolver.clone(), limits(Duration::ZERO, HOUR, 4)).await;
    let mut silent = TcpStream::connect(served.addr).await.expect("tcp");
    assert!(read_until_closed(&mut silent).await.is_empty(), "the server sends nothing and closes");
    assert_eq!(served.handshakes.load(Ordering::Relaxed), 1);

    let served = serve(resolver, limits(HOUR, HOUR, 4)).await;
    let mut stream = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("handshake");
    assert_eq!(get_path(&mut stream, "/peer").await.0, 200);
}

/// One peer address cannot fill the places of the handshake queue: its cap is below them, for TLS and for port 80.
#[test]
fn the_cap_of_a_peer_is_below_the_handshake_places() {
    let serve = ListenerLimits::serve();
    assert_eq!(serve.max_per_peer, 32);
    assert!(serve.max_per_peer < serve.pending);
    assert_eq!(ferrobase_tls::conn_cap::MAX_PER_PEER, serve.max_per_peer, "port 80 has the same cap");
}

/// A server like `serve`, with the cap counter of its listener.
async fn serve_capped(resolver: CertResolver, max_open: usize, max_per_peer: usize) -> (Served, ferrobase_tls::conn_cap::ConnCap) {
    let tcp = bind_all(&[IpAddr::V4(Ipv4Addr::LOCALHOST)], 0, false).await.expect("bind");
    let addr = tcp.first().expect("a listener").local_addr().expect("address");
    let limits = ListenerLimits { max_open, max_per_peer, ..limits(HOUR, HOUR, 16) };
    let listener = TlsListener::new(tcp, server_config(resolver).expect("config"), limits);
    let (handshakes, started, waiting, cap) = (listener.handshakes(), listener.started_watch(), listener.waiting_watch(), listener.cap());
    let router = Router::new().route("/peer", get(|| async { "ok" }));
    let listener = listener.tap_io(keep_socket as fn(&mut TlsIo));
    ferrobase_spawn::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await });
    (Served { addr, handshakes, started, waiting }, cap)
}

/// A connection over the cap of the listener is closed with no byte, and counted; one under the cap is served. A place
/// comes back when its connection ends.
#[tokio::test]
async fn a_connection_over_the_cap_of_the_listener_is_refused() {
    let (resolver, _, _) = two_names();
    let (served, cap) = serve_capped(resolver, 2, 256).await;
    let _first = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("the first is under the cap");
    let _second = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("the second is under the cap");
    assert_eq!(cap.refused(), 0);

    let mut third = TcpStream::connect(served.addr).await.expect("tcp");
    assert!(read_until_closed(&mut third).await.is_empty(), "the third gets no byte");
    assert_eq!(cap.refused(), 1, "the refusal is counted");
    assert_eq!(cap.open(), 2);
}

/// The cap of one peer address: the connections of loopback are one peer.
#[tokio::test]
async fn a_connection_over_the_cap_of_the_peer_is_refused() {
    let (resolver, _, _) = two_names();
    let (served, cap) = serve_capped(resolver, 4096, 1).await;
    let _first = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("the first is under the cap");

    let mut second = TcpStream::connect(served.addr).await.expect("tcp");
    assert!(read_until_closed(&mut second).await.is_empty(), "the second gets no byte");
    assert_eq!(cap.refused(), 1);
    assert_eq!(cap.open(), 1);
}

/// Waits until `count` handshakes started.
async fn started(served: &Served, count: usize) {
    let mut watch = served.started.clone();
    guard(watch.wait_for(|started| *started >= count)).await.expect("the listener is alive");
}

#[tokio::test]
async fn the_queue_is_bounded() {
    let (resolver, a, _) = two_names();
    let served = serve(resolver.clone(), limits(HOUR, HOUR, 2)).await;
    // Two clients take the two places and send nothing.
    let first = TcpStream::connect(served.addr).await.expect("first");
    let _second = TcpStream::connect(served.addr).await.expect("second");
    started(&served, 2).await;
    // The third client sends a full `ClientHello`; the server takes it only when a place is free.
    let addr = served.addr;
    let third = ferrobase_spawn::spawn(async move { connect(addr, dns("a.example"), &[b"http/1.1"]).await });
    // The accept loop parks on the full queue: an event of the listener, so the next reads need no wait. Without the
    // bound the loop never parks, and this wait ends only at `HANG_GUARD`.
    let mut waiting = served.waiting.clone();
    guard(waiting.wait_for(|waiting| *waiting >= 1)).await.expect("the listener is alive");
    assert_eq!(served.handshakes.load(Ordering::Relaxed), 2, "two places are taken and the third handshake has not started");
    assert!(!third.is_finished(), "the third handshake waits for a place");
    // A place is free when the first silent client goes away; then the third handshake ends.
    drop(first);
    let stream = guard(third).await.expect("task").expect("the third handshake ends");
    assert_eq!(peer_der(&stream), a.der.as_ref());
    assert_eq!(served.handshakes.load(Ordering::Relaxed), 3);

    // The twin: with three places, the third handshake ends with no close.
    let served = serve(resolver, limits(HOUR, HOUR, 3)).await;
    let _first = TcpStream::connect(served.addr).await.expect("first");
    let _second = TcpStream::connect(served.addr).await.expect("second");
    started(&served, 2).await;
    let stream = connect(served.addr, dns("a.example"), &[b"http/1.1"]).await.expect("the third handshake ends");
    assert_eq!(peer_der(&stream), a.der.as_ref());
    assert_eq!(served.handshakes.load(Ordering::Relaxed), 3);
}

/// A socket of `bind_std` is close-on-exec on each Unix host, so that a child process of the server never inherits a
/// listening port (macOS has no `SOCK_CLOEXEC`), and it is non-blocking.
#[cfg(unix)]
#[test]
fn bind_std_is_close_on_exec_and_non_blocking() {
    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    let mut bound = 0;
    for address in ["127.0.0.1:0", "[::1]:0"] {
        // A host with no IPv6 refuses the second address; the first must bind.
        let Ok(socket) = ferrobase_tls::listener::bind_std(address.parse().unwrap()) else { continue };
        bound += 1;
        let fd_flags = FdFlag::from_bits_truncate(fcntl(&socket, FcntlArg::F_GETFD).unwrap());
        assert!(fd_flags.contains(FdFlag::FD_CLOEXEC), "{address}: not close-on-exec: {fd_flags:?}");
        let status = OFlag::from_bits_truncate(fcntl(&socket, FcntlArg::F_GETFL).unwrap());
        assert!(status.contains(OFlag::O_NONBLOCK), "{address}: blocking: {status:?}");
    }
    assert!(bound > 0, "no address bound");
}
