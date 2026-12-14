//! The faults of a transport.

/// A fault of a transport. `Display` is a fixed text; no value is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PushError {
    /// No service is set up for the platform.
    #[error("the push service is not set up")]
    NotConfigured,
    /// The APNs key is not a `.p8` file.
    #[error("the APNs key is not the PEM text of a .p8 file (a PKCS #8 EC P-256 key)")]
    BadApnsKey,
    /// The FCM service account is not usable.
    #[error("the FCM service account is not a JSON service account with a PKCS #8 RSA key of 2048 bits or more")]
    BadServiceAccount,
    /// A secret cannot be read.
    #[error("the secret cannot be read")]
    Secret,
    /// The HTTP client cannot be made.
    #[error("the HTTP client of push cannot be made")]
    Client,
    /// An endpoint is not https and not a loopback http.
    #[error("an endpoint of push is not https, or http on a loopback host")]
    Endpoint,
    /// The service did not answer in time.
    #[error("the push service did not answer in time")]
    Timeout,
    /// The service could not be reached.
    #[error("the push service could not be reached")]
    Connect,
    /// The connection failed.
    #[error("the connection to the push service failed")]
    Network,
    /// The answer is not valid.
    #[error("the answer of the push service is not valid")]
    BadAnswer,
    /// The service refused the credential.
    #[error("the push service refused the credential")]
    Auth,
    /// The service asked for fewer requests.
    #[error("the push service asked for fewer requests")]
    Throttled,
    /// The service is not available.
    #[error("the push service is not available")]
    Unavailable,
}

impl PushError {
    /// The fixed word of the fault, for a log line or an answer.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            PushError::NotConfigured => "not_configured",
            PushError::BadApnsKey => "bad_key",
            PushError::BadServiceAccount => "bad_account",
            PushError::Secret => "secret",
            PushError::Client => "client",
            PushError::Endpoint => "endpoint",
            PushError::Timeout => "timeout",
            PushError::Connect => "connect",
            PushError::Network => "network",
            PushError::BadAnswer => "bad_answer",
            PushError::Auth => "auth",
            PushError::Throttled => "throttled",
            PushError::Unavailable => "unavailable",
        }
    }
}
