//! The one error type of the client. Each error has a code that an agent can read, a message for a person, and the
//! exit code of its class. An error never holds a token, a password or an MFA code.

use std::fmt;

use serde_json::Value;

use crate::exit::Exit;

/// An error of a remote command. With `--json` it is the document
/// `{"error": {code, message, hint, status, requestId, seq}}` (see [`crate::output::ErrorDoc`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteError {
    /// The code: a client code (`usage`, `not_signed_in`, …) or the code that the server gave.
    pub code: String,
    /// The message for a person.
    pub message: String,
    /// What to do next, when the client knows it.
    pub hint: Option<String>,
    /// The HTTP status of the answer that gave the error, when there was an answer.
    pub status: Option<u16>,
    /// The `X-Request-Id` of the answer that gave the error, when there was one.
    pub request_id: Option<String>,
    /// The commit sequence of the last write of a request that failed after it wrote (the `seq` of the error body, or
    /// the `Ferrobase-Seq` header of a route answer); `None` when the server gave none. The write stayed.
    pub seq: Option<u64>,
    /// The exit code of the class of the error.
    pub exit: Exit,
}

impl RemoteError {
    /// An error with no hint, status and request id.
    #[must_use]
    pub fn new(code: &str, message: impl Into<String>, exit: Exit) -> RemoteError {
        RemoteError { code: code.to_owned(), message: message.into(), hint: None, status: None, request_id: None, seq: None, exit }
    }

    /// The same error with the hint `hint`.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> RemoteError {
        self.hint = Some(hint.into());
        self
    }

    /// A usage error: code `usage`, exit 2.
    #[must_use]
    pub fn usage(message: impl Into<String>) -> RemoteError {
        RemoteError::new("usage", message, Exit::Usage)
    }

    /// The command needs a decision flag, which `hint` names: code `decision_needed`, exit 3.
    #[must_use]
    pub fn decision(message: impl Into<String>, hint: impl Into<String>) -> RemoteError {
        RemoteError::new("decision_needed", message, Exit::Decision).with_hint(hint)
    }

    /// No credential for the context: code `not_signed_in`, exit 4.
    #[must_use]
    pub fn not_signed_in(message: impl Into<String>) -> RemoteError {
        RemoteError::new("not_signed_in", message, Exit::SignIn)
    }

    /// No answer came: code `network`, exit 8. The request did not reach the server, or it can be sent again.
    #[must_use]
    pub fn network(message: impl Into<String>) -> RemoteError {
        RemoteError::new("network", message, Exit::Unavailable)
    }

    /// The connection ended after the request was sent: code `unknown_outcome`, exit 9.
    #[must_use]
    pub fn unknown_outcome(message: impl Into<String>) -> RemoteError {
        RemoteError::new("unknown_outcome", message, Exit::Unknown)
    }

    /// The command is not in this version of the client: code `not_implemented`, exit 1.
    #[must_use]
    pub fn not_implemented(command: &str) -> RemoteError {
        RemoteError::new("not_implemented", format!("`{command}` is not implemented yet"), Exit::Failure)
    }

    /// The error of an answer with the error status `status` and the JSON body `body` (`{"error": {code, message}}`).
    /// A body with no error object gives the code `invalid_answer`. The exit code comes from the status. A `seq` of the
    /// error object is kept.
    #[must_use]
    pub fn from_answer(status: u16, body: &Value, request_id: Option<String>) -> RemoteError {
        let error = body.get("error");
        let text = |key: &str| error.and_then(|error| error.get(key)).and_then(Value::as_str).map(str::to_owned);
        let (code, message) = match (text("code"), text("message")) {
            (Some(code), Some(message)) => (code, message),
            (Some(code), None) => (code.clone(), format!("the server refused the request: {code}")),
            _ => ("invalid_answer".to_owned(), format!("the server answered {status} with no error document")),
        };
        let seq = error.and_then(|error| error.get("seq")).and_then(Value::as_u64);
        RemoteError { code, message, hint: None, status: Some(status), request_id, seq, exit: Exit::of_status(status) }
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for RemoteError {}
