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
    /// The HTTP client of ACME cannot be built.
    #[error("the ACME client cannot be built")]
    AcmeClient,
    /// An ACME URL is not an `https` URL.
    #[error("an ACME URL is not https")]
    AcmeUrl,
    /// An ACME exchange did not end in time.
    #[error("the ACME service did not answer in time")]
    AcmeTimeout,
    /// The connection to the ACME service failed.
    #[error("cannot connect to the ACME service")]
    AcmeConnect,
    /// The transport to the ACME service failed.
    #[error("the transport to the ACME service failed")]
    AcmeNetwork,
    /// The answer of the ACME service is too long.
    #[error("the answer of the ACME service is too long")]
    AcmeAnswer,
    /// The ACME service answered a redirect, which ACME does not use.
    #[error("the ACME service answered with the status {0}")]
    AcmeStatus(u16),
    /// A fixed word for the kind of an error of the ACME library.
    #[error("the ACME exchange failed ({0})")]
    Acme(&'static str),
    /// The order or a challenge became invalid.
    #[error("the ACME order is invalid")]
    AcmeInvalid,
    /// The chain that the ACME service gave is not usable.
    #[error("the ACME service gave a bad certificate chain")]
    BadChain,
    /// The store of certificates failed.
    #[error("the certificate store failed")]
    Store,
    /// The certificate starts later than now.
    #[error("the certificate is not valid yet")]
    NotYetValid,
    /// A file of the files mode cannot be read or does not pass its checks. The text names a path and a rule of the
    /// configuration; it never holds file content.
    #[error("{0}")]
    File(String),
    /// A name that `tls.domains` does not list.
    #[error("the name is not managed")]
    NotManaged,
    /// The service ended.
    #[error("the TLS service has stopped")]
    Stopped,
    /// The files mode serves the names of `tls.domains` only: a package cannot add a name (ruling 15).
    #[error("the TLS names are fixed in the files mode")]
    NamesFixed,
    /// The service has `MAX_DYNAMIC_NAMES` names that packages asked for already.
    #[error("too many TLS names were asked for")]
    TooManyNames,
    /// The name is a name of `tls.domains`, a name of another package, or no name that was asked for.
    #[error("the name is not owned by the package")]
    NotOwned,
    /// The name is not a DNS name of 1 to 253 bytes (an address, a wildcard, an empty label).
    #[error("the name is not a DNS name")]
    BadName,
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
            Self::AcmeClient => "acme_client",
            Self::AcmeUrl => "acme_url",
            Self::AcmeTimeout => "acme_timeout",
            Self::AcmeConnect => "acme_connect",
            Self::AcmeNetwork => "acme_network",
            Self::AcmeAnswer => "acme_answer",
            Self::AcmeStatus(_) => "acme_status",
            Self::Acme(code) => code,
            Self::AcmeInvalid => "acme_invalid",
            Self::BadChain => "bad_chain",
            Self::Store => "store",
            Self::NotYetValid => "not_yet_valid",
            Self::File(_) => "file",
            Self::NotManaged => "not_managed",
            Self::Stopped => "stopped",
            Self::NamesFixed => "names_fixed",
            Self::TooManyNames => "too_many_names",
            Self::NotOwned => "not_owned",
            Self::BadName => "bad_name",
        }
    }
}
