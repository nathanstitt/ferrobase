//! The users routes of the test package (plan mail-1b, Task 4): they give the bodies of a request to the users handle of
//! the context (`cx.users()`), so that a test sees each answer of the handle on a real binary. The routes have no
//! sign-in, as the other routes of this test package; no product build holds it.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use ferrobase_packages::rust_package::{PackageContext, PackageError};
use serde::Deserialize;
use serde_json::json;

use crate::failure;

/// The routes `POST /api/fbtest/users/disable` and `GET /api/fbtest/users/admins`.
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    Router::new().route("/api/fbtest/users/disable", post(disable)).route("/api/fbtest/users/admins", get(admins)).with_state(cx.clone())
}

/// The body of `disable`: the user id and the reason.
#[derive(Deserialize)]
struct DisableBody {
    user: String,
    reason: String,
}

/// The answer of a refusal of the handle: 409 for `last_owner`, `last_superuser` and `user_deleted`, 403 for
/// `user_delete_refused` (core spec 6a), 404 for `not_found`, 400 for `invalid_request`, else 500.
fn refused(error: &PackageError) -> Response {
    let status = match error.code {
        "last_owner" | "last_superuser" | "user_deleted" => StatusCode::CONFLICT,
        "user_delete_refused" => StatusCode::FORBIDDEN,
        "not_found" => StatusCode::NOT_FOUND,
        "invalid_request" => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    failure(status, error.code, &error.message)
}

fn no_handle() -> Response {
    failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_no_users", "the context has no users handle")
}

/// `{ "disabled": true }` when the handle disabled the user, `false` when it was disabled already.
async fn disable(State(cx): State<Arc<PackageContext>>, Json(body): Json<DisableBody>) -> Response {
    let Some(users) = cx.users() else { return no_handle() };
    match users.disable(&body.user, &body.reason).await {
        Ok(disabled) => Json(json!({ "disabled": disabled })).into_response(),
        Err(error) => refused(&error),
    }
}

/// `{ "admins": [id, …] }`.
async fn admins(State(cx): State<Arc<PackageContext>>) -> Response {
    let Some(users) = cx.users() else { return no_handle() };
    match users.admins().await {
        Ok(ids) => Json(json!({ "admins": ids })).into_response(),
        Err(error) => refused(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status of each code of the handle, the codes of core spec 6a included. The twin: an unknown code is 500.
    #[test]
    fn each_refusal_has_its_status() {
        for (code, status) in [
            ("last_owner", StatusCode::CONFLICT),
            ("last_superuser", StatusCode::CONFLICT),
            ("user_deleted", StatusCode::CONFLICT),
            ("user_delete_refused", StatusCode::FORBIDDEN),
            ("not_found", StatusCode::NOT_FOUND),
            ("invalid_request", StatusCode::BAD_REQUEST),
            ("storage", StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            assert_eq!(refused(&PackageError { code, message: String::new() }).status(), status, "{code}");
        }
    }
}
