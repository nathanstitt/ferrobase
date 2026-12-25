//! The routes of spec 12.3 for invites and setup: R19 (`POST /invite/inspect`), R20 (`POST /invite/accept`) and R21
//! (`POST /setup`). R19 and R20 count a wrong token in class T by the client address; R21 counts it in class S, also by
//! the client address (inside [`Auth::setup`](crate::service::Auth)).
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    HttpState,
    address::limit_key,
    guard::{ClientInfo, JsonBody, limit_text},
    session_routes::{request_of, session_response},
};
use crate::{
    AuthResult,
    password::MAX_PASSWORD_BYTES,
    service::SignedIn,
    setup::SetupArgs,
    throttle::{LimitClass, ThrottleKey},
};

/// The most bytes of a token in a body.
pub(super) const TOKEN_BYTES: usize = 256;

/// The most bytes of a shown name in a body (its rule is checked after the cut).
const NAME_BYTES: usize = 1024;

/// The routes R19, R20 and R21.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new().route("/invite/inspect", post(inspect)).route("/invite/accept", post(accept)).route("/setup", post(setup))
}

/// The body of R19.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    token: String,
}

/// Runs `work` behind class T: a refused address gets 429 first, and an `invalid_token` counts as a failure.
pub(super) async fn class_t<T>(state: &HttpState, client: &ClientInfo, work: impl Future<Output = AuthResult<T>>) -> AuthResult<T> {
    let address = ThrottleKey::Address(limit_key(client.ip));
    state.throttle.check(LimitClass::T, &address)?;
    let result = work.await;
    if matches!(&result, Err(error) if error.code == "invalid_token") {
        state.throttle.fail(LimitClass::T, &address);
    }
    result
}

/// R19: what the accept page of an invite shows.
async fn inspect(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<TokenBody>) -> AuthResult<Response> {
    let token = Zeroizing::new(body.token);
    limit_text("token", &token, TOKEN_BYTES)?;
    let view = class_t(&state, &client, state.auth.blocking(move |auth| auth.invite_inspect(&token))).await?;
    Ok(Json(view).into_response())
}

/// The body of R20.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptBody {
    token: String,
    name: String,
    password: String,
}

/// R20: the accept of an invite: the name, the password, and a session.
async fn accept(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<AcceptBody>) -> AuthResult<Response> {
    let (token, password) = (Zeroizing::new(body.token), Zeroizing::new(body.password));
    limit_text("token", &token, TOKEN_BYTES)?;
    limit_text("name", &body.name, NAME_BYTES)?;
    limit_text("password", &password, MAX_PASSWORD_BYTES)?;
    let request = request_of(&client);
    match class_t(&state, &client, state.auth.invite_accept(&token, &body.name, &password, &request)).await? {
        SignedIn::Session(answer) => Ok(session_response(*answer, client.browser, state.settings.session_idle_days)),
        SignedIn::Pending(pending) => Ok(Json(json!({"pending": pending})).into_response()),
    }
}

/// The body of R21: the token and the fields of [`SetupArgs`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupBody {
    token: String,
    id: String,
    email: String,
    name: String,
    password: String,
    #[serde(default)]
    username: Option<String>,
}

/// R21: the first superuser, signed in, or its pending step.
async fn setup(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<SetupBody>) -> AuthResult<Response> {
    let token = Zeroizing::new(body.token);
    limit_text("token", &token, TOKEN_BYTES)?;
    limit_text("name", &body.name, NAME_BYTES)?;
    let args = SetupArgs { id: body.id, email: body.email, name: body.name, password: body.password, username: body.username };
    limit_text("password", &args.password, MAX_PASSWORD_BYTES)?;
    match state.auth.setup(&token, args, &request_of(&client)).await? {
        SignedIn::Session(answer) => Ok(session_response(*answer, client.browser, state.settings.session_idle_days)),
        SignedIn::Pending(pending) => Ok(Json(json!({"pending": pending})).into_response()),
    }
}
