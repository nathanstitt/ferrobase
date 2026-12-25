//! The routes of spec 12.2 (plan Task 22): R12 (`POST /password/change`), R13 and R14 (`POST
//! /password/reset/request`, `/password/reset/confirm`), R15 and R16 (`POST /email/verify/request`,
//! `/email/verify/confirm`), R17 and R18 (`POST /email/change/request`, `/email/change/confirm`). R13, R15 and R17
//! count in class M; R14, R16 and R18 count a wrong token in class T by the client address.
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    HttpState,
    guard::{Bearer, ClientInfo, JsonBody, limit_text},
    invite_routes::{TOKEN_BYTES, class_t},
    session_routes::{caller, request_of},
};
use crate::{AuthResult, names, password::MAX_PASSWORD_BYTES, sessions::source_of};

/// The most bytes of an address in a body (its rule is checked after the cut).
const EMAIL_BYTES: usize = 1024;

/// The routes R12 to R18.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/password/change", post(password_change))
        .route("/password/reset/request", post(reset_request))
        .route("/password/reset/confirm", post(reset_confirm))
        .route("/email/verify/request", post(verify_request))
        .route("/email/verify/confirm", post(verify_confirm))
        .route("/email/change/request", post(change_request))
        .route("/email/change/confirm", post(change_confirm))
}

/// A body with only a password.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordBody {
    password: String,
}

/// A body with only an address.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmailBody {
    email: String,
}

/// A body with only a token.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    token: String,
}

/// The body of R14.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetBody {
    token: String,
    password: String,
}

/// An empty body (R15).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyBody {}

fn accepted() -> Response {
    (StatusCode::ACCEPTED, Json(json!({}))).into_response()
}

/// R12: a new password, with step-up; each other session ends.
async fn password_change(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<PasswordBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R12").await?;
    let password = Zeroizing::new(body.password);
    limit_text("password", &password, MAX_PASSWORD_BYTES)?;
    state.auth.password_change_from(&caller, &password, &source_of(&request_of(&client))).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R13: a reset mail. The answer is 202 `{}` for each address, and comes before the lookup (spec 14.1).
async fn reset_request(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<EmailBody>) -> AuthResult<Response> {
    limit_text("email", &body.email, EMAIL_BYTES)?;
    // The task runs after the answer; its end is not awaited.
    drop(state.auth.password_reset_request(&body.email, &request_of(&client)));
    Ok(accepted())
}

/// R14: the new password of a reset token.
async fn reset_confirm(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<ResetBody>) -> AuthResult<Response> {
    let (token, password) = (Zeroizing::new(body.token), Zeroizing::new(body.password));
    limit_text("token", &token, TOKEN_BYTES)?;
    limit_text("password", &password, MAX_PASSWORD_BYTES)?;
    let source = source_of(&request_of(&client));
    class_t(&state, &client, state.auth.password_reset_confirm_from(&token, &password, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R15: a verification mail to the caller's address. Class M counts by the client address and that address.
async fn verify_request(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(EmptyBody {}): JsonBody<EmptyBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R15").await?;
    let user = caller.user.to_string();
    let email = state.auth.blocking(move |auth| Ok(auth.user_view(&user).ok().and_then(|view| view.email))).await?;
    state.auth.mail_limit(client.ip, email.as_deref(), crate::mail::MailKind::Verify)?;
    state.auth.blocking(move |auth| auth.email_verify_request(&caller)).await?;
    Ok(accepted())
}

/// R16: the address of a verification token is verified.
async fn verify_confirm(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<TokenBody>) -> AuthResult<Response> {
    let token = Zeroizing::new(body.token);
    limit_text("token", &token, TOKEN_BYTES)?;
    let source = source_of(&request_of(&client));
    class_t(&state, &client, state.auth.blocking(move |auth| auth.email_verify_confirm_from(&token, &source))).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R17: an email change, with step-up. Class M counts by the client address and the new address. The answer is 202
/// `{}` also when the new address is in use (spec 14.1).
async fn change_request(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<EmailBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R17").await?;
    limit_text("email", &body.email, EMAIL_BYTES)?;
    let step = caller.clone();
    state.auth.blocking(move |auth| auth.require_step_up(&step)).await?;
    let new = names::email(&body.email)?;
    state.auth.mail_limit(client.ip, Some(&new), crate::mail::MailKind::EmailChange)?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| auth.email_change_request_from(&caller, &new, &source)).await?;
    Ok(accepted())
}

/// R18: the new address of an email change token.
async fn change_confirm(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<TokenBody>) -> AuthResult<Response> {
    let token = Zeroizing::new(body.token);
    limit_text("token", &token, TOKEN_BYTES)?;
    let source = source_of(&request_of(&client));
    class_t(&state, &client, state.auth.blocking(move |auth| auth.email_change_confirm_from(&token, &source))).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
