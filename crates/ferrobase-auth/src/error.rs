//! The error of each auth operation: a code of spec section 11.3, its HTTP status, and a message that holds no secret.
use std::fmt;

/// An error of the auth crate. `code` is a text of spec section 11.3; `message` is for a person and never holds a
/// secret (a password, a token, a code, a key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthError {
    /// The code of spec section 11.3.
    pub code: &'static str,
    /// The HTTP status of the code.
    pub status: u16,
    /// What went wrong, for a person.
    pub message: String,
    /// The seconds to wait before a new try, for `rate_limited` and `busy`.
    pub retry_after: Option<u64>,
    /// The source of a fault, for the log of the caller: the database text, never a value of the request. It is not in
    /// `Display` and never goes into an answer.
    pub cause: Option<String>,
}

/// The result of an auth operation.
pub type AuthResult<T> = Result<T, AuthError>;

impl AuthError {
    /// An error with a code and its status.
    #[must_use]
    pub fn new(code: &'static str, status: u16, message: impl Into<String>) -> AuthError {
        AuthError { code, status, message: message.into(), retry_after: None, cause: None }
    }

    /// The error with the source of the fault, for the log of the caller.
    #[must_use]
    pub fn with_cause(mut self, cause: impl Into<String>) -> AuthError {
        self.cause = Some(cause.into());
        self
    }

    /// `storage` (500): a database or file error. A failure of the start (a key source, the key check) is one too: it
    /// is never an HTTP answer, and the message says what to do.
    #[must_use]
    pub fn storage(message: impl Into<String>) -> AuthError {
        AuthError::new("storage", 500, message)
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AuthError {}
