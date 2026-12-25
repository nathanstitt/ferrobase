//! The routes of spec 12.6: R34 (`POST /oauth/start`), R35 (`GET /oauth/go`), R36 (`GET /oauth/callback`), R37
//! (`POST /oauth/exchange`) and R38 (`DELETE /identities/{id}`). R35 and R36 are browser navigations: R35 answers a
//! failure as plain text, and R36 answers each failure as a redirect to the app with `#error=`.
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    HttpState,
    address::limit_key,
    guard::{Bearer, ClientInfo, IdentityIdPath, JsonBody, limit_text},
    invite_routes::class_t,
    session_routes::{caller, request_of, session_response},
};
use crate::{
    AuthError, AuthResult,
    mfa::SecondFactor,
    oidc::flow::{CallbackQuery, Exchanged, FLOW_COOKIE, FlowPurpose, OauthStart},
    service::SignedIn,
    sessions::source_of,
    throttle::{LimitClass, ThrottleKey},
};

/// The most bytes of a one-time code, a client verifier and a second-factor code in a body (each is checked again).
const CODE_BYTES: usize = 256;

/// The most bytes of a shown name in a body.
const NAME_BYTES: usize = 1024;

/// The routes R34 to R38.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/oauth/start", post(start))
        .route("/oauth/go", get(go))
        .route("/oauth/callback", get(callback))
        .route("/oauth/exchange", post(exchange))
        .route("/identities/{id}", delete(unlink))
}

/// R34: a new flow, the URL of R35, and `returnTo`, the return URL of the flow with no fragment (review 36, item 1).
/// `link` needs step-up; `reauth` a bearer.
async fn start(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<OauthStart>,
) -> AuthResult<Response> {
    let (state_ref, bearer_ref) = (&state, &bearer);
    class_t(&state, &client, async move {
        let caller = match body.purpose {
            FlowPurpose::Link | FlowPurpose::Reauth => Some(caller(state_ref, bearer_ref, "R34").await?),
            FlowPurpose::SignIn | FlowPurpose::Invite => None,
        };
        if let (FlowPurpose::Link, Some(caller)) = (body.purpose, caller.clone()) {
            state_ref.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
        }
        let native = body.native;
        let url = state_ref.auth.blocking(move |auth| auth.oauth_start(caller.as_ref(), body)).await?;
        // R34 refuses a flow with no template (`not_configured`), so a started flow always has its return URL.
        let return_to = state_ref.auth.oauth_return_to(native);
        Ok(Json(json!({"url": url, "returnTo": return_to})).into_response())
    })
    .await
}

/// The answer of a failure of R35: 400 as plain text, with no value of the request.
fn go_refused() -> Response {
    let text = "This sign-in link is not valid, or it was used. Start the sign-in again in the app.\n";
    (StatusCode::BAD_REQUEST, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response()
}

/// The one value of `name` in `query`; `None` when it is absent or given two times.
fn one_value(query: Option<&str>, name: &str) -> Option<String> {
    let mut values =
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()).filter(|(key, _)| key == name).map(|(_, value)| value);
    let value = values.next()?.into_owned();
    values.next().is_none().then_some(value)
}

/// A redirect to `location`, with each `Set-Cookie` line of `cookies`.
fn redirect(location: &str, cookies: &[String]) -> Response {
    let Ok(location) = HeaderValue::from_str(location) else {
        return AuthError::storage("a redirect URL is not a header value").into_response();
    };
    let mut response = (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
    for cookie in cookies {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// R35: the flow cookie, and a redirect to the provider. A flow passes one time.
async fn go(State(state): State<HttpState>, client: ClientInfo, RawQuery(query): RawQuery) -> Response {
    let address = ThrottleKey::Address(limit_key(client.ip));
    if let Err(error) = state.throttle.check(LimitClass::T, &address) {
        return error.into_response();
    }
    let Some(flow) = one_value(query.as_deref(), "flow") else {
        state.throttle.fail(LimitClass::T, &address);
        return go_refused();
    };
    match state.auth.oauth_go(&flow).await {
        Ok((url, cookie)) => redirect(&url, &[cookie]),
        Err(error) => {
            if error.code == "invalid_request" {
                state.throttle.fail(LimitClass::T, &address);
            }
            go_refused()
        }
    }
}

/// The value of the flow cookie in the request, if any.
fn flow_cookie(headers: &HeaderMap) -> Option<Zeroizing<String>> {
    headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok()).find_map(|text| {
        text.split(';').find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name.trim() == FLOW_COOKIE).then(|| Zeroizing::new(value.trim().to_string()))
        })
    })
}

/// R36: the redirect of the provider; a redirect to the app with `#code=` or `#error=`. The flow cookie is cleared.
async fn callback(State(state): State<HttpState>, headers: HeaderMap, client: ClientInfo, RawQuery(query): RawQuery) -> Response {
    let address = ThrottleKey::Address(limit_key(client.ip));
    if let Err(error) = state.throttle.check(LimitClass::T, &address) {
        return error.into_response();
    }
    let parsed = CallbackQuery::parse(query.as_deref());
    let cookie = flow_cookie(&headers);
    match state.auth.oauth_callback(&parsed, cookie.as_deref().map(String::as_str)).await {
        Ok(location) => {
            if location.contains("#error=invalid_token") {
                state.throttle.fail(LimitClass::T, &address);
            }
            let clear = format!("{FLOW_COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0");
            redirect(&location, &[clear])
        }
        Err(error) => error.into_response(),
    }
}

/// The body of R37: the code, the client verifier, the name of an invite accept, and the second factor of a `reauth`
/// for a user with TOTP.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ExchangeBody {
    code: String,
    client_verifier: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    totp: Option<String>,
    #[serde(default)]
    recovery_code: Option<String>,
}

/// R37: the end of a flow.
async fn exchange(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<ExchangeBody>,
) -> AuthResult<Response> {
    let (code, verifier) = (Zeroizing::new(body.code), Zeroizing::new(body.client_verifier));
    let (totp, recovery) = (body.totp.map(Zeroizing::new), body.recovery_code.map(Zeroizing::new));
    limit_text("code", &code, CODE_BYTES)?;
    limit_text("clientVerifier", &verifier, CODE_BYTES)?;
    if let Some(name) = &body.name {
        limit_text("name", name, NAME_BYTES)?;
    }
    let second = match (&totp, &recovery) {
        (None, None) => None,
        (Some(code), None) => {
            limit_text("totp", code, CODE_BYTES)?;
            Some(SecondFactor::Totp(code))
        }
        (None, Some(code)) => {
            limit_text("recoveryCode", code, CODE_BYTES)?;
            Some(SecondFactor::Recovery(code))
        }
        (Some(_), Some(_)) => return Err(AuthError::new("invalid_request", 400, "the body has at most one of totp and recoveryCode")),
    };
    let caller = match &bearer.0 {
        Some(_) => Some(caller(&state, &bearer, "R37").await?),
        None => None,
    };
    let request = request_of(&client);
    let work = state.auth.oauth_exchange(caller.as_ref(), &code, &verifier, body.name.as_deref(), second, &request);
    match class_t(&state, &client, work).await? {
        Exchanged::SignedIn(SignedIn::Session(answer)) => Ok(session_response(*answer, client.browser, state.settings.session_idle_days)),
        Exchanged::SignedIn(SignedIn::Pending(pending)) => Ok(Json(json!({"pending": pending})).into_response()),
        Exchanged::Linked(identity) => Ok(Json(json!({"identity": identity})).into_response()),
        Exchanged::Proved(proof) => Ok(Json(proof).into_response()),
    }
}

/// R38: the removal of one of the caller's links, with step-up.
async fn unlink(
    State(state): State<HttpState>,
    IdentityIdPath(id): IdentityIdPath,
    bearer: Bearer,
    client: ClientInfo,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R38").await?;
    let checked = caller.clone();
    state.auth.blocking(move |auth| auth.require_step_up(&checked)).await?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| auth.identity_unlink_from(&caller, &id, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
