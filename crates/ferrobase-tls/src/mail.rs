//! The TLS configuration of a mail listener (ruling 11): no validation certificate, no ALPN, a default name.
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

use crate::TlsError;
use crate::resolver::CertResolver;

/// The resolver of a mail listener: no validation certificate; `default` for a client with no server name.
#[derive(Debug)]
pub struct MailResolver {
    inner: CertResolver,
    default: String,
}

impl ResolvesServerCert for MailResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        // The ALPN list is ignored on purpose: a mail listener never gives a validation certificate. An unknown name has
        // no certificate, so the handshake aborts; it never falls back to the default name.
        let name = client_hello.server_name().unwrap_or(&self.default);
        self.inner.current(name).map(|certified| certified.key)
    }
}

/// `ring`, TLS 1.2 and 1.3, no client certificate, no ALPN, `MailResolver`.
///
/// # Errors
/// The protocol versions are refused by the provider.
pub fn mail_server_config(resolver: CertResolver, default_name: &str) -> Result<Arc<ServerConfig>, TlsError> {
    let resolver = MailResolver { inner: resolver, default: default_name.to_owned() };
    let config = ServerConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .map_err(|_| TlsError::Config)?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(resolver));
    Ok(Arc::new(config))
}

/// What a mail listener needs: the server configuration. Cheap to clone.
#[derive(Clone)]
pub struct MailTls {
    config: Arc<ServerConfig>,
}

impl MailTls {
    /// The TLS of a mail listener over `resolver`; `default_name` is served to a client with no server name.
    ///
    /// # Errors
    /// The protocol versions are refused by the provider.
    pub fn new(resolver: CertResolver, default_name: &str) -> Result<MailTls, TlsError> {
        Ok(MailTls { config: mail_server_config(resolver, default_name)? })
    }

    /// An acceptor of TLS handshakes with this configuration.
    #[must_use]
    pub fn acceptor(&self) -> tokio_rustls::TlsAcceptor {
        tokio_rustls::TlsAcceptor::from(Arc::clone(&self.config))
    }
}

/// The TLS facts of a connection, for the handler and the `Received` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsInfo {
    /// The server name that the client sent, if any.
    pub server_name: Option<String>,
    /// The protocol version, for example `TLSv1_3`.
    pub version: &'static str,
    /// The cipher suite, for example `TLS13_AES_256_GCM_SHA384`.
    pub cipher_suite: &'static str,
}

impl TlsInfo {
    /// The facts of a connection whose handshake is done.
    #[must_use]
    pub fn of(connection: &rustls::ServerConnection) -> TlsInfo {
        TlsInfo {
            server_name: connection.server_name().map(str::to_owned),
            version: connection.protocol_version().and_then(|version| version.as_str()).unwrap_or("unknown"),
            cipher_suite: connection.negotiated_cipher_suite().and_then(|suite| suite.suite().as_str()).unwrap_or("unknown"),
        }
    }
}
