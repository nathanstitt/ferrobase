//! The push route of the test package (plan mail-1b, Task 5): it gives a request body to the push handle of the context
//! (`cx.push()`), so that a test sees the answer of the handle on a real binary. The route has no sign-in, as the other
//! routes of this test package; no product build holds it. No answer holds a title, a body or a data value.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use ferrobase_js::push::AppPushTarget;
use ferrobase_packages::package_handles::PushRequest;
use ferrobase_packages::rust_package::PackageContext;
use serde::Deserialize;
use serde_json::json;

use crate::failure;

/// The route `POST /api/fbtest/push`.
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    Router::new().route("/api/fbtest/push", post(send)).with_state(cx.clone())
}

/// The body of `send`: the users, a title and an optional collapse key.
#[derive(Deserialize)]
struct SendBody {
    users: Vec<String>,
    title: String,
    collapse_key: Option<String>,
}

/// The status of a refusal: 429 for `rate_limited`, 400 for `invalid_request` and `limit_exceeded`, else 500.
fn status_of(code: &str) -> StatusCode {
    match code {
        "rate_limited" => StatusCode::TOO_MANY_REQUESTS,
        "invalid_request" | "limit_exceeded" => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// `{ "sent", "failed", "disabled" }` when the handle sent the message, else the code of its refusal.
async fn send(State(cx): State<Arc<PackageContext>>, Json(body): Json<SendBody>) -> Response {
    let Some(push) = cx.push() else {
        return failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_no_push", "the context has no push handle");
    };
    let request = PushRequest {
        target: AppPushTarget::Users(body.users),
        title: Some(body.title),
        body: None,
        data: Default::default(),
        badge: None,
        sound: None,
        collapse_key: body.collapse_key,
        tag: None,
        ttl_seconds: None,
    };
    match push.send(request).await {
        Ok(counts) => Json(json!({ "sent": counts.sent, "failed": counts.failed, "disabled": counts.disabled })).into_response(),
        Err(refusal) => failure(status_of(refusal.code), refusal.code, &refusal.message),
    }
}
