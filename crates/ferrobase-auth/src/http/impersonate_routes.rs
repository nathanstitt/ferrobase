//! The impersonation route of spec 12.5 (plan Task 31): R33 (`POST /impersonate`). A superuser with step-up, on a
//! session of kind `user`, acts as another user (spec 21). The answer has one access token and no refresh token, and
//! never sets a cookie, also for a browser.
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;

use super::{
    HttpState,
    guard::{Bearer, ClientInfo, JsonBody},
    session_routes::{caller, request_of},
};
use crate::{AuthError, AuthResult};

/// The route R33.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new().route("/impersonate", post(impersonate))
}

/// The body of R33.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImpersonateBody {
    user: String,
}

/// R33: the start of an impersonation session.
async fn impersonate(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<ImpersonateBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R33").await?;
    if !ferrobase_data::is_ulid(&body.user) {
        return Err(AuthError::new("invalid_request", 400, "the field user must be a user id (a ULID)"));
    }
    let answer = state.auth.blocking(move |auth| auth.impersonate(&caller, &body.user, &request_of(&client))).await?;
    Ok(Json(answer).into_response())
}
