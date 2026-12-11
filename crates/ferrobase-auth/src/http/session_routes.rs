//! The routes of spec 12.1 that Task 9 makes: R1 (`GET /config`), R2 (`POST /sign-in`), R3 (`POST /refresh`) and R4
//! (`POST /sign-out`). The refresh token goes in the cookie of spec 7.2 for a browser (a request with an `Origin`), and
//! in the body for a native app or a script.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    HttpState,
    address::limit_key,
    guard::{Bearer, ClientInfo, JsonBody, cookie_needs_origin, limit_text},
};
use crate::{
    AuthError, AuthResult,
    password::MAX_PASSWORD_BYTES,
    service::{Actor, Auth, Request, SessionAnswer, SignedIn},
    throttle::{LimitClass, ThrottleKey},
};

/// The name of the refresh cookie (spec 7.2).
pub const REFRESH_COOKIE: &str = "__Host-fb_refresh";

/// The most bytes of a sign-in name in a body.
const NAME_BYTES: usize = 1024;

/// The most bytes of a refresh token in a body.
const TOKEN_BYTES: usize = 256;

/// The routes R1 to R4.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/config", get(config))
        .route("/sign-in", post(sign_in))
        .route("/refresh", post(refresh))
        .route("/sign-out", post(sign_out))
}

/// The value of the refresh cookie in the request, if any.
fn cookie_token(headers: &HeaderMap) -> Option<Zeroizing<String>> {
    headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok()).find_map(|text| {
        text.split(';').find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name.trim() == REFRESH_COOKIE).then(|| Zeroizing::new(value.trim().to_string()))
        })
    })
}

/// The `Set-Cookie` line of a refresh token: exactly spec 7.2.
fn set_cookie(token: &str, max_age: u64) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!("{REFRESH_COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}")).ok()
}

/// The `Set-Cookie` line that clears the refresh cookie.
fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static("__Host-fb_refresh=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// The answer of a session: the refresh token in the cookie for a browser, in the body for another client.
fn session_response(mut answer: SessionAnswer, browser: bool, idle_days: u32) -> Response {
    if !browser {
        return Json(answer).into_response();
    }
    let token = answer.refresh_token.take().map(Zeroizing::new);
    let mut response = Json(answer).into_response();
    if let Some(cookie) = token.as_deref().and_then(|token| set_cookie(token, u64::from(idle_days) * 24 * 60 * 60)) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

/// R1: the config of a sign-in page.
async fn config(State(state): State<HttpState>) -> AuthResult<Response> {
    let view = state.auth.blocking(Auth::config).await?;
    Ok(Json(view).into_response())
}

/// The body of R2.
#[derive(Deserialize)]
struct SignInBody {
    name: String,
    password: String,
}

/// R2: a sign-in with a name and a password.
async fn sign_in(State(state): State<HttpState>, client: ClientInfo, JsonBody(body): JsonBody<SignInBody>) -> AuthResult<Response> {
    let password = Zeroizing::new(body.password);
    limit_text("name", &body.name, NAME_BYTES)?;
    limit_text("password", &password, MAX_PASSWORD_BYTES)?;
    let request = Request { ip: client.ip, user_agent: &client.user_agent, browser: client.browser };
    match state.auth.sign_in_password(&body.name, &password, &request).await? {
        SignedIn::Session(answer) => Ok(session_response(answer, client.browser, state.settings.session_idle_days)),
        SignedIn::Pending(pending) => Ok(Json(json!({"pending": pending})).into_response()),
    }
}

/// The body of R3 and R4.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct TokenBody {
    #[serde(default)]
    refresh_token: Option<String>,
}

impl TokenBody {
    fn token(self) -> Option<Zeroizing<String>> {
        self.refresh_token.map(Zeroizing::new)
    }
}

/// R3: a new access token. The cookie wins over a token in the body.
async fn refresh(State(state): State<HttpState>, headers: HeaderMap, client: ClientInfo, JsonBody(body): JsonBody<TokenBody>) -> Response {
    let from_cookie = cookie_token(&headers);
    let cookie = from_cookie.is_some();
    match refresh_answer(&state, &headers, &client, from_cookie.or_else(|| body.token())).await {
        Ok(response) => response,
        Err(error) => {
            let clear = cookie && error.code == "invalid_refresh";
            let mut response = error.into_response();
            if clear {
                response.headers_mut().insert(header::SET_COOKIE, clear_cookie());
            }
            response
        }
    }
}

async fn refresh_answer(
    state: &HttpState,
    headers: &HeaderMap,
    client: &ClientInfo,
    token: Option<Zeroizing<String>>,
) -> AuthResult<Response> {
    cookie_needs_origin(headers, REFRESH_COOKIE)?;
    if let Some(token) = &token {
        limit_text("refreshToken", token, TOKEN_BYTES)?;
    }
    let address = ThrottleKey::Address(limit_key(client.ip));
    state.throttle.check(LimitClass::T, &address)?;
    let Some(token) = token else {
        state.throttle.fail(LimitClass::T, &address);
        return Err(AuthError::new("invalid_refresh", 401, "the request has no refresh token"));
    };
    let (ip, user_agent, browser) = (client.ip, client.user_agent.clone(), client.browser);
    let result = state.auth.blocking(move |auth| auth.refresh(&token, &Request { ip, user_agent: &user_agent, browser })).await;
    match result {
        Ok(answer) => Ok(session_response(answer, browser, state.settings.session_idle_days)),
        Err(error) => {
            if error.code == "invalid_refresh" {
                state.throttle.fail(LimitClass::T, &address);
            }
            Err(error)
        }
    }
}

/// R4: sign-out with a bearer, the cookie, or a refresh token in the body. An unknown refresh token also gets 204. A
/// browser's cookie is cleared.
async fn sign_out(
    State(state): State<HttpState>,
    headers: HeaderMap,
    Bearer(bearer): Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<TokenBody>,
) -> AuthResult<Response> {
    cookie_needs_origin(&headers, REFRESH_COOKIE)?;
    // Each credential of the request ends its session (review 9, item 6): the bearer, the cookie and the body token.
    let tokens: Vec<Zeroizing<String>> = cookie_token(&headers).into_iter().chain(body.token()).collect();
    for token in &tokens {
        limit_text("refreshToken", token, TOKEN_BYTES)?;
    }
    let mut ended = false;
    for token in tokens {
        ended |= state.auth.blocking(move |auth| auth.sign_out_refresh(&token, &Actor::System)).await?;
    }
    if let Some(bearer) = bearer {
        match state.auth.bearer(Some(bearer.expose())) {
            Ok(caller) => {
                let actor = Actor::User { id: caller.user.clone(), session: caller.session.clone(), superuser: false, role: String::new() };
                state.auth.blocking(move |auth| auth.sign_out_session(&caller.session, &actor)).await?;
            }
            // A bearer that does not verify gives its error, unless another credential ended a session: a client must
            // not think that it signed out while its session goes on.
            Err(error) if !ended => return Err(error),
            Err(_) => {}
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    if client.browser {
        response.headers_mut().insert(header::SET_COOKIE, clear_cookie());
    }
    Ok(response)
}
