//! The TLS of an owned client completes a handshake with the roots that it trusts, refuses a server that another root
//! signed, and offers the ALPN list that its HTTP version needs. A client reaches a test server through `ring_tls`.
use std::sync::Arc;

use ferrobase_client_tls::{Alpn, Roots, config, ring_tls};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing.
const CA_KEY_PEM: &str = include_str!("fixtures/test-only-ca.pem");
const OTHER_CA_KEY_PEM: &str = include_str!("fixtures/test-only-other.pem");
const LEAF_KEY_PEM: &str = include_str!("fixtures/test-only-leaf.pem");

struct Pki {
    ca: CertificateDer<'static>,
    server: Arc<rustls::ServerConfig>,
}

/// A CA from `ca_pem` and a server for `localhost` that it signs. The server offers `h2` and `http/1.1`.
fn pki(ca_pem: &str) -> Pki {
    let ca_key = KeyPair::from_pem(ca_pem).expect("ca key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, "test ca");
    let ca = ca_params.self_signed(&ca_key).expect("ca cert");
    let issuer = Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::from_pem(LEAF_KEY_PEM).expect("leaf key");
    let leaf = CertificateParams::new(vec!["localhost".to_string()]).expect("params").signed_by(&leaf_key, &issuer).expect("leaf");
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let mut server = rustls::ServerConfig::builder_with_provider(ferrobase_client_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone(), ca.der().clone()], key)
        .expect("the server certificate");
    server.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Pki { ca: ca.der().clone(), server: Arc::new(server) }
}

/// One handshake over a duplex pair: the ALPN that the client got, or `Err` when the handshake failed.
async fn handshake(server: Arc<rustls::ServerConfig>, client: rustls::ClientConfig) -> Result<Option<Vec<u8>>, ()> {
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let acceptor = TlsAcceptor::from(server);
    let serving = ferrobase_spawn::spawn(async move { acceptor.accept(server_io).await.map(|_| ()) });
    let connected = TlsConnector::from(Arc::new(client)).connect(ServerName::try_from("localhost").expect("a name"), client_io).await;
    let served = serving.await.expect("the server task ends");
    match (connected, served) {
        (Ok(stream), Ok(())) => Ok(stream.get_ref().1.alpn_protocol().map(<[u8]>::to_vec)),
        _ => Err(()),
    }
}

#[tokio::test]
async fn a_client_trusts_its_roots_and_no_other() {
    let trusted = pki(CA_KEY_PEM);
    let other = pki(OTHER_CA_KEY_PEM);
    let client = |ca: &CertificateDer<'static>, alpn| config(&Roots::Only(vec![ca.clone()]), alpn).expect("a config");

    assert_eq!(handshake(trusted.server.clone(), client(&trusted.ca, Alpn::Any)).await, Ok(Some(b"h2".to_vec())));
    assert_eq!(handshake(trusted.server.clone(), client(&trusted.ca, Alpn::Http1)).await, Ok(Some(b"http/1.1".to_vec())));
    assert_eq!(handshake(trusted.server.clone(), client(&trusted.ca, Alpn::H2)).await, Ok(Some(b"h2".to_vec())));
    // The twin: a server that another CA signed is refused.
    assert_eq!(handshake(other.server.clone(), client(&trusted.ca, Alpn::Any)).await, Err(()));
}

#[tokio::test]
async fn the_system_roots_do_not_trust_a_test_ca() {
    let trusted = pki(CA_KEY_PEM);
    let system = config(&Roots::System, Alpn::Http1).expect("a config");
    assert_eq!(system.alpn_protocols, [b"http/1.1".to_vec()]);
    assert_eq!(handshake(trusted.server, system).await, Err(()));
}

#[tokio::test]
async fn a_reqwest_client_built_by_ring_tls_gets_an_answer() {
    let trusted = pki(CA_KEY_PEM);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let acceptor = TlsAcceptor::from(trusted.server.clone());
    let serving = ferrobase_spawn::spawn(async move {
        let (socket, _) = listener.accept().await.expect("a connection");
        let mut stream = acceptor.accept(socket).await.expect("a handshake");
        let mut head = [0_u8; 1024];
        tokio::io::AsyncReadExt::read(&mut stream, &mut head).await.expect("a request");
        tokio::io::AsyncWriteExt::write_all(&mut stream, b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .expect("an answer");
        tokio::io::AsyncWriteExt::shutdown(&mut stream).await.ok();
    });
    let client = ring_tls(reqwest::Client::builder().no_proxy().http1_only(), &Roots::Only(vec![trusted.ca]), Alpn::Http1)
        .expect("the TLS")
        .resolve("localhost", std::net::SocketAddr::from(([127, 0, 0, 1], port)))
        .build()
        .expect("a client");
    let answer = client.get(format!("https://localhost:{port}/")).send().await.expect("an answer");
    assert_eq!(answer.status(), 204);
    serving.await.expect("the server task ends");
}
