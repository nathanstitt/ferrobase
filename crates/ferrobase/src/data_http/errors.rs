//! The error answers of the v1 data API: `{"error": {code, message, retryAfter?}}` with the status of each code.
use axum::response::Response;
use ferrobase_data::QueryError;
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
    /// The seconds after which the client may send the request again (a 429 and a 503).
    pub retry_after: Option<u64>,
}

impl ApiError {
    /// An error with no wait.
    #[must_use]
    pub fn new(status: u16, code: &str, message: &str) -> ApiError {
        ApiError { status, code: code.to_owned(), message: message.to_owned(), retry_after: None }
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

    /// `500 storage`: a fault of the server. The message is fixed; the caller logs the cause.
    #[must_use]
    pub fn storage() -> ApiError {
        ApiError::new(500, "storage", "the server could not read the data")
    }

    /// The answer.
    #[must_use]
    pub fn response(&self) -> Response {
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(seconds) = self.retry_after {
            error["retryAfter"] = json!(seconds);
        }
        error_answer(self.status, &error, self.retry_after)
    }
}

/// The answer of a refused read: the status of each `QueryError` code. A storage fault has a fixed message; its cause
/// goes to the log only.
#[must_use]
pub fn of_query(error: &QueryError) -> ApiError {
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

#[cfg(test)]
mod tests {
    use ferrobase_data::{CollectionName, ExprError, OrderError};

    use super::*;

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
}
