//! The routes of spec 12.1: R1 (`GET /config`), R2 (`POST /sign-in`), R3 (`POST /refresh`), R4 (`POST /sign-out`),
//! R5 (`POST /sign-out-all`), R6 and R7 (`GET` and `PATCH /me`), R8 (`POST /reauth`), R9 (`GET /sessions`), R10
//! (`DELETE /sessions/{id}`) and R11 (`GET /events`), and R57 (`DELETE /me`, the self-delete). The refresh token goes in the cookie of spec 7.2 for a browser (a
//! request with an `Origin`), and in the body for a native app or a script.
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use ferrobase_sync::auth::SessionKind;
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    HttpState,
    address::limit_key,
    admin_routes::{DeleteBody, dry_run_of, query_of},
    guard::{Bearer, ClientInfo, JsonBody, MaybeJsonBody, SessionIdPath, cookie_needs_origin, limit_text},
};
use crate::{
    AuthError, AuthResult,
    account::EVENTS_PAGE,
    mfa::SecondFactor,
    ops::{DeleteRequest, account_delete},
    password::MAX_PASSWORD_BYTES,
    service::{Actor, Auth, Caller, Request, SessionAnswer, SignedIn},
    sessions::{Channel, RefreshRefused},
    stepup::{FirstFactor, ReauthProof},
    throttle::{LimitClass, ThrottleKey},
};

/// The name of the refresh cookie (spec 7.2).
pub const REFRESH_COOKIE: &str = "__Host-fb_refresh";

/// The most bytes of a sign-in name in a body.
const NAME_BYTES: usize = 1024;

/// The most bytes of a refresh token in a body.
const TOKEN_BYTES: usize = 256;

/// The routes R1 to R11.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/config", get(config))
        .route("/sign-in", post(sign_in))
        .route("/refresh", post(refresh))
        .route("/sign-out", post(sign_out))
        .route("/sign-out-all", post(sign_out_all))
        .route("/me", get(me).patch(rename).delete(delete_account))
        .route("/reauth", post(reauth))
        .route("/sessions", get(sessions))
        .route("/sessions/{id}", delete(end_session))
        .route("/events", get(events))
}

/// The caller of the bearer route `route` (its id in [`ROUTES`](super::ROUTES)). An impersonation session or a package
/// session may call only the routes whose column `limited` allows its kind (review 10, item 6; decision D5): else
/// `not_allowed`. The guard checks the same column first; this is the second check.
pub(super) async fn caller(state: &HttpState, bearer: &Bearer, route: &str) -> AuthResult<Caller> {
    let caller = state.auth.bearer(bearer.0.as_ref().map(super::guard::BearerToken::expose)).await?;
    if !super::LimitedKinds::of(route).allows(caller.kind) {
        return Err(super::guard::kind_not_allowed(caller.kind));
    }
    match caller.scopes {
        Some(scopes) => super::api_token_allows(route, scopes)?,
        None if super::api_token_only(route) => {
            return Err(AuthError::new("not_allowed", 403, "this route describes an API token"));
        }
        None => {}
    }
    let user = caller.user.clone();
    state.auth.blocking(move |auth| auth.refuse_disabled(&user)).await?;
    Ok(caller)
}

/// The request of a route, as the service takes it.
pub(super) fn request_of(client: &ClientInfo) -> Request<'_> {
    Request { ip: client.ip, user_agent: &client.user_agent, browser: client.browser }
}

/// The body of R5.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignOutAllBody {
    #[serde(default)]
    api_tokens: Option<bool>,
}

/// R5: sign-out everywhere.
async fn sign_out_all(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<SignOutAllBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R5").await?;
    let api_tokens = body.api_tokens.unwrap_or(false);
    state.auth.blocking(move |auth| auth.sign_out_all(&caller, api_tokens, &request_of(&client))).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R6: the own profile.
async fn me(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R6").await?;
    let view = state.auth.blocking(move |auth| auth.me(&caller)).await?;
    Ok(Json(view).into_response())
}

/// The body of R7.
#[derive(Deserialize)]
struct RenameBody {
    name: String,
}

/// R7: a new shown name.
async fn rename(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<RenameBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R7").await?;
    let user = state.auth.blocking(move |auth| auth.rename(&caller, &body.name, &request_of(&client))).await?;
    Ok(Json(json!({"user": user})).into_response())
}

/// R57: the self-delete (plan offboard, ruling C6), with step-up. Keep mode only: the query takes `dryRun` and no
/// `transferTo`; the body takes `options`. The answer is the counts of the delete.
async fn delete_account(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    RawQuery(query): RawQuery,
    MaybeJsonBody(body): MaybeJsonBody<DeleteBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R57").await?;
    let query = query_of(query.as_deref(), &["dryRun"])?;
    let request =
        DeleteRequest { transfer_to: None, options: body.unwrap_or_default().options()?, dry_run: dry_run_of(query.get("dryRun"))? };
    let source = crate::sessions::source_of(&request_of(&client));
    let answer = state.auth.blocking(move |auth| account_delete(auth, &caller, &request, &source)).await?;
    Ok(Json(answer).into_response())
}

/// The most bytes of a second-factor code in a body: a recovery code with spaces, or six digits.
const CODE_BYTES: usize = 64;

/// The body of R8: the password, or `otpId` and `code` (spec 19.3); and at most one of `totp` and `recoveryCode`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReauthBody {
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    otp_id: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    totp: Option<String>,
    #[serde(default)]
    recovery_code: Option<String>,
}

/// R8: a new proof of the user; for a user with TOTP, with the second factor (spec 19.3).
async fn reauth(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(body): JsonBody<ReauthBody>,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R8").await?;
    let (password, otp_code) = (body.password.map(Zeroizing::new), body.code.map(Zeroizing::new));
    let first = match (&password, &body.otp_id, &otp_code) {
        (Some(password), None, None) => {
            limit_text("password", password, MAX_PASSWORD_BYTES)?;
            FirstFactor::Password(password)
        }
        (None, Some(otp_id), Some(code)) => {
            limit_text("otpId", otp_id, CODE_BYTES)?;
            limit_text("code", code, CODE_BYTES)?;
            FirstFactor::Otp { otp_id, code }
        }
        _ => return Err(AuthError::new("invalid_request", 400, "the body has the password, or otpId and code")),
    };
    let (totp, recovery) = (body.totp.map(Zeroizing::new), body.recovery_code.map(Zeroizing::new));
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
    let proof = ReauthProof { first, second };
    let proved = state.auth.reauth(&caller, proof, &request_of(&client)).await?;
    Ok(Json(proved).into_response())
}

/// R9: the own live sessions.
async fn sessions(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R9").await?;
    let sessions = state.auth.blocking(move |auth| auth.sessions_of(&caller)).await?;
    Ok(Json(json!({"sessions": sessions})).into_response())
}

/// R10: the end of one own session.
async fn end_session(
    State(state): State<HttpState>,
    SessionIdPath(id): SessionIdPath,
    bearer: Bearer,
    client: ClientInfo,
) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R10").await?;
    state.auth.blocking(move |auth| auth.end_own_session(&caller, &id, &request_of(&client))).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The query of R11: `before` (an event id) and `limit` (1 to 100). Another parameter, a value that is not a
/// positive whole number, or a parameter given two times is `invalid_request`.
fn events_query(query: Option<&str>) -> AuthResult<(Option<i64>, u32)> {
    let invalid = |what: &str| AuthError::new("invalid_request", 400, format!("the query of /events {what}"));
    let (mut before, mut limit) = (None, None);
    for pair in query.unwrap_or("").split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let number = (!value.is_empty() && value.len() <= 19 && value.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.parse::<i64>().ok())
            .flatten()
            .filter(|number| *number > 0);
        match key {
            "before" if before.is_none() => before = Some(number.ok_or_else(|| invalid("has a before that is not an event id"))?),
            "limit" if limit.is_none() => {
                let number = number.and_then(|number| u32::try_from(number).ok()).filter(|number| *number <= EVENTS_PAGE);
                limit = Some(number.ok_or_else(|| invalid(&format!("has a limit that is not 1 to {EVENTS_PAGE}")))?);
            }
            _ => return Err(invalid("takes only before and limit, each one time")),
        }
    }
    Ok((before, limit.unwrap_or(EVENTS_PAGE)))
}

/// R11: a page of the own events.
async fn events(State(state): State<HttpState>, bearer: Bearer, RawQuery(query): RawQuery) -> AuthResult<Response> {
    let caller = caller(&state, &bearer, "R11").await?;
    let (before, limit) = events_query(query.as_deref())?;
    let page = state.auth.blocking(move |auth| auth.own_events(&caller, before, limit)).await?;
    Ok(Json(page).into_response())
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

/// The `Set-Cookie` line of the refresh token `token`, exactly spec 7.2, that lives `idle_days` days
/// (`auth.sessionIdleDays`). `None` for a token that is not a header value.
#[must_use]
pub fn refresh_cookie(token: &str, idle_days: u32) -> Option<HeaderValue> {
    let max_age = u64::from(idle_days) * 24 * 60 * 60;
    HeaderValue::from_str(&format!("{REFRESH_COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}")).ok()
}

/// The `Set-Cookie` line that clears the refresh cookie.
fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static("__Host-fb_refresh=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// The answer of a session: the refresh token in the cookie for a browser, in the body for another client.
pub(super) fn session_response(answer: SessionAnswer, browser: bool, idle_days: u32) -> Response {
    session_response_with(answer, browser, idle_days, None)
}

/// The answer of a session to a browser, as a sign-in gives it (`session_response` for a browser): the refresh token in
/// the cookie of spec 7.2, with the idle time of the sessions of `auth`, and not in the body.
///
/// Only the route `/_test/session` of `ferrobase test-server` may call it (plan test-e2e, owner answer 3): it gives a test
/// browser the session of a user with no password. The routes of `/api/auth` use `session_response`, which stays private.
#[must_use]
pub fn browser_session_response(auth: &Auth, answer: SessionAnswer) -> Response {
    session_response(answer, true, auth.settings().session_idle_days)
}

/// [`session_response`] with one more field of the body (R26: `recoveryCodes`).
pub(super) fn session_response_with(
    mut answer: SessionAnswer,
    browser: bool,
    idle_days: u32,
    extra: Option<(&'static str, serde_json::Value)>,
) -> Response {
    let token = if browser { answer.refresh_token.take().map(Zeroizing::new) } else { None };
    let mut body = match serde_json::to_value(&answer) {
        Ok(body) => body,
        Err(error) => return AuthError::storage(format!("a session answer does not serialize: {error}")).into_response(),
    };
    if let (Some((name, value)), Some(object)) = (extra, body.as_object_mut()) {
        object.insert(name.to_string(), value);
    }
    let mut response = Json(body).into_response();
    if let Some(cookie) = token.as_deref().and_then(|token| refresh_cookie(token, idle_days)) {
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
        SignedIn::Session(answer) => Ok(session_response(*answer, client.browser, state.settings.session_idle_days)),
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

/// R3: a new access token. The cookie wins over a token in the body. An `invalid_refresh` on the cookie channel clears
/// the cookie, except for a cookie that names an ended session (G114 R18); `refresh_superseded` never clears it.
async fn refresh(State(state): State<HttpState>, headers: HeaderMap, client: ClientInfo, JsonBody(body): JsonBody<TokenBody>) -> Response {
    let from_cookie = cookie_token(&headers);
    let cookie = from_cookie.is_some();
    let channel = if cookie { Channel::Cookie } else { Channel::Body };
    match refresh_answer(&state, &headers, &client, from_cookie.or_else(|| body.token()), channel).await {
        Ok(response) => response,
        Err(refused) => {
            let clear = cookie && refused.error.code == "invalid_refresh" && !refused.keep_cookie;
            let mut response = refused.error.into_response();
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
    channel: Channel,
) -> Result<Response, RefreshRefused> {
    cookie_needs_origin(headers, REFRESH_COOKIE)?;
    if let Some(token) = &token {
        limit_text("refreshToken", token, TOKEN_BYTES)?;
    }
    let address = ThrottleKey::Address(limit_key(client.ip));
    state.throttle.check(LimitClass::T, &address)?;
    let Some(token) = token else {
        state.throttle.fail(LimitClass::T, &address);
        return Err(AuthError::new("invalid_refresh", 401, "the request has no refresh token").into());
    };
    let (ip, user_agent, browser) = (client.ip, client.user_agent.clone(), client.browser);
    let result =
        state.auth.blocking(move |auth| Ok(auth.refresh(&token, channel, &Request { ip, user_agent: &user_agent, browser }))).await?;
    match result {
        Ok(answer) => Ok(session_response(answer, browser, state.settings.session_idle_days)),
        Err(refused) => {
            if refused.counts {
                state.throttle.fail(LimitClass::T, &address);
            }
            Err(refused)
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
    // The bearer first: R4 with an impersonation bearer ends only the impersonation session (review 31, item 1). A
    // browser also sends the superuser's own refresh cookie with it; that cookie is not read and not cleared.
    let verified = match &bearer {
        Some(bearer) => Some(state.auth.bearer(Some(bearer.expose())).await),
        None => None,
    };
    if let Some(Ok(caller)) = &verified
        && caller.kind == SessionKind::Impersonation
    {
        let (caller, client) = (caller.clone(), client.clone());
        state
            .auth
            .blocking(move |auth| {
                let actor = auth.actor_of(&caller.session)?.unwrap_or(Actor::System);
                auth.sign_out_session(&caller.session, &actor, &request_of(&client))
            })
            .await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    // Each credential of the request ends its session (review 9, item 6): the bearer, the cookie and the body token.
    let tokens: Vec<Zeroizing<String>> = cookie_token(&headers).into_iter().chain(body.token()).collect();
    for token in &tokens {
        limit_text("refreshToken", token, TOKEN_BYTES)?;
    }
    let mut ended = false;
    let address = ThrottleKey::Address(limit_key(client.ip));
    for token in tokens {
        let client = client.clone();
        let matched = state.auth.blocking(move |auth| auth.sign_out_refresh(&token, &request_of(&client))).await?;
        ended |= matched;
        // A token that ends nothing costs one more count of the limit of each route: a guess is not free.
        if !ended {
            state.throttle.fail(LimitClass::G, &address);
        }
    }
    if let Some(verified) = verified {
        match verified {
            // An API token has no session to end (spec 22): the guard refuses it first; this is the second check.
            Ok(caller) if caller.kind == SessionKind::ApiToken => {
                return Err(AuthError::new("not_allowed", 403, "an API token cannot call this route"));
            }
            Ok(caller) => {
                let client = client.clone();
                state
                    .auth
                    .blocking(move |auth| {
                        // The actor is read from the session row: the user's superuser flag and role (decision P5).
                        let actor = auth.actor_of(&caller.session)?.unwrap_or(Actor::System);
                        auth.sign_out_session(&caller.session, &actor, &request_of(&client))
                    })
                    .await?;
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
