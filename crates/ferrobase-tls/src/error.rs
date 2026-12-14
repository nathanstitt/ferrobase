//! The errors of TLS. No text holds a key, a credential or the text of a library error.

/// Why a TLS step failed. Each text is fixed; it holds at most a domain name or a path of the configuration (ruling 24).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TlsError {
    /// The PEM chain is empty, cut or has a leaf that does not parse.
    #[error("the certificate chain cannot be read")]
    Chain,
    /// The private key is not in a known form.
    #[error("the private key cannot be read")]
    Key,
    /// The leaf has another public key than the private key.
    #[error("the private key does not match the certificate")]
    KeyMismatch,
    /// The leaf has no name that covers the given name.
    #[error("the certificate does not name {0}")]
    NotNamed(String),
    /// The certificate is past its end.
    #[error("the certificate has ended")]
    Ended,
    /// The system gave no key.
    #[error("the system gave no key")]
    KeyGen,
    /// The provider refuses the protocol versions of the listener.
    #[error("the TLS settings are refused by the provider")]
    Config,
    /// A listener cannot bind its address.
    #[error("cannot listen on {0}")]
    Bind(std::net::SocketAddr),
}

impl TlsError {
    /// The fixed code (`chain`, `key`, `key_mismatch`, `not_named`, `ended`, `key_gen`, …) for the field `code` of a log
    /// line (the only text field that Sentry gets).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Chain => "chain",
            Self::Key => "key",
            Self::KeyMismatch => "key_mismatch",
            Self::NotNamed(_) => "not_named",
            Self::Ended => "ended",
            Self::KeyGen => "key_gen",
            Self::Config => "config",
            Self::Bind(_) => "bind",
        }
    }
}
