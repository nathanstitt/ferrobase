//! Helpers that the tests of the service share: a TLS listener on a resolver and a client that reads the leaf of a
//! handshake.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_tls::listener::{ListenerLimits, TlsListener, server_config};
use ferrobase_tls::resolver::CertResolver;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;

const HOUR: Duration = Duration::from_secs(3_600);

/// Runs `future` and fails the test when it does not end within `HANG_GUARD` (a failure path only).
pub async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ended within HANG_GUARD")
}

/// Accepts each certificate: the test reads the leaf and checks it itself.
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

/// A TLS listener on a loopback port that serves `resolver`. It accepts the handshakes at once (no server is needed).
pub async fn listen(resolver: &CertResolver) -> (SocketAddr, TlsListener) {
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = tcp.local_addr().expect("the address");
    let config = server_config(resolver.clone()).expect("config");
    (address, TlsListener::new(vec![tcp], config, ListenerLimits { handshake: HOUR, head: HOUR, pending: 16 }))
}

/// The DER of the leaf that a handshake gets with the server name `sni` (no server name for `None`) and the ALPN list
/// `alpn`; `None` when the handshake fails.
pub async fn try_handshake(address: SocketAddr, sni: Option<&str>, alpn: &[&[u8]]) -> Option<Vec<u8>> {
    let mut config = ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAll))
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    let tcp = TcpStream::connect(address).await.expect("a connection");
    let server_name = match sni {
        Some(name) => ServerName::try_from(name.to_owned()).expect("a name"),
        // A client sends no server name for an address.
        None => ServerName::IpAddress(address.ip().into()),
    };
    let stream = guard(TlsConnector::from(Arc::new(config)).connect(server_name, tcp)).await.ok()?;
    let (_, connection) = stream.get_ref();
    let chain = connection.peer_certificates()?;
    Some(chain.first()?.as_ref().to_vec())
}

/// The DER of the leaf that a handshake with the server name `sni` gets.
pub async fn handshake_leaf(address: SocketAddr, sni: Option<&str>) -> Vec<u8> {
    try_handshake(address, sni, &[]).await.expect("a handshake")
}

/// The serial number of a leaf.
pub fn serial_of(leaf: &[u8]) -> Vec<u8> {
    let (_, certificate) = x509_parser::parse_x509_certificate(leaf).expect("a leaf");
    certificate.raw_serial().to_vec()
}
