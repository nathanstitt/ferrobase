//! The answer of an error (spec 11): `{"error": {"code", "message", "retryAfter"?, "detail"?}}` with its status, `no-store`,
//! `nosniff`, and `Retry-After` when the error has a wait.
use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::AuthError;

/// `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`, which each answer of `/api` has (spec 11).
pub(crate) fn api_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(seconds) = self.retry_after {
            error["retryAfter"] = json!(seconds);
        }
        if let Some(detail) = &self.detail {
            error["detail"] = (**detail).clone();
        }
        let mut response = (status, axum::Json(json!({"error": error}))).into_response();
        api_headers(&mut response);
        if let Some(seconds) = self.retry_after
            && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        // A refusal of the read-only mode is no fault of the server: it is not logged at each request. A failed seat
        // check has its one error line from the data layer (with the kind and the cause), so it gets no second one.
        if status.is_server_error() && self.code != "read_only" && self.code != "seat_check_failed" {
            // The message holds no secret (`AuthError`); the code and the message help the operator.
            tracing::error!(code = self.code, message = %self.message, "an auth request failed");
        }
        response
    }
}
