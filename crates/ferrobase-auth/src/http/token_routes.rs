//! The API token routes of spec 12.5 (plan Task 28): R29 (`GET /tokens`), R30 (`POST /tokens`, with step-up), R31
//! (`DELETE /tokens/{id}`) and R32 (`POST /tokens/revoke-all`). An API token calls none of them (spec 22: a token
//! cannot make a token). R55 (`GET /tokens/current`) and R56 (`DELETE /tokens/current`) are for an API token only: it
//! describes and revokes itself, with any scope (remote-cli plan, rulings 15-17).
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, State},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde_json::json;

use super::{
    HttpState,
    guard::{Bearer, JsonBody},
    session_routes::caller,
};
use crate::{
    AuthError, AuthResult,
    api_tokens::{NewApiToken, WhichToken, is_token_id},
    service::{Actor, Caller},
};

/// The routes R29 to R32.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/tokens", get(list).post(create))
        .route("/tokens/revoke-all", post(revoke_all))
        .route("/tokens/current", get(current).delete(revoke_current))
        .route("/tokens/{id}", delete(revoke))
}

/// The caller of R55 or R56: an API token only. A session is `not_allowed` (remote-cli ruling 15).
async fn token_caller(state: &HttpState, bearer: &Bearer, route: &str) -> AuthResult<Caller> {
    let caller = caller(state, bearer, route).await?;
    if caller.scopes.is_none() {
        return Err(AuthError::new("not_allowed", 403, "this route describes an API token"));
    }
    Ok(caller)
}

/// R55: the API token of the request and its user, with no secret.
async fn current(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    let caller = token_caller(&state, &bearer, "R55").await?;
    let current = state.auth.blocking(move |auth| auth.api_token_current(&caller)).await?;
    Ok(Json(current).into_response())
}

/// R56: the revoke of the API token of the request. It names no id, so a token revokes only itself.
async fn revoke_current(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    let caller = token_caller(&state, &bearer, "R56").await?;
    state.auth.blocking(move |auth| auth.api_token_revoke_current(&caller)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A token id of the path (`/tokens/{id}`): 12 characters of `[a-z0-9]`. Another text is `invalid_request`.
struct TokenIdPath(String);

impl<S: Send + Sync> FromRequestParts<S> for TokenIdPath {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let refused = || AuthError::new("invalid_request", 400, "the id of the path is not an API token id");
        let Path(id) = Path::<String>::from_request_parts(parts, state).await.map_err(|_| refused())?;
        if is_token_id(&id) { Ok(TokenIdPath(id)) } else { Err(refused()) }
    }
}

/// The actor of `caller`, read from its session row.
async fn actor(state: &HttpState, caller: &Caller) -> AuthResult<Actor> {
    let session = caller.session.clone();
    state.auth.blocking(move |auth| auth.actor_of(&session)).await?.ok_or_else(|| AuthError::new("session_ended", 401, "the session ended"))
}

/// R29: the caller's live tokens, with no secret.
async fn list(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R29").await?;
    let tokens = state.auth.blocking(move |auth| auth.api_tokens(&caller.user)).await?;
    Ok(Json(json!({"tokens": tokens})).into_response())
}

/// R30: a new token of the caller, with step-up. The text is in this answer only.
async fn create(State(state): State<HttpState>, bearer: Bearer, JsonBody(args): JsonBody<NewApiToken>) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R30").await?;
    let created = state
        .auth
        .blocking(move |auth| {
            auth.require_step_up(&caller)?;
            auth.api_token_create(&caller, args)
        })
        .await?;
    Ok(Json(created).into_response())
}

/// R31: the revoke of one token of the caller. An unknown token, one of another user, or one revoked already is
/// `not_found`.
async fn revoke(State(state): State<HttpState>, TokenIdPath(id): TokenIdPath, bearer: Bearer) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R31").await?;
    let actor = actor(&state, &caller).await?;
    let revoked = state.auth.blocking(move |auth| auth.api_token_revoke(&caller.user, WhichToken::One(&id), &actor)).await?;
    if revoked == 0 {
        return Err(AuthError::new("not_found", 404, "the caller has no such API token"));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R32: the revoke of each token of the caller. It takes no body.
async fn revoke_all(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R32").await?;
    let actor = actor(&state, &caller).await?;
    state.auth.blocking(move |auth| auth.api_token_revoke(&caller.user, WhichToken::All, &actor)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
