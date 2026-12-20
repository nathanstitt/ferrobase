//! Fact B5 of part 1e-8: ALPN choices of the server config, and the ACME identifier extension of a certificate.
use rcgen::{BasicConstraints, CertificateParams, CustomExtension, IsCa, Issuer, KeyPair};
use rustls::ClientConfig;
use rustls::RootCertStore;
use rustls::ServerConfig;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls_pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use std::sync::{Arc, Mutex};
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// The server name and the ALPN list of one `ClientHello`.
type Hello = (Option<String>, Vec<Vec<u8>>);

#[derive(Debug)]
struct Recording {
    key: Arc<CertifiedKey>,
    seen: Mutex<Vec<Hello>>,
}

impl ResolvesServerCert for Recording {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let alpn = hello.alpn().map(|it| it.map(<[u8]>::to_vec).collect()).unwrap_or_default();
        self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((hello.server_name().map(str::to_owned), alpn));
        Some(self.key.clone())
    }
}

/// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing.
const CA_KEY_PEM: &str = include_str!("fixtures/test-only-ca.pem");
const LEAF_KEY_PEM: &str = include_str!("fixtures/test-only-leaf.pem");

struct Pki {
    ca_der: rustls_pki_types::CertificateDer<'static>,
    leaf_der: rustls_pki_types::CertificateDer<'static>,
    key_der: Vec<u8>,
}

fn pki(acme_identifier: bool) -> Pki {
    let ca_key = KeyPair::from_pem(CA_KEY_PEM).expect("ca key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).expect("ca");
    let issuer = Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::from_pem(LEAF_KEY_PEM).expect("leaf key");
    let mut params = CertificateParams::new(vec!["a.example.com".to_owned()]).expect("params");
    if acme_identifier {
        params.custom_extensions.push(CustomExtension::new_acme_identifier(&[7; 32]));
    }
    let leaf = params.signed_by(&leaf_key, &issuer).expect("leaf");
    Pki { ca_der: ca.der().clone(), leaf_der: leaf.der().clone(), key_der: leaf_key.serialize_der() }
}

/// Runs one handshake over a duplex pair; the answer is the ALPN that the client got (`Err` when the handshake failed).
async fn handshake(server: Arc<ServerConfig>, roots: RootCertStore, client_alpn: &[&[u8]]) -> Result<Option<Vec<u8>>, String> {
    let mut config = ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = client_alpn.iter().map(|p| p.to_vec()).collect();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let acceptor = TlsAcceptor::from(server);
    let connector = TlsConnector::from(Arc::new(config));
    let name = ServerName::try_from("a.example.com").expect("name");
    let serving = ferrobase_spawn::spawn(async move { acceptor.accept(server_io).await.map(|_| ()) });
    let client = connector.connect(name, client_io).await;
    let served = serving.await.expect("the server task ends");
    match (client, served) {
        (Ok(stream), Ok(())) => Ok(stream.get_ref().1.alpn_protocol().map(<[u8]>::to_vec)),
        (client, served) => Err(format!("client: {:?}; server: {:?}", client.err(), served.err())),
    }
}

#[tokio::test]
async fn b5_alpn_and_acme_identifier() {
    let pki = pki(false);
    let key = CertifiedKey::from_der(
        vec![pki.leaf_der.clone(), pki.ca_der.clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pki.key_der.clone())),
        &ferrobase_tls::provider(),
    )
    .expect("key");
    let resolver = Arc::new(Recording { key: Arc::new(key), seen: Mutex::default() });
    let mut server = ServerConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_cert_resolver(resolver.clone());
    server.alpn_protocols = vec![b"http/1.1".to_vec(), b"acme-tls/1".to_vec()];
    let server = Arc::new(server);
    let mut roots = RootCertStore::empty();
    roots.add(pki.ca_der.clone()).expect("root");

    let only_acme = handshake(server.clone(), roots.clone(), &[b"acme-tls/1"]).await;
    let h2_and_http1 = handshake(server.clone(), roots.clone(), &[b"h2", b"http/1.1"]).await;
    let only_h2 = handshake(server.clone(), roots.clone(), &[b"h2"]).await;
    let none = handshake(server.clone(), roots.clone(), &[]).await;
    assert_eq!(only_acme, Ok(Some(b"acme-tls/1".to_vec())));
    assert_eq!(h2_and_http1, Ok(Some(b"http/1.1".to_vec())));
    // The server refuses with the rustls error `NoApplicationProtocol` and the client gets that alert, not another fault.
    let refused = only_h2.expect_err("only h2 fails the handshake");
    assert!(refused.contains("NoApplicationProtocol"), "{refused}");
    assert!(refused.contains("server: Some") && refused.contains("client: Some"), "both sides fail: {refused}");
    assert_eq!(none, Ok(None), "no ALPN offered, none negotiated");

    let seen = resolver.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert!(!seen.is_empty());
    assert_eq!(seen[0], (Some("a.example.com".to_owned()), vec![b"acme-tls/1".to_vec()]));
    assert_eq!(seen[1].1, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
    assert!(seen[3].1.is_empty());

    let with_id = pki_with_identifier();
    let (_, cert) = x509_parser::parse_x509_certificate(&with_id).expect("parses");
    let ext = cert.extensions().iter().find(|e| e.oid.to_id_string() == "1.3.6.1.5.5.7.1.31").expect("the acmeIdentifier extension");
    assert!(ext.critical);
    let mut want = vec![0x04, 32];
    want.extend_from_slice(&[7; 32]);
    assert_eq!(ext.value, want.as_slice(), "the value is the DER OCTET STRING of the 32 bytes");
}

fn pki_with_identifier() -> Vec<u8> {
    pki(true).leaf_der.to_vec()
}
