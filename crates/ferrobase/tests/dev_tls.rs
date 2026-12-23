//! `ferrobase dev --tls` (spec 14 of 5e, Task 32), in process: the session, an HTTPS listener (`TlsListener`) on a
//! second loopback port with the lists of the loopback listener and its own port, and a rustls client of the test
//! whose only root is the CA of a temporary directory. No test uses a trust store of the system or of the user. Each
//! wait is on a handshake, an HTTP answer, a frame or an event; `HANG_GUARD` is a failure, not a wait.
use crate::dev;
use crate::log_lines::test_log_all;

use std::{collections::BTreeSet, path::Path, sync::Arc};

use futures_util::SinkExt;

use dev::{Harness, copy_app, copy_native_app, repo};
use ferrobase::dev::{
    ca::DevCa,
    events::Event,
    tls::{CA_PATH, TLS_PORT_PATH, TlsListener, prepare, server_config},
};
use ferrobase_build::Platform;
use ferrobase_sync::test_support::HANG_GUARD;
use rustls::{ClientConfig, RootCertStore, pki_types::CertificateDer};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

/// The CA of a test, in a temporary directory, and the base64 text of the keys that must not leave the process.
struct TestCa {
    dir: tempfile::TempDir,
    cert: CertificateDer<'static>,
    /// The first line of the base64 text of `ca.key`.
    ca_key_text: String,
    /// The first 48 characters of the base64 text of the server key (PKCS #8).
    server_key_text: String,
    /// TLS review, item 5: other forms of the bytes of the private part of each key (DER), as a log line could write
    /// them: lower and upper case hex, and the `Debug` text of a byte slice (`12, 34, 56`).
    key_forms: Vec<String>,
}

/// The forms of 16 bytes of the private part of a PKCS #8 DER key (past its header) that [`TestCa::key_forms`] holds.
fn key_forms(der: &[u8]) -> Vec<String> {
    let part = &der[40..56];
    let hex: String = part.iter().map(|byte| format!("{byte:02x}")).collect();
    let debug = part.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    vec![hex.to_ascii_uppercase(), hex, debug]
}

/// A text of the dev page that `GET /` gives (the dev fixture has no native engine, so `/status` is 404 there).
const PAGE: &str = "name=\"ferrobase-dev\"";

/// Base64 (standard, with padding), as PEM writes a key.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, byte)| n | (u32::from(*byte) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                text.push(char::from(TABLE[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// A session on a copy of the dev fixture (or of the native fixture with an iOS engine) with an HTTPS listener, and
/// its CA.
async fn start(native: bool) -> (Harness, TestCa) {
    start_with(native, |_| {}).await
}

/// As [`start`], with the options that `edit` changes.
async fn start_with(native: bool, edit: impl FnOnce(&mut ferrobase::dev::session::SessionOptions)) -> (Harness, TestCa) {
    let ca_dir = ferrobase_testlog::private_tempdir();
    let (ca, certificate) = prepare(&ca_dir.path().join("dev-ca"), None, time::OffsetDateTime::now_utc()).unwrap();
    let key_pem = std::fs::read_to_string(ca_dir.path().join("dev-ca/ca.key")).unwrap();
    let ca_key_text = key_pem.lines().find(|line| !line.starts_with("-----")).unwrap().to_string();
    let server_key_text = base64(certificate.key.secret_der())[..48].to_string();
    let ca_key_der = {
        use rustls::pki_types::{PrivateKeyDer, pem::PemObject};
        PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).unwrap().secret_der().to_vec()
    };
    let key_forms = [key_forms(&ca_key_der), key_forms(certificate.key.secret_der())].concat();
    let test_ca = TestCa { dir: ca_dir, cert: ca.cert_der().clone(), ca_key_text, server_key_text, key_forms };
    let (dir, app, data) = if native { copy_native_app(&[]) } else { copy_app(&repo().join("e2e/fixture-dev"), &[]) };
    let tls = Some((ca.cert_pem().to_string(), certificate));
    let h = Harness::start_on_tls(&app, &data, vec![dir], tls, |options| {
        if native {
            options.native = vec![Platform::Ios];
        }
        edit(options);
    })
    .await;
    (h, test_ca)
}

/// A rustls client whose only root is `root`, for the versions `versions`.
fn connector(root: &CertificateDer<'static>, versions: &[&'static rustls::SupportedProtocolVersion]) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(root.clone()).unwrap();
    let config = ClientConfig::builder_with_provider(ferrobase::dev::tls::provider())
        .with_protocol_versions(versions)
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

fn trusting(ca: &TestCa) -> TlsConnector {
    connector(&ca.cert, rustls::DEFAULT_VERSIONS)
}

/// A TLS connection to `port` for the server name `name`.
async fn handshake(connector: &TlsConnector, port: u16, name: &str) -> std::io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    let name = rustls::pki_types::ServerName::try_from(name.to_string()).unwrap();
    tokio::time::timeout(HANG_GUARD, connector.connect(name, tcp)).await.expect("no handshake within the hang guard")
}

/// The status and the body of the request `head` (the request line and the headers, with no end line) over TLS.
async fn https(connector: &TlsConnector, port: u16, name: &str, head: &str) -> (u16, String) {
    let mut stream = handshake(connector, port, name).await.unwrap();
    stream.write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    // A close with no TLS close_notify is an error of rustls after the answer; the bytes before it are the answer.
    let _ = tokio::time::timeout(HANG_GUARD, stream.read_to_end(&mut answer)).await.expect("no answer within the hang guard");
    let text = String::from_utf8_lossy(&answer).to_string();
    let status = text.split(' ').nth(1).unwrap_or_else(|| panic!("no status: {text:?}")).parse().unwrap();
    (status, text)
}

/// A GET of `path` over TLS with `Host: localhost:<port>`.
async fn get(connector: &TlsConnector, port: u16, path: &str) -> (u16, String) {
    https(connector, port, "localhost", &format!("GET {path} HTTP/1.1\r\nHost: localhost:{port}")).await
}

#[tokio::test]
async fn https_and_wss_work_with_the_ca() {
    let (h, ca) = start(false).await;
    let port = h.tls_port.unwrap();
    let client = trusting(&ca);
    let (status, text) = https(&client, port, "localhost", &format!("GET / HTTP/1.1\r\nHost: localhost:{port}")).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(PAGE), "{text}");
    let (status, text) = https(&client, port, "127.0.0.1", &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}")).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(PAGE), "{text}");
    // The dev socket over TLS, with the page's own origin.
    let stream = handshake(&client, port, "localhost").await.unwrap();
    let mut request = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!(
        "wss://localhost:{port}/__ferrobase/dev/ws"
    ))
    .unwrap();
    request.headers_mut().insert("origin", format!("https://localhost:{port}").parse().unwrap());
    let (_socket, answer) =
        tokio::time::timeout(HANG_GUARD, tokio_tungstenite::client_async(request, stream)).await.expect("no upgrade").unwrap();
    assert_eq!(answer.status().as_u16(), 101);
    h.stop().await;
}

#[tokio::test]
async fn a_client_that_does_not_trust_the_ca_fails_the_handshake() {
    let (h, _ca) = start(false).await;
    let port = h.tls_port.unwrap();
    let other = ferrobase_testlog::private_tempdir();
    let other_ca = DevCa::load_or_create(&other.path().join("dev-ca"), time::OffsetDateTime::now_utc()).unwrap();
    let error = handshake(&connector(other_ca.cert_der(), rustls::DEFAULT_VERSIONS), port, "localhost").await.expect_err("a handshake");
    // The two CAs have one subject, so rustls finds the other CA and refuses its signature.
    assert!(error.to_string().contains("invalid peer certificate"), "{error}");
    h.stop().await;
}

/// TLS 1.1 cannot be tried with rustls as the client (it has no TLS 1.1): the config lists TLS 1.2 and 1.3 only, and
/// a client of each version gets that version.
#[tokio::test]
async fn the_server_config_has_tls_1_2_and_1_3_only() {
    let ca_dir = ferrobase_testlog::private_tempdir();
    let (ca, certificate) = prepare(&ca_dir.path().join("dev-ca"), None, time::OffsetDateTime::now_utc()).unwrap();
    let config = server_config(certificate).unwrap();
    let text = format!("{config:?}");
    assert!(text.contains("versions: [TLSv1_2, TLSv1_3]"), "{text}");
    assert!(!text.contains("PRIVATE"), "the config text has no key");
    let (_, certificate) = prepare(&ca_dir.path().join("dev-ca"), None, time::OffsetDateTime::now_utc()).unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let mut listener = TlsListener::new(tcp, certificate, ferrobase::dev::guard::Lists::loopback(port, false)).unwrap();
    let server = ferrobase_log::spawn(async move {
        loop {
            let (stream, _) = axum::serve::Listener::accept(&mut listener).await;
            drop(stream);
        }
    });
    for (version, want) in
        [(&rustls::version::TLS12, rustls::ProtocolVersion::TLSv1_2), (&rustls::version::TLS13, rustls::ProtocolVersion::TLSv1_3)]
    {
        let stream =
            handshake(&connector(ca.cert_der(), &[version]), port, "localhost").await.unwrap_or_else(|error| panic!("{want:?}: {error}"));
        assert_eq!(stream.get_ref().1.protocol_version(), Some(want));
    }
    server.abort();
}

#[tokio::test]
async fn a_slow_handshake_does_not_hold_the_next_connection() {
    let (h, ca) = start(false).await;
    let port = h.tls_port.unwrap();
    // Client A opens TCP and sends nothing.
    let silent = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (status, text) = get(&trusting(&ca), port, "/").await;
    assert_eq!(status, 200, "{text}");
    // A is still open: its handshake still waits (a server that ended it, at a limit, closed the socket).
    let mut byte = [0u8; 1];
    assert!(matches!(silent.try_read(&mut byte), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock), "A was closed");
    drop(silent);
    h.stop().await;
}

#[tokio::test]
async fn a_connection_that_sends_plain_http_to_the_tls_port_is_closed_and_the_listener_lives() {
    let (h, ca) = start(false).await;
    let port = h.tls_port.unwrap();
    let mut plain = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    plain.write_all(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let read = tokio::time::timeout(HANG_GUARD, plain.read_to_end(&mut answer)).await.expect("the connection was not closed");
    assert!(read.is_err() || !String::from_utf8_lossy(&answer).contains(PAGE), "plain HTTP got an answer: {answer:?}");
    let (status, text) = get(&trusting(&ca), port, "/").await;
    assert_eq!(status, 200, "{text}");
    h.stop().await;
}

/// Spec 13: the HTTPS listener has the guard of its HTTP twin with its own port.
#[tokio::test]
async fn the_guard_of_the_tls_listener_has_the_tls_port() {
    let (h, ca) = start(false).await;
    let (port, http) = (h.tls_port.unwrap(), h.port);
    let client = trusting(&ca);
    let ask = |head: String| {
        let client = client.clone();
        async move { https(&client, port, "localhost", &head).await.0 }
    };
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{port}")).await, 200);
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{http}")).await, 403, "the Host of the HTTP port");
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: https://localhost:{port}")).await, 200);
    // The scheme rule of 5d: http or https with the listener's own host and port.
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: http://localhost:{port}")).await, 200);
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: https://localhost:{http}")).await, 403);
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: https://evil.example")).await, 403);
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nSec-Fetch-Site: cross-site")).await, 403);
    // The HTTP listener does not take the origin of the HTTPS listener.
    let (status, _) = h.raw(&format!("GET / HTTP/1.1\r\nHost: localhost:{http}\r\nOrigin: https://localhost:{port}")).await;
    assert_eq!(status, 403);
    // The response headers of the guard.
    let (_, text) = get(&client, port, "/").await;
    let head = text.split("\r\n\r\n").next().unwrap().to_ascii_lowercase();
    assert!(head.contains("cross-origin-resource-policy: same-origin") && head.contains("x-content-type-options: nosniff"), "{head}");
    assert!(!head.contains("access-control-allow-origin"), "{head}");
    h.stop().await;
}

/// Spec 13: the HTTPS twin of a LAN listener has its peers (first), its host and its origin, with the TLS port. In
/// process, the "LAN" address is `127.0.0.1` on a port of its own, as in `dev_lan.rs`.
#[tokio::test]
async fn the_tls_twin_of_the_lan_listener_has_its_devices_host_and_origin() {
    let lan = |devices: &[&str]| {
        let devices: Vec<std::net::IpAddr> = devices.iter().map(|device| device.parse().unwrap()).collect();
        move |options: &mut ferrobase::dev::session::SessionOptions| {
            options.lan = Some(ferrobase::dev::lan::Lan { address: "127.0.0.1".parse().unwrap(), devices });
        }
    };
    let (h, ca) = start_with(false, lan(&["127.0.0.1"])).await;
    let port = h.lan_tls_port.unwrap();
    let client = trusting(&ca);
    let ask = |head: String| {
        let client = client.clone();
        async move { https(&client, port, "127.0.0.1", &head).await.0 }
    };
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}")).await, 200);
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://127.0.0.1:{port}")).await, 200);
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: localhost:{port}")).await, 403, "a loopback name on the LAN twin");
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}", h.lan_port.unwrap())).await, 403, "the HTTP port");
    let other = h.tls_port.unwrap();
    assert_eq!(ask(format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://localhost:{other}")).await, 403);
    h.stop().await;
}

/// The options of a session with a "LAN" listener on `127.0.0.1` (in process, as in `dev_lan.rs`) and these devices.
fn lan_of(devices: &[&str]) -> impl FnOnce(&mut ferrobase::dev::session::SessionOptions) + use<> {
    let devices: Vec<std::net::IpAddr> = devices.iter().map(|device| device.parse().unwrap()).collect();
    move |options: &mut ferrobase::dev::session::SessionOptions| {
        options.lan = Some(ferrobase::dev::lan::Lan { address: "127.0.0.1".parse().unwrap(), devices });
    }
}

/// Ruling 2 into Task 33: the TLS twin of a LAN listener checks the peer when it accepts the connection, before the
/// handshake. A peer that is not a device gets no handshake (so it holds no place of the handshake queue) and no 403.
#[tokio::test]
async fn a_peer_that_is_not_listed_is_dropped_before_the_tls_handshake() {
    let (h, ca) = start_with(false, lan_of(&["10.9.9.9"])).await;
    let port = h.lan_tls_port.unwrap();
    let refused = handshake(&trusting(&ca), port, "127.0.0.1").await;
    assert!(refused.is_err(), "a peer that is not listed got a TLS handshake (and then the 403 of the guard)");
    // A connection that sends nothing is closed at once: no handshake waits for it.
    let mut silent = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(HANG_GUARD, silent.read(&mut byte)).await.expect("the connection was not closed");
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    // The loopback twin is not changed: its peer is a loopback address.
    assert_eq!(get(&trusting(&ca), h.tls_port.unwrap(), "/").await.0, 200);
    h.stop().await;
}

/// Ruling 1 into Task 33 (decision D4: TLS is for a browser on the LAN): the TLS twin of a LAN listener serves a web
/// client of a listed device, a web `hello` and a web payload. The plain HTTP LAN listener stays phones only.
#[tokio::test]
async fn the_lan_tls_twin_serves_a_web_client_and_the_plain_lan_listener_does_not() {
    let (h, ca) = start_with(false, lan_of(&["127.0.0.1"])).await;
    let (tls, plain) = (h.lan_tls_port.unwrap(), h.lan_port.unwrap());
    let (session, build) = h.page_meta().await;
    let hello = serde_json::json!({ "t": "hello", "client": h.new_client(), "session": session, "build": build }).to_string();
    // A web `hello` over WSS on the TLS twin, with the origin of a page of that twin.
    let stream = handshake(&trusting(&ca), tls, "127.0.0.1").await.unwrap();
    let mut request =
        tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("wss://127.0.0.1:{tls}/__ferrobase/dev/ws"))
            .unwrap();
    request.headers_mut().insert("origin", format!("https://127.0.0.1:{tls}").parse().unwrap());
    let (mut socket, _) =
        tokio::time::timeout(HANG_GUARD, tokio_tungstenite::client_async(request, stream)).await.expect("no upgrade").unwrap();
    socket.send(tokio_tungstenite::tungstenite::Message::text(hello.clone())).await.unwrap();
    let first = first_text(&mut socket).await;
    assert!(first.is_some(), "the web hello was refused on the TLS twin of the LAN listener");
    // The same `hello` on the plain LAN listener is closed with no frame.
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{plain}/__ferrobase/dev/ws")).await.unwrap();
    socket.send(tokio_tungstenite::tungstenite::Message::text(hello)).await.unwrap();
    assert_eq!(first_text(&mut socket).await, None, "a web hello got a frame on the plain LAN listener");
    // A web payload: the path of the web engine with no such file is 404 on the TLS twin (as on loopback) and 403 on
    // the plain LAN listener.
    let payload = "/__ferrobase/dev/payload/1/x";
    let on_tls = https(&trusting(&ca), tls, "127.0.0.1", &format!("GET {payload} HTTP/1.1\r\nHost: 127.0.0.1:{tls}")).await.0;
    assert_eq!(on_tls, 404, "a web payload on the TLS twin of the LAN listener");
    let on_plain = plain_status(plain, &format!("GET {payload} HTTP/1.1\r\nHost: 127.0.0.1:{plain}")).await;
    assert_eq!(on_plain, 403, "a web payload on the plain LAN listener");
    h.stop().await;
}

/// The status of a plain HTTP request of the text `head` (no end line) to `port`.
async fn plain_status(port: u16, head: &str) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(HANG_GUARD, stream.read_to_end(&mut answer)).await.expect("no answer within the hang guard").unwrap();
    let text = String::from_utf8_lossy(&answer).to_string();
    text.split(' ').nth(1).unwrap_or_else(|| panic!("no status: {text:?}")).parse().unwrap()
}

/// The first text frame of `socket`, or `None` when the server closes it first.
async fn first_text<S>(socket: &mut tokio_tungstenite::WebSocketStream<S>) -> Option<String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures_util::StreamExt;
    loop {
        match tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("no answer within the hang guard") {
            Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => return Some(text.to_string()),
            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)) | Err(_)) | None => return None,
            Some(Ok(_)) => {}
        }
    }
}

/// Ruling 1 into Task 32: a start with `--tls` and a LAN address outside the name constraints of the CA stops with a
/// message that names `--tls` and the address, not with a TLS error on the client. (`--lan` refuses a public address
/// already; this is the second wall.)
#[test]
fn a_tls_start_with_a_public_address_is_refused() {
    let ca_dir = ferrobase_testlog::private_tempdir();
    let error = prepare(&ca_dir.path().join("dev-ca"), Some("8.8.8.8".parse().unwrap()), time::OffsetDateTime::now_utc())
        .expect_err("a public address");
    let text = format!("{error:#}");
    assert!(text.contains("--tls") && text.contains("8.8.8.8"), "{text}");
}

#[tokio::test]
async fn the_ca_path_gives_the_certificate_and_not_the_key() {
    let (h, ca) = start(false).await;
    let pem = std::fs::read_to_string(ca.dir.path().join("dev-ca/ca.pem")).unwrap();
    for (status, text) in [
        h.raw_text(&format!("GET {CA_PATH} HTTP/1.1\r\nHost: localhost:{}", h.port)).await,
        get(&trusting(&ca), h.tls_port.unwrap(), CA_PATH).await,
    ] {
        assert_eq!(status, 200, "{text}");
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        assert!(head.to_ascii_lowercase().contains("content-type: application/x-pem-file"), "{head}");
        assert!(head.to_ascii_lowercase().contains("x-content-type-options: nosniff"), "{head}");
        assert_eq!(body, pem);
        assert!(!body.contains("PRIVATE KEY") && !body.contains(&ca.ca_key_text), "{body}");
    }
    h.stop().await;
}

/// nb-trust-ports: a native debug app reads the TLS port from the dev server of its bundle (the plain HTTP origin), so
/// a server with `--tls-port 0` needs no port fixed in the bundle. The same answer on the HTTPS listener.
#[tokio::test]
async fn the_tls_port_path_gives_the_port_of_the_https_listener() {
    let (h, ca) = start(false).await;
    let tls_port = h.tls_port.unwrap();
    for (status, text) in [
        h.raw_text(&format!("GET {TLS_PORT_PATH} HTTP/1.1\r\nHost: localhost:{}", h.port)).await,
        get(&trusting(&ca), tls_port, TLS_PORT_PATH).await,
    ] {
        assert_eq!(status, 200, "{text}");
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let head = head.to_ascii_lowercase();
        assert!(head.contains("content-type: application/json"), "{head}");
        assert!(head.contains("cache-control: no-store"), "{head}");
        assert!(head.contains("x-content-type-options: nosniff"), "{head}");
        assert!(head.contains("cross-origin-resource-policy: same-origin"), "{head}");
        assert_eq!(serde_json::from_str::<serde_json::Value>(body).unwrap(), serde_json::json!({ "port": tls_port }), "{body}");
    }
    // The guard covers the path as each other path: a Host with another port is refused.
    let (status, text) = h.raw_text(&format!("GET {TLS_PORT_PATH} HTTP/1.1\r\nHost: localhost:{tls_port}")).await;
    assert_eq!(status, 403, "{text}");
    h.stop().await;
}

#[tokio::test]
async fn with_no_tls_the_ca_path_and_the_tls_port_path_are_404() {
    let (dir, app, data) = copy_app(&repo().join("e2e/fixture-dev"), &[]);
    let h = Harness::start_on(&app, &data, vec![dir], |_| {}).await;
    for path in [CA_PATH, TLS_PORT_PATH] {
        let (status, text) = h.raw_text(&format!("GET {path} HTTP/1.1\r\nHost: localhost:{}", h.port)).await;
        assert_eq!(status, 404, "{path}: {text}");
    }
    assert!(!h.ready.line().contains("\"tlsUrl\""), "{}", h.ready.line());
    h.stop().await;
}

/// The files of `dir` (recursive, no `node_modules`) whose name ends in `.key` or `.pem`.
fn key_files(dir: &Path) -> BTreeSet<String> {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_entry(|entry| entry.file_name() != "node_modules")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "key" || ext == "pem"))
        .map(|entry| entry.path().display().to_string())
        .collect()
}

/// S16: the server key of `--tls` is in no file, and no key is in an answer, an event line or a log line.
#[tokio::test]
async fn no_key_leaves_the_process() {
    let capture = test_log_all("dev_tls::no_key_leaves_the_process");
    let (mut h, ca) = start(true).await;
    let before = (key_files(&h.app), key_files(&h.data));
    let port = h.tls_port.unwrap();
    let client = trusting(&ca);
    let mut texts = vec![h.ready.line()];
    for path in
        ["/", "/status", CA_PATH, "/index.bundle?platform=ios&dev=true", "/__ferrobase/dev/payload/1/x.js", "/index.bundle?platform=nope"]
    {
        texts.push(get(&client, port, path).await.1);
        texts.push(h.raw_text(&format!("GET {path} HTTP/1.1\r\nHost: localhost:{}", h.port)).await.1);
    }
    // The events up to the `bundle` events of the two bundle requests.
    let mut bundles = 0;
    while bundles < 2 {
        let event = h.event().await;
        texts.push(event.line());
        if matches!(event, Event::Bundle { .. }) {
            bundles += 1;
        }
    }
    texts.push(capture.all_text());
    for text in &texts {
        assert!(!text.contains("PRIVATE KEY"), "{text:.300}");
        assert!(!text.contains(&ca.ca_key_text), "the CA key: {text:.300}");
        assert!(!text.contains(&ca.server_key_text), "the server key: {text:.300}");
        for form in &ca.key_forms {
            assert!(!text.contains(form.as_str()), "the bytes of a key ({form}): {text:.300}");
        }
    }
    assert_eq!((key_files(&h.app), key_files(&h.data)), before, "a key or a PEM file was written");
    let names: BTreeSet<String> = std::fs::read_dir(ca.dir.path().join("dev-ca"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, BTreeSet::from(["ca.key".to_string(), "ca.pem".to_string()]));
    let parent: BTreeSet<String> =
        std::fs::read_dir(ca.dir.path()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(parent, BTreeSet::from(["dev-ca".to_string()]));
    h.stop().await;
    drop(capture);
}
