//! The client side of the JSON forms of the server (plan remote-cli-1, "Names that the tasks share"). Each form is read
//! with `serde`; a form that does not parse is the error `invalid_answer`.

use serde::Deserialize;
use serde_json::Value;

use crate::{error::RemoteError, exit::Exit};

/// The answer of `GET /api/auth/tokens/current` (ruling 17): the API token of the request and its user. It never holds
/// the token text.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenCurrent {
    /// The user of the token.
    pub user: TokenUser,
    /// The token.
    pub token: TokenInfo,
}

/// The user of [`TokenCurrent`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUser {
    /// The user id.
    pub id: String,
    /// The email; `None` for a user with no email.
    pub email: Option<String>,
}

/// The token of [`TokenCurrent`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenInfo {
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// The kind of the row, such as `personal`.
    pub kind: String,
    /// The scopes.
    pub scopes: Vec<String>,
    /// When it was made, in milliseconds.
    pub created_at: i64,
    /// The end, in milliseconds; `None` for "never".
    pub expires_at: Option<i64>,
}

/// Reads the JSON form `T` from `body` of an answer of `what` (such as `GET /api/auth/tokens/current`).
///
/// # Errors
///
/// `invalid_answer` (exit 1) when `body` is not of the form. The message never holds the body: it can hold a secret.
pub fn parse<T: serde::de::DeserializeOwned>(body: Value, what: &str) -> Result<T, RemoteError> {
    serde_json::from_value(body)
        .map_err(|_| RemoteError::new("invalid_answer", format!("the answer of {what} is not of the expected form"), Exit::Failure))
}
