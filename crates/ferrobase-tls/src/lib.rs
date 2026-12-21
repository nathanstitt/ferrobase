//! TLS of `serve` (part 1e-8): certificates, the listener, ACME and the renewal.
pub mod acme;
pub mod acme_http;
pub mod certified;
pub mod conn_cap;
pub mod error;
pub mod linger;
pub mod listener;
pub mod mail;
pub mod public_serve;
pub mod resolver;
pub mod service;
pub mod store;
#[cfg(feature = "test-support")]
pub mod test_acme;
pub use error::TlsError;

/// The crypto provider of TLS: `ring`, with its default suites and key exchange groups (as dev TLS, fact F5).
#[expect(
    deprecated,
    reason = "rustls 0.23.48 marks the ring provider deprecated because it has no post-quantum key exchange; the workspace pins ring and no aws-lc-rs"
)]
#[must_use]
pub fn provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    std::sync::Arc::new(rustls::crypto::ring::default_provider())
}
