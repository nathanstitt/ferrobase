//! The routes of spec 12.3 for email OTP (plan Task 27): R22 (`POST /otp/request`) and R23 (`POST /otp/verify`). Both
//! answer `not_found` while OTP is off. R22 answers before it reads the user (spec 14.1); R23 counts its failures in
//! class A (inside [`Auth::otp_verify`](crate::service::Auth)).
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
    guard::{ClientInfo, JsonBody, limit_text},
    session_routes::{request_of, session_response},
};
use crate::{AuthError, AuthResult, service::SignedIn};

/// The most bytes of an email in a body (its rule is checked after the cut).
const EMAIL_BYTES: usize = 1024;

/// The most bytes of a code in a body.
const CODE_BYTES: usize = 64;

/// The most bytes of an `otpId` in a body: an id of another length than
/// [`OTP_ID_LENGTH`](crate::otp::OTP_ID_LENGTH) is unknown, and a much longer one is `invalid_request`.
const OTP_ID_BYTES: usize = 64;

/// The routes R22 and R23.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new().route("/otp/request", post(request)).route("/otp/verify", post(verify))
}

fn otp_off() -> AuthError {
    AuthError::new("not_found", 404, "OTP sign-in is off")
}

/// The body of R22.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestBody {
    email: String,
}

/// R22: a code by mail. The answer is 200 `{otpId, expiresAt}` for each address, and comes before the lookup.
async fn request(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<RequestBody>) -> AuthResult<Response> {
    if !state.settings.otp_enabled {
        return Err(otp_off());
    }
    limit_text("email", &body.email, EMAIL_BYTES)?;
    // The task runs after the answer; its end is not awaited.
    let (issued, _done) = state.auth.otp_request(&body.email, &request_of(&client))?;
    Ok(Json(issued).into_response())
}

/// The body of R23.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct VerifyBody {
    otp_id: String,
    code: String,
}

/// R23: the sign-in with a code of R22: a session, or a pending step.
async fn verify(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<VerifyBody>) -> AuthResult<Response> {
    if !state.settings.otp_enabled {
        return Err(otp_off());
    }
    let code = Zeroizing::new(body.code);
    limit_text("otpId", &body.otp_id, OTP_ID_BYTES)?;
    limit_text("code", &code, CODE_BYTES)?;
    match state.auth.otp_verify(&body.otp_id, &code, &request_of(&client)).await? {
        SignedIn::Session(answer) => Ok(session_response(*answer, client.browser, state.settings.session_idle_days)),
        SignedIn::Pending(pending) => Ok(Json(json!({"pending": pending})).into_response()),
    }
}
