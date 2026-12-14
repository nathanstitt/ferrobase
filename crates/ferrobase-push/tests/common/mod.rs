//! A helper that the tests of the test servers and of the APNs client share: a TLS chain from an `rcgen` CA.
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// The chain of a test: a CA, and a server certificate for `localhost` that the CA signs.
pub struct Chain {
    pub server: Arc<rustls::ServerConfig>,
    pub ca: CertificateDer<'static>,
}

#[expect(
    deprecated,
    reason = "rustls 0.23.48 marks the ring provider deprecated (no post-quantum key exchange); a test server on loopback needs none"
)]
pub fn chain() -> Chain {
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("a CA key");
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca = ca_params.self_signed(&ca_key).expect("a CA certificate").der().clone();
    let issuer = Issuer::from_ca_cert_der(&ca, ca_key).expect("an issuer");
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("a server key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("the names");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = params.signed_by(&key, &issuer).expect("a server certificate").der().clone();
    let private = PrivateKeyDer::try_from(key.serialize_der()).expect("a private key");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![leaf], private)
        .expect("a server config");
    Chain { server: Arc::new(server), ca }
}
