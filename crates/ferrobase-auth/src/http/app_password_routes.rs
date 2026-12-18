//! The app password route of plan dav-1a (ruling 12): R54 (`POST /app-passwords`, with step-up). There is no list
//! route and no revoke route: a client reads and deletes the rows of the core collection `app_passwords` through sync.
//! An API token and an impersonation session call no route of this file.
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::post,
};

use super::{
    HttpState,
    guard::{Bearer, JsonBody},
    session_routes::caller,
};
use crate::{AuthResult, app_passwords::NewAppPassword};

/// The route R54.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new().route("/app-passwords", post(create))
}

/// R54: a new app password of the caller, with step-up. The text is in this answer only.
async fn create(State(state): State<HttpState>, bearer: Bearer, JsonBody(args): JsonBody<NewAppPassword>) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R54").await?;
    let created = state
        .auth
        .blocking(move |auth| {
            auth.require_step_up(&caller)?;
            auth.app_password_create(&caller, args)
        })
        .await?;
    Ok(Json(created).into_response())
}
