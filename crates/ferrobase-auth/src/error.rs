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
    /// The detail of the error for the caller (plan offboard, F12): a JSON value that the HTTP answer puts at
    /// `error.detail`, and the answer of the control socket too. It never holds a secret or the cause of a fault. It is
    /// boxed because each auth result carries this type: a large error makes each result large.
    pub detail: Option<Box<serde_json::Value>>,
}

/// The result of an auth operation.
pub type AuthResult<T> = Result<T, AuthError>;

impl AuthError {
    /// An error with a code and its status.
    #[must_use]
    pub fn new(code: &'static str, status: u16, message: impl Into<String>) -> AuthError {
        AuthError { code, status, message: message.into(), retry_after: None, cause: None, detail: None }
    }

    /// The error with `detail` for the caller ([`AuthError::detail`]).
    #[must_use]
    pub fn with_detail(mut self, detail: serde_json::Value) -> AuthError {
        self.detail = Some(Box::new(detail));
        self
    }

    /// The error with the source of the fault, for the log of the caller. A `storage` error whose cause is a write that
    /// the read-only mode refused becomes [`AuthError::read_only`].
    #[must_use]
    pub fn with_cause(mut self, cause: impl Into<String>) -> AuthError {
        let cause = cause.into();
        if self.code == "storage" && cause.contains(ferrobase_data::READ_ONLY_MESSAGE) {
            return AuthError::read_only().with_cause(cause);
        }
        self.cause = Some(cause);
        self
    }

    /// `invalid_config` (400): a mistake in the configuration of a start (a flag, the env, the `.env` file, the
    /// configuration file or `package.json`). The message names the key and its source, never a value.
    #[must_use]
    pub fn invalid_config(message: impl Into<String>) -> AuthError {
        AuthError::new("invalid_config", 400, message)
    }

    /// `storage` (500): a database or file error. A failure of the start to read a key source or to check the key is
    /// one too: it is never an HTTP answer, and the message says what to do. A mistake in the configuration is
    /// [`AuthError::invalid_config`].
    ///
    /// The write errors reach this crate as text (`storage(format!("...: {error}"))`): a text that holds the refusal of
    /// the read-only mode (`ferrobase_data::READ_ONLY_MESSAGE`) gives [`AuthError::read_only`], so each write of auth that
    /// the mode refuses answers 503 `read_only` (plan 9-1, ruling 14).
    #[must_use]
    pub fn storage(message: impl Into<String>) -> AuthError {
        let message = message.into();
        if message.contains(ferrobase_data::READ_ONLY_MESSAGE) {
            return AuthError::read_only().with_cause(message);
        }
        AuthError::new("storage", 500, message)
    }

    /// `read_only` (503, `Retry-After: 2`): the app is in read-only mode, and the write did not run (plan 9-1, ruling 14).
    #[must_use]
    pub fn read_only() -> AuthError {
        AuthError {
            retry_after: Some(ferrobase_data::READ_ONLY_RETRY_AFTER_SECONDS),
            ..AuthError::new("read_only", 503, "the app is read-only now; send the request again later")
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AuthError {}
