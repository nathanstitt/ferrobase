//! The client side of the JSON forms of the server (plan remote-cli-1, "Names that the tasks share"). Each form is read
//! with `serde`; a form that does not parse is the error `invalid_answer`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{error::RemoteError, exit::Exit};

/// The path below which the v1 data API of the server is.
pub const V1: &str = "/api/ferrobase/v1";

/// The body of `POST records/query`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryRequest {
    /// The address of the collection.
    pub collection: String,
    /// The filter, in the JSON form of a sync subscription.
    #[serde(rename = "where", skip_serializing_if = "Option::is_none")]
    pub filter: Option<Value>,
    /// The order terms: `{field, direction, nulls}`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order_by: Vec<Value>,
    /// The number of records of a page; the server has a default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `nextCursor` of the page before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// The fields to give besides `id`; all fields when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

/// The answer of `POST records/query`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryAnswer {
    /// The records of the page.
    pub records: Vec<Value>,
    /// The cursor of the next page; `None` at the end.
    pub next_cursor: Option<String>,
    /// The sequence number of the last commit that the page includes.
    pub seq: u64,
}

/// The body of `POST records/write`: the ops (the socket's `WriteOp` JSON) and the mark of a dry run.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteRequest {
    /// The ops, in order.
    pub ops: Vec<Value>,
    /// Do each step of the write, then roll back.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

/// The answer of `POST records/write`: `{seq, ids, records?}`, or `{dryRun: true, ids, records}`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteAnswer {
    /// The sequence number of the commit; `None` for a dry run.
    #[serde(default)]
    pub seq: Option<u64>,
    /// True for a dry run.
    #[serde(default)]
    pub dry_run: bool,
    /// The id of each op, in op order.
    pub ids: Vec<String>,
    /// The record of each insert and update, in op order (`null`: the user cannot read it); `None` when the token has
    /// no scope `read`.
    #[serde(default)]
    pub records: Option<Vec<Value>>,
}

/// The answer of `POST call/{name}`: the value of the function and the sequence number of its last commit.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallAnswer {
    /// The value of the function.
    pub value: Value,
    /// The sequence number of the last commit of the call; `None` when it wrote nothing.
    pub seq: Option<u64>,
}

/// The answer of `POST files` (fact B11): the file of the bytes that the request sent.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct FileAnswer {
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// The size in bytes.
    pub size: u64,
    /// The type that the server found.
    #[serde(rename = "type")]
    pub file_type: String,
}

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
    ferrobase_json::from_value(body)
        .map_err(|_| RemoteError::new("invalid_answer", format!("the answer of {what} is not of the expected form"), Exit::Failure))
}
