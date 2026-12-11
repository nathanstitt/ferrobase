//! The admin routes of spec 12.7 that manage users: R39 (`GET /admin/users`), R43 (`PATCH /admin/users/{id}`), R44
//! (`DELETE /admin/users/{id}`), R47 (`POST /admin/users/{id}/sign-out`) and R48 (`GET /admin/events`). Each route
//! first requires a manager or a superuser (spec 6); the op then checks the actor on the target
//! ([`allow`](crate::manage::allow)).
use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use serde_json::json;

use super::{
    HttpState,
    guard::{Bearer, ClientInfo, JsonBody, UlidId},
    session_routes::{caller, request_of},
};
use crate::{
    AuthError, AuthResult,
    account::EVENTS_PAGE,
    events::EVENTS,
    manage::{Act, USERS_PAGE, allow},
    ops::{UserPatch, user_delete_from, user_end_sessions_from},
    service::{Actor, Caller},
    sessions::source_of,
};

/// The most bytes of the user id of the filter of R48.
const USER_BYTES: usize = 64;

/// The routes R39, R43, R44, R47 and R48.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/admin/users", get(list_users))
        .route("/admin/users/{id}", patch(change_user).delete(delete_user))
        .route("/admin/users/{id}/sign-out", post(sign_out_user))
        .route("/admin/events", get(events))
}

/// The caller of `route` and its actor, read from the session row. `superuser_only` requires a superuser (R48); else
/// a manager or a superuser passes (spec 6). Another caller is `forbidden`.
async fn admin(state: &HttpState, bearer: &Bearer, route: &str, superuser_only: bool) -> AuthResult<(Caller, Actor)> {
    let caller = caller(state, bearer, route).await?;
    let session = caller.session.clone();
    let actor = state
        .auth
        .blocking(move |auth| auth.actor_of(&session))
        .await?
        .ok_or_else(|| AuthError::new("session_ended", 401, "the session ended"))?;
    match &actor {
        Actor::User { superuser: false, .. } if superuser_only => {
            Err(AuthError::new("forbidden", 403, "only a superuser can call this route"))
        }
        _ => {
            allow(&state.settings, &actor, None, Act::Read)?;
            Ok((caller, actor))
        }
    }
}

fn invalid(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// The parameters of a query: each name of `names` at most one time, and no other name.
fn query_of(query: Option<&str>, names: &[&'static str]) -> AuthResult<HashMap<&'static str, String>> {
    let mut found = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        let name = names.iter().find(|name| **name == key).ok_or_else(|| invalid(format!("the query takes only {}", names.join(", "))))?;
        if found.insert(*name, value.into_owned()).is_some() {
            return Err(invalid(format!("the query has {name} two times")));
        }
    }
    Ok(found)
}

/// A positive whole number of the query, at most `max`.
fn number(value: Option<&String>, name: &str, max: i64) -> AuthResult<Option<i64>> {
    let Some(value) = value else { return Ok(None) };
    let fits = !value.is_empty() && value.len() <= 19 && value.bytes().all(|b| b.is_ascii_digit());
    match fits.then(|| value.parse::<i64>().ok()).flatten().filter(|number| (1..=max).contains(number)) {
        Some(number) => Ok(Some(number)),
        None => Err(invalid(format!("{name} must be a whole number from 1 to {max}"))),
    }
}

/// The page size of a query: 1 to `max`, `max` when absent.
fn limit(value: Option<&String>, max: u32) -> AuthResult<u32> {
    let limit = number(value, "limit", i64::from(max))?;
    Ok(limit.and_then(|limit| u32::try_from(limit).ok()).unwrap_or(max))
}

/// R39: a page of the users, in id order.
async fn list_users(State(state): State<HttpState>, bearer: Bearer, RawQuery(query): RawQuery) -> AuthResult<Response> {
    admin(&state, &bearer, "R39", false).await?;
    let query = query_of(query.as_deref(), &["after", "limit"])?;
    let after = query.get("after").cloned();
    if after.as_deref().is_some_and(|after| !ferrobase_data::is_ulid(after)) {
        return Err(invalid("after must be a user id (a ULID)"));
    }
    let limit = limit(query.get("limit"), USERS_PAGE)?;
    let page = state.auth.blocking(move |auth| auth.admin_users(after, limit)).await?;
    Ok(Json(page).into_response())
}

/// R43: a change of the name, the role, `disabled` or `superuser`. `superuser` needs a superuser and step-up.
async fn change_user(
    State(state): State<HttpState>,
    UlidId(id): UlidId,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(patch): JsonBody<UserPatch>,
) -> AuthResult<Response> {
    let (caller, actor) = admin(&state, &bearer, "R43", false).await?;
    if patch.superuser.is_some() {
        allow(&state.settings, &actor, None, Act::SetSuperuser)?;
        let step = caller.clone();
        state.auth.blocking(move |auth| auth.require_step_up(&step)).await?;
    }
    let source = source_of(&request_of(&client));
    let (user, _) = state.auth.blocking(move |auth| auth.update_user(&actor, &id, &patch, &source)).await?;
    Ok(Json(json!({"user": user})).into_response())
}

/// R44: the delete of a user, with step-up.
async fn delete_user(State(state): State<HttpState>, UlidId(id): UlidId, bearer: Bearer, client: ClientInfo) -> AuthResult<Response> {
    let (caller, actor) = admin(&state, &bearer, "R44", false).await?;
    state.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| user_delete_from(auth, &actor, &id, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R47: the end of each session of a user.
async fn sign_out_user(State(state): State<HttpState>, UlidId(id): UlidId, bearer: Bearer, client: ClientInfo) -> AuthResult<Response> {
    let (_, actor) = admin(&state, &bearer, "R47", false).await?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| user_end_sessions_from(auth, &actor, &id, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R48: a page of the events of each user, newest first, with the filters `user` and `event`.
async fn events(State(state): State<HttpState>, bearer: Bearer, RawQuery(query): RawQuery) -> AuthResult<Response> {
    admin(&state, &bearer, "R48", true).await?;
    let query = query_of(query.as_deref(), &["user", "event", "before", "limit"])?;
    let user = query.get("user").cloned();
    if user.as_deref().is_some_and(|user| user.is_empty() || user.len() > USER_BYTES) {
        return Err(invalid(format!("user must be a user id of 1 to {USER_BYTES} bytes")));
    }
    let event = query.get("event").cloned();
    if event.as_deref().is_some_and(|event| !EVENTS.contains(&event)) {
        return Err(invalid("event must be the name of an event of the audit log"));
    }
    let before = number(query.get("before"), "before", i64::MAX)?;
    let limit = limit(query.get("limit"), EVENTS_PAGE)?;
    let page = state.auth.blocking(move |auth| auth.admin_events(user, event, before, limit)).await?;
    Ok(Json(page).into_response())
}
