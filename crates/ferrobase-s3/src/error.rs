//! The errors of the S3 store (ruling 10 of the plan).

/// A failed S3 request (ruling 10). The text is fixed: no URL, query, header or body. A presigned URL holds the
/// signature and the access key id, so no error keeps text of a `reqwest::Error`, of a URL or of an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum S3Error {
    /// The HTTP client cannot be made.
    #[error("the HTTP client of the S3 store cannot be made")]
    Client,
    /// The secret key is missing or not valid.
    #[error("the S3 store has no valid secret key (files.s3.secretAccessKey)")]
    NoCredentials,
    /// A request passed its deadline.
    #[error("an S3 request did not end in time")]
    Timeout,
    /// The service did not take a connection.
    #[error("the S3 service cannot be reached")]
    Connect,
    /// The service answered with a status that the request cannot use.
    #[error("the S3 service answered with the status {0}")]
    Status(u16),
    /// A body ended before its end.
    #[error("the body of an S3 request or answer was cut")]
    Body,
    /// All the download streams are in use.
    #[error("the S3 store has no free download stream")]
    Busy,
    /// The service answered with something that the store cannot use.
    #[error("the S3 service gave an answer that the store cannot use")]
    BadAnswer,
    /// A call had an argument that breaks its rule (a name, a start, a count, a temp file that is gone). Nothing was sent.
    #[error("a call of the S3 store had an argument that is not valid")]
    BadArgument,
    /// The object does not exist.
    #[error("the S3 object does not exist")]
    NotFound,
    /// A create-only put found an object with that name (the service answered 412).
    #[error("the S3 object exists already")]
    AlreadyExists,
}

impl S3Error {
    /// The `std::io::Error` of the `BlobStore` methods: `NotFound` is `ErrorKind::NotFound`, `Busy` is `WouldBlock`,
    /// `Timeout` is `TimedOut`, `Connect` is `ConnectionRefused` (the sweep stops at the last two), each other is `Other`;
    /// the text is the fixed text.
    #[must_use]
    pub fn into_io(self) -> std::io::Error {
        let kind = match self {
            S3Error::NotFound => std::io::ErrorKind::NotFound,
            S3Error::AlreadyExists => std::io::ErrorKind::AlreadyExists,
            S3Error::Busy => std::io::ErrorKind::WouldBlock,
            S3Error::Timeout => std::io::ErrorKind::TimedOut,
            S3Error::Connect => std::io::ErrorKind::ConnectionRefused,
            _ => std::io::ErrorKind::Other,
        };
        std::io::Error::new(kind, self.to_string())
    }

    /// The kind of a `reqwest::Error`, with no text of it: a time-out, a connect error, a body error, else the status
    /// or `BadAnswer`. The text of a `reqwest::Error` holds the URL, and so the signature (fact B4).
    #[must_use]
    pub fn of_reqwest(error: &reqwest::Error) -> S3Error {
        if error.is_timeout() {
            S3Error::Timeout
        } else if error.is_connect() || error.is_request() {
            // A connection that is reset or closed while the request is sent is not a bad answer.
            S3Error::Connect
        } else if error.is_body() || error.is_decode() {
            S3Error::Body
        } else if let Some(status) = error.status() {
            S3Error::Status(status.as_u16())
        } else {
            S3Error::BadAnswer
        }
    }
}
