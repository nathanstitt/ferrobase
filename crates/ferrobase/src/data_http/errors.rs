//! The error answers of the v1 data API: `{"error": {code, message, field?, reason?, retryAfter?}}` with the status of
//! each code.
use axum::response::Response;
use ferrobase_data::{QueryError, WriteError};
use ferrobase_sync::client_write::write_failure_body;
use ferrobase_sync::protocol::ErrorBody;
use serde_json::json;

use crate::routes_http::error_answer;

/// One error answer of the v1 data API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// The HTTP status.
    pub status: u16,
    /// The code that a client reads.
    pub code: String,
    /// The message for a person. It never holds a token, a filter value or a row value of another user.
    pub message: String,
    /// The field at fault of a refused write, when one field is.
    pub field: Option<String>,
    /// The app's code of a `rejected` write.
    pub reason: Option<String>,
    /// The seconds after which the client may send the request again (a 429 and a 503).
    pub retry_after: Option<u64>,
}

impl ApiError {
    /// An error with no wait, no field and no reason.
    #[must_use]
    pub fn new(status: u16, code: &str, message: &str) -> ApiError {
        ApiError { status, code: code.to_owned(), message: message.to_owned(), field: None, reason: None, retry_after: None }
    }

    /// `400 invalid_request`: the request is not of the form.
    #[must_use]
    pub fn invalid_request(message: &str) -> ApiError {
        ApiError::new(400, "invalid_request", message)
    }

    /// `404 not_found`: no record, or no path, of this name.
    #[must_use]
    pub fn not_found(message: &str) -> ApiError {
        ApiError::new(404, "not_found", message)
    }

    /// `404 unknown_collection` for the client's name `name`, shown with [`shown_name`]: a name that parses has no length
    /// limit, so the answer does not echo all of it.
    #[must_use]
    pub fn unknown_collection(name: &str) -> ApiError {
        ApiError::new(404, "unknown_collection", &format!("unknown collection \"{}\"", shown_name(name)))
    }

    /// `500 storage`: a fault of the server. The message is fixed; the caller logs the cause.
    #[must_use]
    pub fn storage() -> ApiError {
        ApiError::new(500, "storage", "the server could not read the data")
    }

    /// The answer.
    #[must_use]
    pub fn response(&self) -> Response {
        error_answer(self.status, &self.body(), self.retry_after)
    }

    /// The answer of the request `request_id`: a 500 body also has `requestId`, the value of the `X-Request-Id` of the
    /// answer (one id for each request), so that an operator finds the log line of the fault.
    #[must_use]
    pub fn response_of(&self, request_id: &str) -> Response {
        self.response_with_seq(request_id, None)
    }

    /// As [`ApiError::response_of`], with `seq` in the body when the request committed before it failed: the writes
    /// stayed, and the client must know (owner ruling (5) of Task 5, the rule of the RPC error body).
    #[must_use]
    pub fn response_with_seq(&self, request_id: &str, seq: Option<u64>) -> Response {
        let mut error = self.body();
        if self.status == 500 {
            error["requestId"] = json!(request_id);
        }
        if let Some(seq) = seq {
            error["seq"] = json!(seq);
        }
        error_answer(self.status, &error, self.retry_after)
    }

    /// The `error` object of the body.
    fn body(&self) -> serde_json::Value {
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(field) = &self.field {
            error["field"] = json!(field);
        }
        if let Some(reason) = &self.reason {
            error["reason"] = json!(reason);
        }
        if let Some(seconds) = self.retry_after {
            error["retryAfter"] = json!(seconds);
        }
        error
    }
}

/// The most bytes of a name of the client that an error message shows.
pub const SHOWN_NAME_BYTES: usize = 128;

/// `name` as an error message shows it: at most [`SHOWN_NAME_BYTES`] bytes, cut on a character boundary, then `…` when
/// it was cut.
#[must_use]
pub fn shown_name(name: &str) -> String {
    if name.len() <= SHOWN_NAME_BYTES {
        return name.to_owned();
    }
    let mut end = SHOWN_NAME_BYTES;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", name.get(..end).unwrap_or_default())
}

/// The answer of a refused read: the status of each `QueryError` code. A storage fault has a fixed message; its cause
/// goes to the log only.
#[must_use]
pub fn of_query(error: &QueryError) -> ApiError {
    if let QueryError::UnknownCollection(name) = error {
        return ApiError::unknown_collection(&name.to_string());
    }
    let code = error.code();
    let status = match code {
        "server_busy" => 503,
        "unknown_collection" => 404,
        "too_many_rows" | "too_many_groups" | "aggregate_overflow" => 422,
        "package_scope" => 403,
        "storage" => {
            tracing::error!(target: "ferrobase::data_api", %error, "a read of the data API failed");
            return ApiError::storage();
        }
        // invalid_expression, invalid_order, invalid_aggregate, invalid_expand, invalid_keys, invalid_search.
        _ => 400,
    };
    let mut answer = ApiError::new(status, code, &error.to_string());
    if status == 503 {
        answer.retry_after = Some(1);
    }
    answer
}

/// The status of the code of a refused write (Task 14). The data layer gives `rule_denied` also for a field that the user
/// cannot write, `conflict` also for a taken unique value and a restrict relation, and `sql_not_a_peer` for a package that
/// is not a peer; the names of the plan's list are kept too. A stored refusal has its stored code, so it gets the status
/// of that code.
#[must_use]
pub fn write_status(code: &str) -> u16 {
    match code {
        "rule_denied" | "field_denied" | "forbidden" | "not_a_peer" | "sql_not_a_peer" | "package_scope" => 403,
        "invalid_row" | "rejected" | "row_too_large" | "answer_too_large" => 422,
        "not_found" | "unknown_collection" => 404,
        // `write_conflict` (plan dav-4, Task 3e): a row that a guard read changed in each attempt of the server. Nothing
        // was written and nothing is stored with the key, so the client can send the write again.
        "conflict" | "taken" | "stale" | "referenced" | "key_reused" | "write_conflict" => 409,
        "write_too_large" => 413,
        "server_busy" | "hook_timeout" | "read_only" => 503,
        // storage, server_error, and a code that a client write never gives.
        _ => 500,
    }
}

/// The answer of a refused or failed write: the body of `write_failure_body` (the socket's body, so a `storage` or
/// `server_error` failure has a fixed message and its detail goes to the log) with the status of its code. A 503 of
/// `server_busy` or `read_only` has `Retry-After: 1`, as a 503 of a read has. A 503 of `hook_timeout` has none: the hook
/// limits count CPU time, so the same request passes the same limit again.
#[must_use]
pub fn of_write(error: &WriteError, request_id: &str) -> ApiError {
    if let WriteError::UnknownCollection(name) = error {
        return ApiError::unknown_collection(&name.to_string());
    }
    let body = write_failure_body(error, request_id);
    let status = write_status(&body.code);
    let mut answer = ApiError::new(status, &body.code, &body.message);
    answer.field = body.field;
    answer.reason = body.reason;
    answer.retry_after = retry_after_of(status, &answer.code);
    answer
}

/// The `Retry-After` of a failed write or call: 1 s for a 503 and a 429, except for `hook_timeout`, which a repeat
/// does not cure (see [`of_write`]).
fn retry_after_of(status: u16, code: &str) -> Option<u64> {
    ((status == 503 || status == 429) && code != "hook_timeout").then_some(1)
}

/// The status of the code of a failed call (Task 15, ruling 30). A call ends with the code of a write that it made, or
/// with a code of the call itself: `timeout` (504), `unknown_function` (a swap took the function away, 404), the codes
/// of a caller that is gone (401), and the codes that a function can throw. Each other code has the status of a write.
#[must_use]
pub fn call_status(code: &str) -> u16 {
    match code {
        "timeout" => 504,
        "unknown_function" => 404,
        "insufficient_scope" => 403,
        "invalid_token" | "token_expired" | "session_ended" => 401,
        "invalid_code" => 400,
        "too_large" => 413,
        "rate_limited" => 429,
        _ => write_status(code),
    }
}

/// The answer of a failed call: its error body with the status of its code. A 503 and a 429 have `Retry-After: 1`,
/// except a 503 of `hook_timeout` (see [`of_write`]).
#[must_use]
pub fn of_call(body: &ErrorBody) -> ApiError {
    let status = call_status(&body.code);
    let mut answer = ApiError::new(status, &body.code, &body.message);
    answer.field.clone_from(&body.field);
    answer.reason.clone_from(&body.reason);
    answer.retry_after = retry_after_of(status, &body.code);
    answer
}

#[cfg(test)]
mod tests {
    use ferrobase_data::{CollectionName, ExprError, OrderError};

    use super::*;

    /// The status of each code of a failed call: the codes of the call itself, the codes of a caller that is gone, the
    /// codes that a function throws, and a code of a write. A 503 and a 429 have `Retry-After: 1`, except `hook_timeout`.
    #[test]
    fn the_status_of_each_call_code() {
        let cases = [
            ("timeout", 504),
            ("server_busy", 503),
            ("hook_timeout", 503),
            ("read_only", 503),
            ("unknown_function", 404),
            ("not_found", 404),
            ("insufficient_scope", 403),
            ("rule_denied", 403),
            ("invalid_token", 401),
            ("token_expired", 401),
            ("session_ended", 401),
            ("invalid_code", 400),
            ("rejected", 422),
            ("invalid_row", 422),
            ("conflict", 409),
            ("write_conflict", 409),
            ("too_large", 413),
            ("rate_limited", 429),
            ("server_error", 500),
            ("out_of_memory", 500),
            ("storage", 500),
        ];
        for (code, status) in cases {
            assert_eq!(call_status(code), status, "{code}");
        }
        let mut body = ErrorBody::new("rejected", "no".into());
        body.field = Some("title".into());
        body.reason = Some("guard_no".into());
        let answer = of_call(&body);
        assert_eq!(
            (answer.status, answer.field.as_deref(), answer.reason.as_deref(), answer.retry_after),
            (422, Some("title"), Some("guard_no"), None)
        );
        assert_eq!(of_call(&ErrorBody::new("server_busy", "busy".into())).retry_after, Some(1));
        assert_eq!(of_call(&ErrorBody::new("hook_timeout", "late".into())).retry_after, None);
        assert_eq!(of_call(&ErrorBody::new("rate_limited", "slow".into())).retry_after, Some(1));
        assert_eq!(of_call(&ErrorBody::new("timeout", "late".into())).retry_after, None);
    }

    /// The `error` object of an answer.
    async fn error_of(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("a body");
        serde_json::from_slice::<serde_json::Value>(&bytes).expect("a JSON body")["error"].clone()
    }

    /// M3 of the final review: the 500 body of a storage fault (which a test of the server cannot force: the database
    /// gives no `QueryError::Storage` on demand, and the work of a route does not panic) and of a failed write has
    /// `requestId`. Twin: a 503 and a 422 have none.
    #[tokio::test]
    async fn a_500_body_has_the_request_id() {
        let storage = error_of(ApiError::storage().response_of("api-7")).await;
        assert_eq!((&storage["code"], &storage["requestId"]), (&json!("storage"), &json!("api-7")), "{storage}");
        let failed = error_of(of_write(&WriteError::ServerError("x".into()), "api-8").response_of("api-8")).await;
        assert_eq!((&failed["code"], &failed["requestId"]), (&json!("server_error"), &json!("api-8")), "{failed}");
        for answer in [of_write(&WriteError::Busy, "api-9"), ApiError::new(422, "rejected", "no")] {
            let error = error_of(answer.response_of("api-9")).await;
            assert_eq!(error.get("requestId"), None, "{error}");
        }
    }

    /// Item (c): a name over 128 bytes is cut on a character boundary, then `…`; a name of 128 bytes or less is whole.
    #[test]
    fn a_long_name_is_cut_on_a_character_boundary() {
        let exact = "a".repeat(SHOWN_NAME_BYTES);
        assert_eq!(shown_name(&exact), exact, "128 bytes are shown whole");
        assert_eq!(shown_name(&format!("{exact}b")), format!("{exact}…"));
        // 127 bytes, then a character of 2 bytes over the boundary: the cut is before it.
        let split = format!("{}é tail", "a".repeat(SHOWN_NAME_BYTES - 1));
        assert_eq!(shown_name(&split), format!("{}…", "a".repeat(SHOWN_NAME_BYTES - 1)));
        let unknown = of_query(&QueryError::UnknownCollection(CollectionName::parse("rmt/items").expect("an address")));
        assert_eq!(unknown.message, r#"unknown collection "rmt/items""#);
    }

    /// The status of each code of a refused read.
    #[test]
    fn the_status_of_each_query_code() {
        let collection = CollectionName::parse("rmt/items").expect("an address");
        let cases = [
            (QueryError::Stopped, 503, "server_busy"),
            (QueryError::UnknownCollection(collection), 404, "unknown_collection"),
            (QueryError::InvalidExpression(ExprError::TooLarge), 400, "invalid_expression"),
            (QueryError::InvalidOrder(OrderError::Limit { limit: 0, max: 1000 }), 400, "invalid_order"),
            (QueryError::TooManyRows { limit: 5 }, 422, "too_many_rows"),
            (QueryError::TooManyGroups { limit: 5 }, 422, "too_many_groups"),
            (QueryError::AggregateOverflow { measure: "n".into() }, 422, "aggregate_overflow"),
            (QueryError::PackageScope("no".into()), 403, "package_scope"),
            (QueryError::Storage("disk I/O error in /secret/path".into()), 500, "storage"),
        ];
        for (error, status, code) in cases {
            let answer = of_query(&error);
            assert_eq!((answer.status, answer.code.as_str()), (status, code), "{error}");
        }
        let storage = of_query(&QueryError::Storage("disk I/O error in /secret/path".into()));
        assert!(!storage.message.contains("secret"), "the message of a fault is fixed");
        assert_eq!(of_query(&QueryError::Stopped).retry_after, Some(1));
    }

    /// The status, the code and the wait of one `WriteError`: each variant of `database.rs` at this time has a row, so
    /// the status of each is a decision, not the default 500 (review of Task 14, M6). A new variant needs a row here and
    /// a value in [`each_write_error_variant_has_its_status`]. Each 503 has `Retry-After: 1`, as a 503 of a read has
    /// (M1), except `hook_timeout`: a repeat passes the same CPU limit again.
    fn expected(error: &WriteError) -> (u16, &'static str, Option<u64>) {
        match error {
            WriteError::UnknownCollection(_) => (404, "unknown_collection", None),
            WriteError::RuleDenied { .. } | WriteError::FieldDenied { .. } | WriteError::Forbidden => (403, "rule_denied", None),
            WriteError::InvalidRow { .. } => (422, "invalid_row", None),
            WriteError::RowTooLarge { .. } => (422, "row_too_large", None),
            WriteError::AnswerTooLarge => (422, "answer_too_large", None),
            WriteError::Rejected { .. } => (422, "rejected", None),
            WriteError::ServerError(_) => (500, "server_error", None),
            WriteError::HookTimeout { .. } => (503, "hook_timeout", None),
            WriteError::Busy => (503, "server_busy", Some(1)),
            WriteError::NotFound { .. } => (404, "not_found", None),
            WriteError::Referenced { .. } | WriteError::Taken { .. } | WriteError::Conflict { .. } => (409, "conflict", None),
            WriteError::Stale { .. } => (409, "stale", None),
            WriteError::NotAPeer(_) => (403, "sql_not_a_peer", None),
            WriteError::PackageScope(_) => (403, "package_scope", None),
            // A seed write never comes from a client: its code is unknown to the API, which fails closed.
            WriteError::SeedPut { code, .. } => (500, code, None),
            WriteError::Storage(_) => (500, "storage", None),
            WriteError::KeyReused => (409, "key_reused", None),
            // A stored refusal has the status of its stored code.
            WriteError::Stored { code, .. } => (write_status(code), code, (write_status(code) == 503).then_some(1)),
            WriteError::ReadOnly => (503, "read_only", Some(1)),
            // Plan dav-4, Task 3e: a row that a guard read changed in each attempt of the server. The code tells it from
            // `conflict`, and nothing was written, so the client can send it again.
            WriteError::WriteConflict { .. } => (409, "write_conflict", None),
            WriteError::TooLarge { .. } => (413, "write_too_large", None),
            // `WriteError` is `#[non_exhaustive]`, so this crate needs a wildcard: a value with no row above fails the
            // test on its status 0.
            _ => (0, "a variant with no row in this test", None),
        }
    }

    /// M6 and M1: one value of each `WriteError` variant gives the status, the code and the wait of [`expected`].
    #[test]
    fn each_write_error_variant_has_its_status() {
        let items = CollectionName::parse("rmt/items").expect("an address");
        let id = ferrobase_data::RowId::from("r1".to_owned());
        let every = [
            WriteError::UnknownCollection(items.clone()),
            WriteError::RuleDenied { collection: items.clone(), op: "create" },
            WriteError::FieldDenied { collection: items.clone(), field: "secret".into() },
            WriteError::InvalidRow { collection: items.clone(), message: "bad".into(), field: None },
            WriteError::RowTooLarge { collection: items.clone(), field: None },
            WriteError::AnswerTooLarge,
            WriteError::Rejected { reason: "no".into(), message: "no".into(), field: None },
            WriteError::Forbidden,
            WriteError::ServerError("x".into()),
            WriteError::HookTimeout { limit: ferrobase_data::Limit::Guard, op: ferrobase_data::OpKind::Write },
            WriteError::Busy,
            WriteError::NotFound { collection: items.clone(), id: id.clone() },
            WriteError::Referenced { collection: items.clone(), id: id.clone() },
            WriteError::Stale { collection: items.clone(), id: id.clone() },
            WriteError::WriteConflict { collection: items.clone(), id: id.clone() },
            WriteError::Conflict { collection: items.clone(), id },
            WriteError::Taken { collection: items, fields: vec!["title".into()] },
            WriteError::NotAPeer("no".into()),
            WriteError::PackageScope("no".into()),
            WriteError::SeedPut { code: "seed_ended", message: "no".into() },
            WriteError::Storage("x".into()),
            WriteError::KeyReused,
            WriteError::Stored { code: "rejected", message: "no".into(), field: None, reason: None },
            WriteError::Stored { code: "server_busy", message: "no".into(), field: None, reason: None },
            WriteError::ReadOnly,
        ];
        for error in every {
            let answer = of_write(&error, "api-1");
            assert_eq!((answer.status, answer.code.as_str(), answer.retry_after), expected(&error), "{error}");
        }
    }

    /// The status of each code of a refused write; a stored refusal has the status of its stored code; a storage fault
    /// has the fixed message.
    #[test]
    fn the_status_of_each_write_code() {
        let items = CollectionName::parse("rmt/items").expect("an address");
        let id = ferrobase_data::RowId::from("r1".to_owned());
        let stored = |code: &'static str| WriteError::Stored { code, message: "stored".into(), field: None, reason: None };
        let cases = [
            (WriteError::RuleDenied { collection: items.clone(), op: "create" }, 403, "rule_denied"),
            (WriteError::FieldDenied { collection: items.clone(), field: "secret".into() }, 403, "rule_denied"),
            (WriteError::Forbidden, 403, "rule_denied"),
            (WriteError::NotAPeer("no".into()), 403, "sql_not_a_peer"),
            (WriteError::PackageScope("no".into()), 403, "package_scope"),
            (WriteError::InvalidRow { collection: items.clone(), message: "bad".into(), field: Some("title".into()) }, 422, "invalid_row"),
            (WriteError::Rejected { reason: "guard_no".into(), message: "no".into(), field: Some("title".into()) }, 422, "rejected"),
            (WriteError::NotFound { collection: items.clone(), id: id.clone() }, 404, "not_found"),
            (WriteError::UnknownCollection(items.clone()), 404, "unknown_collection"),
            (WriteError::Conflict { collection: items.clone(), id: id.clone() }, 409, "conflict"),
            (WriteError::Taken { collection: items.clone(), fields: vec!["title".into()] }, 409, "conflict"),
            (WriteError::Referenced { collection: items.clone(), id: id.clone() }, 409, "conflict"),
            (WriteError::Stale { collection: items.clone(), id }, 409, "stale"),
            (WriteError::KeyReused, 409, "key_reused"),
            (WriteError::Busy, 503, "server_busy"),
            (WriteError::ReadOnly, 503, "read_only"),
            (WriteError::TooLarge { bytes: 9, cap: 8 }, 413, "write_too_large"),
            (WriteError::Storage("disk I/O error in /secret/path".into()), 500, "storage"),
            (WriteError::ServerError("panic in /secret/path".into()), 500, "server_error"),
            (stored("rejected"), 422, "rejected"),
            (stored("conflict"), 409, "conflict"),
        ];
        for (error, status, code) in cases {
            let answer = of_write(&error, "api-1");
            assert_eq!((answer.status, answer.code.as_str()), (status, code), "{error}");
        }
        for name in ["field_denied", "forbidden", "not_a_peer"] {
            assert_eq!(write_status(name), 403, "{name}");
        }
        for name in ["taken", "referenced"] {
            assert_eq!(write_status(name), 409, "{name}");
        }
        assert_eq!(write_status("hook_timeout"), 503);
        assert_eq!(write_status("write_too_large"), 413);
        let rejected =
            of_write(&WriteError::Rejected { reason: "guard_no".into(), message: "no".into(), field: Some("title".into()) }, "api-1");
        assert_eq!((rejected.field.as_deref(), rejected.reason.as_deref()), (Some("title"), Some("guard_no")));
        let late = of_write(&WriteError::HookTimeout { limit: ferrobase_data::Limit::Commit, op: ferrobase_data::OpKind::Write }, "api-1");
        assert_eq!(
            (late.status, late.code.as_str(), late.reason.as_deref(), late.retry_after),
            (503, "hook_timeout", Some("commit"), None)
        );
        assert!(!of_write(&WriteError::Storage("/secret/path".into()), "api-1").message.contains("secret"), "a fixed message");
        assert_eq!(of_write(&WriteError::Busy, "api-1").retry_after, Some(1));
    }
}
