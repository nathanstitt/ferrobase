//! The TLS of the HTTPS clients that the server owns (S3, Sentry, the OIDC providers, the egress of `fetch`, push, ACME).
//!
//! The workspace has one crypto provider, `ring`. `reqwest` is built with `rustls-no-provider`, so it has no provider of
//! its own and would panic at the build of a client; each owned client gets the `rustls` configuration of this crate
//! instead, which names `ring` and the roots that the client trusts.
use std::{fmt, sync::Arc};

use rustls::{ClientConfig, RootCertStore, crypto::CryptoProvider};
use rustls_pki_types::CertificateDer;

/// The roots that a client trusts.
#[derive(Clone)]
pub enum Roots {
    /// The roots of the system (the verifier of the platform, as `reqwest` uses it).
    System,
    /// Only these roots (the tests of a client that talks to a test server).
    Only(Vec<CertificateDer<'static>>),
}

impl fmt::Debug for Roots {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Roots::System => out.write_str("Roots::System"),
            Roots::Only(certificates) => write!(out, "Roots::Only({} certificates)", certificates.len()),
        }
    }
}

/// The protocols that a client offers in the handshake (ALPN).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alpn {
    /// `http/1.1` only (a client that calls `http1_only()`).
    Http1,
    /// `h2` only (a client that calls `http2_prior_knowledge()`).
    H2,
    /// `h2`, then `http/1.1`.
    Any,
}

impl Alpn {
    fn protocols(self) -> Vec<Vec<u8>> {
        match self {
            Alpn::Http1 => vec![b"http/1.1".to_vec()],
            Alpn::H2 => vec![b"h2".to_vec()],
            Alpn::Any => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
        }
    }
}

/// The TLS configuration of a client cannot be made (a root that is not a certificate, or no verifier of the system).
/// The text of the library error is not kept: it can name a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientTlsError;

impl fmt::Display for ClientTlsError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("the TLS configuration of an HTTPS client cannot be made")
    }
}

impl std::error::Error for ClientTlsError {}

/// The crypto provider of the owned clients: `ring`, with its default suites and key exchange groups.
#[expect(
    deprecated,
    reason = "rustls 0.23.48 marks the ring provider deprecated because it has no post-quantum key exchange; the workspace pins ring and no aws-lc-rs"
)]
#[must_use]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The `rustls` configuration of a client: the provider `ring`, TLS 1.2 and 1.3, the verifier of `roots`, no client
/// certificate, and the ALPN list of `alpn`.
///
/// # Errors
///
/// [`ClientTlsError`] when a root is not a certificate, or the verifier of the system cannot start.
pub fn config(roots: &Roots, alpn: Alpn) -> Result<ClientConfig, ClientTlsError> {
    let provider = provider();
    let builder =
        ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(|_| ClientTlsError)?;
    let mut config = match roots {
        Roots::System => {
            let verifier = rustls_platform_verifier::Verifier::new(provider).map_err(|_| ClientTlsError)?;
            builder.dangerous().with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth()
        }
        Roots::Only(certificates) => {
            let mut store = RootCertStore::empty();
            for certificate in certificates {
                store.add(certificate.clone()).map_err(|_| ClientTlsError)?;
            }
            builder.with_root_certificates(store).with_no_client_auth()
        }
    };
    config.alpn_protocols = alpn.protocols();
    Ok(config)
}

/// A new client builder with the TLS of [`config`] for the roots of the system and any HTTP version. The tests that
/// talk to a server of their own on plain HTTP use it, because a client with no TLS configuration cannot be built.
///
/// # Errors
///
/// As [`config`].
pub fn builder() -> Result<reqwest::ClientBuilder, ClientTlsError> {
    ring_tls(reqwest::Client::builder(), &Roots::System, Alpn::Any)
}

/// `builder` with the TLS of [`config`]. The other rules of the client (no proxy, no redirect, the deadlines, the HTTP
/// version) stay with the caller.
///
/// # Errors
///
/// As [`config`].
pub fn ring_tls(builder: reqwest::ClientBuilder, roots: &Roots, alpn: Alpn) -> Result<reqwest::ClientBuilder, ClientTlsError> {
    Ok(builder.tls_backend_preconfigured(config(roots, alpn)?))
}
