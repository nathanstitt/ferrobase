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
    /// True when a front ended the TLS before the connection came to this process (a shard, plan 9-1, ruling 19): the
    /// server name is the one that the front gives, and the version and the cipher suite are `unknown`.
    pub terminated_in_front: bool,
    /// True when the front ran STARTTLS for this connection before it came to this process (plan 9-3, ruling 33); then
    /// `terminated_in_front` is true too. The handler then sends no greeting (the front sent it, and RFC 3207 has no
    /// second greeting after STARTTLS), offers no STARTTLS, and treats the session as TLS.
    pub started_in_front: bool,
}

impl TlsInfo {
    /// The facts of a connection whose handshake is done.
    #[must_use]
    pub fn of(connection: &rustls::ServerConnection) -> TlsInfo {
        TlsInfo {
            server_name: connection.server_name().map(str::to_owned),
            version: connection.protocol_version().and_then(|version| version.as_str()).unwrap_or("unknown"),
            cipher_suite: connection.negotiated_cipher_suite().and_then(|suite| suite.suite().as_str()).unwrap_or("unknown"),
            terminated_in_front: false,
            started_in_front: false,
        }
    }

    /// The facts of a connection whose TLS a front ended, with the server name that the front gives. `started` is true
    /// when the front ran STARTTLS for the connection, false for implicit TLS.
    #[must_use]
    pub fn in_front(server_name: Option<String>, started: bool) -> TlsInfo {
        TlsInfo { server_name, version: "unknown", cipher_suite: "unknown", terminated_in_front: true, started_in_front: started }
    }
}
