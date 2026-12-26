//! The data routes of `fbtest` (plan dav-1b, Task 7): each route calls one data handle of the context, so that the tests
//! of the binary reach `PackageContext::as_user` and `PackageContext::system` through HTTP.
//!
//! These routes are test code: they take the user from the request (no sign-in). Only the binary of the tests has
//! `fbtest` (cargo feature `test-support`), so no product build serves them.
//!
//! Each route answers JSON. A `DataError` is `{"error": {"kind", "code"}}` with a status of its kind; a context with no
//! data parts is 503 `fbtest_no_data`.
use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ferrobase_data::{Row, User, UserId};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};
use ferrobase_packages::rust_package::PackageContext;
use serde_json::{Value, json};

use crate::failure;

/// The kind of a refusal, by its variant: the tests assert it beside the code (a `Hook` has the app's code).
fn kind(error: &DataError) -> &'static str {
    match error {
        DataError::NotFound => "not_found",
        DataError::Rule => "rule",
        DataError::Hook { .. } => "hook",
        DataError::HookFailed { .. } => "hook_failed",
        DataError::Conflict => "conflict",
        DataError::Validation { .. } => "validation",
        DataError::RowTooLarge { .. } => "row_too_large",
        DataError::Stale => "stale",
        DataError::WriteConflict => "write_conflict",
        DataError::Busy => "busy",
        DataError::Address { .. } => "address",
        DataError::Storage(_) => "storage",
        DataError::ReadOnly => "read_only",
        DataError::UnknownActor => "unknown_actor",
        DataError::AuditReadOnly => "audit_read_only",
        DataError::Scope => "scope",
        DataError::Audit { .. } => "audit",
        DataError::AuditEvent { .. } => "audit_event",
        DataError::TooLarge { .. } => "too_large",
    }
}

/// The answer of a refusal: a status of its kind and a body with its kind and its code. `read_only` is 503 with
/// `Retry-After: 2` (plan 9-1, ruling 14).
fn refused(error: &DataError) -> Response {
    let status = match error {
        DataError::NotFound => StatusCode::NOT_FOUND,
        DataError::Rule
        | DataError::Hook { .. }
        | DataError::Address { .. }
        | DataError::Scope
        | DataError::AuditReadOnly
        | DataError::Audit { .. } => StatusCode::FORBIDDEN,
        DataError::Conflict | DataError::Stale | DataError::WriteConflict => StatusCode::CONFLICT,
        DataError::RowTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        DataError::Validation { .. } | DataError::UnknownActor | DataError::AuditEvent { .. } => StatusCode::BAD_REQUEST,
        DataError::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        DataError::Busy | DataError::ReadOnly => StatusCode::SERVICE_UNAVAILABLE,
        DataError::HookFailed { .. } | DataError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let body = Json(json!({ "error": { "kind": kind(error), "code": error.code(), "message": error.to_string() } }));
    match error {
        DataError::ReadOnly => (status, [(axum::http::header::RETRY_AFTER, "2")], body).into_response(),
        _ => (status, body).into_response(),
    }
}

fn bad_request(message: &str) -> Response {
    failure(StatusCode::BAD_REQUEST, "fbtest_bad_request", message)
}

/// The handle of the user that `user` and `role` name: `system()` when `user` is `None`. An empty user id is a bad request:
/// a rule that compares a relation with the user's id would match each row whose relation is empty. A context with no data
/// parts is 503.
fn handle(cx: &PackageContext, user: Option<&str>, role: Option<&str>) -> Result<PackageData, NoHandle> {
    let data = match user {
        None => cx.system(),
        Some("") => return Err(NoHandle::EmptyUser),
        Some(id) => cx.as_user(User::server(UserId::from(id), role.unwrap_or("member").to_string())),
    };
    data.ok_or(NoHandle::NoData)
}

/// Why a route has no handle.
enum NoHandle {
    /// The request names a user with an empty id.
    EmptyUser,
    /// The binary gave the package no data parts.
    NoData,
}

impl NoHandle {
    fn answer(&self) -> Response {
        match self {
            NoHandle::EmptyUser => failure(StatusCode::BAD_REQUEST, "fbtest_empty_user", "the user id is empty"),
            NoHandle::NoData => failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_data", "the binary gave this package no data parts"),
        }
    }
}

/// The user of a body: its text `user` (`null` or absent is the system) and its text `role`.
fn body_user(body: &Value) -> (Option<&str>, Option<&str>) {
    (body["user"].as_str(), body["role"].as_str())
}

/// The text `key` of `value`; the error is the message of a bad request.
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key].as_str().ok_or_else(|| format!("the text {key} is missing"))
}

/// The row `key` of `value`; the error is the message of a bad request.
fn row(value: &Value, key: &str) -> Result<Row, String> {
    ferrobase_json::from_value(value[key].clone()).map_err(|error| format!("{key} is not a row: {error}"))
}

/// The op of a write body: `{"type": "insert", "collection", "row"}`, `{"type": "update", "collection", "id", "set"}` or
/// `{"type": "delete", "collection", "id"}`, with the `version` of the body for an update and a delete. The error is the
/// message of a bad request.
fn data_op(body: &Value) -> Result<DataOp, String> {
    let op = &body["op"];
    let collection = text(op, "collection")?.to_string();
    let version = body["version"].as_i64();
    match text(op, "type")? {
        "insert" => Ok(DataOp::Insert { collection, row: row(op, "row")? }),
        "update" => Ok(DataOp::Update { collection, id: text(op, "id")?.to_string(), set: row(op, "set")?, version }),
        "delete" => Ok(DataOp::Delete { collection, id: text(op, "id")?.to_string(), version }),
        other => Err(format!("the op type {other} is not insert, update or delete")),
    }
}

/// Runs the blocking call `work` of a data handle on the blocking pool, and answers its value or its refusal.
async fn answer<T: Send + 'static>(work: impl FnOnce() -> Result<T, DataError> + Send + 'static, ok: impl FnOnce(T) -> Value) -> Response {
    match ferrobase_spawn::spawn_blocking(work).await {
        Ok(Ok(value)) => Json(ok(value)).into_response(),
        Ok(Err(error)) => refused(&error),
        Err(error) => failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_join", &error.to_string()),
    }
}

/// `POST /api/fbtest/data/write`: `{"user": id | null, "role", "op", "version"?, "actor"?}`. With `actor`, the handle is
/// `with_actor(actor)`. Answers `{"rows": [...]}`, the stored row of an insert or an update.
pub(crate) async fn write(State(cx): State<Arc<PackageContext>>, Json(body): Json<Value>) -> Response {
    let (user, role) = body_user(&body);
    let data = match handle(&cx, user, role) {
        Ok(data) => data,
        Err(refusal) => return refusal.answer(),
    };
    let data = match body["actor"].as_str() {
        Some(actor) => data.with_actor(actor),
        None => data,
    };
    let op = match data_op(&body) {
        Ok(op) => op,
        Err(message) => return bad_request(&message),
    };
    answer(move || data.batch(vec![op]), |rows| json!({ "rows": rows })).await
}

/// `POST /api/fbtest/data/can`: `{"user", "role", "check": "read" | "create" | "update" | "delete", "collection", "id"?,
/// "row"?}`. The row of `create` is the new row, of `update` the changed fields. Answers `{"allowed": bool}`.
pub(crate) async fn can(State(cx): State<Arc<PackageContext>>, Json(body): Json<Value>) -> Response {
    let (user, role) = body_user(&body);
    let data = match handle(&cx, user, role) {
        Ok(data) => data,
        Err(refusal) => return refusal.answer(),
    };
    let (check, collection, id, row) = match can_args(&body) {
        Ok(parsed) => parsed,
        Err(message) => return bad_request(&message),
    };
    let work = move || match check.as_str() {
        "read" => data.can_read(&collection, &id),
        "create" => data.can_create(&collection, &row),
        "update" => data.can_update(&collection, &id, &row),
        "delete" => data.can_delete(&collection, &id),
        other => Err(DataError::Validation { field: None, message: format!("the check {other} is not read, create, update or delete") }),
    };
    answer(work, |allowed| json!({ "allowed": allowed })).await
}

/// The check, the collection, the id (empty when absent) and the row (empty when absent) of a `can` body. The error is the
/// message of a bad request.
fn can_args(body: &Value) -> Result<(String, String, String, Row), String> {
    let check = text(body, "check")?.to_string();
    let collection = text(body, "collection")?.to_string();
    let id = body["id"].as_str().unwrap_or_default().to_string();
    let row = if body["row"].is_null() { Row::new() } else { row(body, "row")? };
    Ok((check, collection, id, row))
}

/// `GET /api/fbtest/data/get?user=&role=&collection=&id=`: no `user` is the system. Answers `{"row": row | null}`.
pub(crate) async fn get(State(cx): State<Arc<PackageContext>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let data = match handle(&cx, query.get("user").map(String::as_str), query.get("role").map(String::as_str)) {
        Ok(data) => data,
        Err(refusal) => return refusal.answer(),
    };
    let (Some(collection), Some(id)) = (query.get("collection").cloned(), query.get("id").cloned()) else {
        return bad_request("the query needs collection and id");
    };
    answer(move || data.get(&collection, &id), |row| json!({ "row": row })).await
}

/// `GET /api/fbtest/data/find?user=&role=&collection=`: each row of `collection` that the handle may read, with no filter
/// and no order; no `user` is the system. Answers `{"rows": [...]}`.
pub(crate) async fn find(State(cx): State<Arc<PackageContext>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let data = match handle(&cx, query.get("user").map(String::as_str), query.get("role").map(String::as_str)) {
        Ok(data) => data,
        Err(refusal) => return refusal.answer(),
    };
    let Some(collection) = query.get("collection").cloned() else {
        return bad_request("the query needs collection");
    };
    answer(move || data.find(&collection, None, &[], None), |rows| json!({ "rows": rows })).await
}
