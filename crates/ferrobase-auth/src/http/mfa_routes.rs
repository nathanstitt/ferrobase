//! The routes of spec 12.4: R24 (`POST /mfa/verify`), R25 (`POST /mfa/enrol/start`), R26 (`POST /mfa/enrol/confirm`),
//! R27 (`POST /mfa/disable`) and R28 (`POST /mfa/recovery-codes`). R24 takes a pending step `mfa_verify`; R25 and R26
//! take a pending step `mfa_enrol` in the body, or else a bearer (R25 with step-up). Class P counts the wrong codes of
//! one step (spec 14.2).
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
    session_routes::{caller, request_of, session_response_with},
};
use crate::{
    AuthError, AuthResult,
    mfa::{EnrolDone, EnrolWho, PENDING_TOKEN_BYTES, SecondFactor},
};

/// The most bytes of a code in a body: a recovery code with spaces, or six digits.
const CODE_BYTES: usize = 64;

/// The routes R24 to R28.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/mfa/verify", post(verify))
        .route("/mfa/enrol/start", post(enrol_start))
        .route("/mfa/enrol/confirm", post(enrol_confirm))
        .route("/mfa/disable", post(disable))
        .route("/mfa/recovery-codes", post(recovery_codes))
}

/// The body of R24: the step and exactly one of `code` and `recoveryCode`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct VerifyBody {
    pending: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    recovery_code: Option<String>,
}

/// The body of R25.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartBody {
    #[serde(default)]
    pending: Option<String>,
}

/// The body of R26.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmBody {
    #[serde(default)]
    pending: Option<String>,
    code: String,
}

/// An empty body (R27, R28).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyBody {}

/// The length check of a pending token in a body.
fn limit_pending(pending: &str) -> AuthResult<()> {
    limit_text("pending", pending, PENDING_TOKEN_BYTES.max(256))
}

/// R24: the second factor of a pending step `mfa_verify`; the session.
async fn verify(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<VerifyBody>) -> AuthResult<Response> {
    let pending = Zeroizing::new(body.pending);
    limit_pending(&pending)?;
    let (code, recovery) = (body.code.map(Zeroizing::new), body.recovery_code.map(Zeroizing::new));
    let proof = match (&code, &recovery) {
        (Some(code), None) => SecondFactor::Totp(code),
        (None, Some(recovery)) => SecondFactor::Recovery(recovery),
        _ => return Err(AuthError::new("invalid_request", 400, "the body has one of code and recoveryCode")),
    };
    let text = match proof {
        SecondFactor::Totp(text) | SecondFactor::Recovery(text) => text,
    };
    limit_text("code", text, CODE_BYTES)?;
    let answer = state.auth.mfa_verify(&pending, proof, &request_of(&client)).await?;
    Ok(session_response_with(answer, client.browser, state.settings.session_idle_days, None))
}

/// R25: a new secret, for a pending step `mfa_enrol` or for the caller (with step-up).
async fn enrol_start(State(state): State<HttpState>, bearer: Bearer, JsonBody(body): JsonBody<StartBody>) -> AuthResult<Response> {
    let started = match body.pending.map(Zeroizing::new) {
        Some(pending) => {
            limit_pending(&pending)?;
            state.auth.blocking(move |auth| auth.mfa_enrol_start(EnrolWho::Pending(&pending))).await?
        }
        None => {
            let caller = caller(&state, &bearer, "R25").await?;
            state
                .auth
                .blocking(move |auth| {
                    auth.require_step_up(&caller)?;
                    auth.mfa_enrol_start(EnrolWho::Caller(&caller))
                })
                .await?
        }
    };
    Ok(Json(started).into_response())
}

/// R26: the first code of an enrolment. With a pending step: the session and the recovery codes; with a bearer: the
/// recovery codes.
async fn enrol_confirm(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<ConfirmBody>,
) -> AuthResult<Response> {
    let code = Zeroizing::new(body.code);
    limit_text("code", &code, CODE_BYTES)?;
    let pending = body.pending.map(Zeroizing::new);
    let done = match &pending {
        Some(pending) => {
            limit_pending(pending)?;
            state.auth.mfa_enrol_confirm(EnrolWho::Pending(pending), &code, &request_of(&client)).await?
        }
        None => {
            // With a bearer, step-up, as R25: a stolen access token alone cannot enrol (review 25, item 2).
            let caller = caller(&state, &bearer, "R26").await?;
            let step = caller.clone();
            state.auth.blocking(move |auth| auth.require_step_up(&step)).await?;
            state.auth.mfa_enrol_confirm(EnrolWho::Caller(&caller), &code, &request_of(&client)).await?
        }
    };
    match done {
        EnrolDone::Session { session, recovery_codes } => Ok(session_response_with(
            *session,
            client.browser,
            state.settings.session_idle_days,
            Some(("recoveryCodes", json!(recovery_codes))),
        )),
        EnrolDone::Codes(codes) => Ok(Json(json!({"recoveryCodes": codes})).into_response()),
    }
}

/// R27: the caller's enrolment goes, with step-up.
async fn disable(State(state): State<HttpState>, bearer: Bearer, JsonBody(EmptyBody {}): JsonBody<EmptyBody>) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R27").await?;
    state
        .auth
        .blocking(move |auth| {
            auth.require_step_up(&caller)?;
            auth.mfa_disable(&caller)
        })
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R28: a new set of recovery codes, with step-up.
async fn recovery_codes(
    State(state): State<HttpState>,
    bearer: Bearer,
    JsonBody(EmptyBody {}): JsonBody<EmptyBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R28").await?;
    let step = caller.clone();
    state.auth.blocking(move |auth| auth.require_step_up(&step)).await?;
    let codes = state.auth.mfa_new_recovery_codes(&caller).await?;
    Ok(Json(json!({"recoveryCodes": codes})).into_response())
}
