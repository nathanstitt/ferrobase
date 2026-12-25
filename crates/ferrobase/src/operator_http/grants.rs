//! `GET operator/me` and the step-up grant routes (plan G16 PR 2, rulings 8 and 21).
use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use ferrobase_auth::operator::OperatorGroup;
use ferrobase_auth::operator_grants::NewGrant;
use ferrobase_auth::{Actor, AuthError};
use ferrobase_sync::auth::SessionKind;
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use super::{Logged, OperatorCaller, auth_refusal, grant_header, refusal_of, stopped};
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, Refusal, json_answer, read_body, run_held};
use crate::routes_http::refuse;

/// The most bytes of a grant id in a path. An id has 12 characters; a longer one names no grant.
const GRANT_ID_BYTES: usize = 64;

/// `GET operator/me`: the user, the groups, the end of the step-up proof, and the scope of the grant header of a token.
/// A grant header on a session is not read: the session proof rules.
pub(crate) async fn me(checked: OperatorCaller, headers: &axum::http::HeaderMap, request_id: &str) -> Result<Response, Refusal> {
    let grant = grant_header(headers)?;
    let OperatorCaller { auth, caller, actor, groups, place, .. } = checked;
    let Actor::User { id, role, superuser, .. } = &actor else {
        // `access::checked` gives an actor of a user only.
        return Err(auth_refusal(&AuthError::new("forbidden", 403, "the caller is not a user"), request_id));
    };
    let user = json!({"id": id.as_str(), "role": role, "superuser": superuser});
    let read = run_held(place, move || {
        let scope = match (caller.kind, grant) {
            (SessionKind::ApiToken, Some(text)) => Some(auth.operator_grant_scope(&caller, &text)),
            _ => None,
        };
        (auth.step_up_until(&caller), scope)
    })
    .await
    .map_err(|error| stopped(&error, request_id))?;
    let valid_until = read.0.map_err(|error| auth_refusal(&error, request_id))?;
    let grant = match read.1 {
        Some(Ok(view)) => json!({"id": view.id, "group": view.group, "fn": view.function, "expiresAt": view.expires_at}),
        Some(Err(refusal)) => return Err(Box::new(refusal_of(&refusal, request_id))),
        None => Value::Null,
    };
    Ok(json_answer(&json!({"user": user, "groups": groups.names(), "stepUp": {"validUntil": valid_until}, "grant": grant})))
}

/// `POST operator/grants {group, fn?, singleUse?, minutes?}`: a new grant of the caller's session. A token cannot make a
/// grant, so it is refused before the body. The group of the body is checked by `Auth::operator_grant_create`, which
/// writes the bounded event of a refusal.
pub(crate) async fn create(
    api: &DataApi,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
    request_id: &str,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    if checked.caller.kind != SessionKind::User {
        return Err(Box::new(refuse(403, "not_allowed", "only a signed-in session of the user makes a step-up grant")));
    }
    let bytes = read_body(api, &parts.headers, body).await?;
    let args: NewGrant = ferrobase_json::from_slice(&bytes)
        .map_err(|_| Box::new(ApiError::invalid_request("the body is {group, fn?, singleUse?, minutes?} with no other key").response()))?;
    logged.group = OperatorGroup::parse(&args.group).map(|group| group.name());
    let OperatorCaller { auth, caller, actor, source, place, .. } = checked;
    let created = run_held(place, move || auth.operator_grant_create(&caller, &actor, args, &source))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    let body = json!({"grant": created.grant, "id": created.id, "expiresAt": created.expires_at});
    let mut response = json_answer(&body);
    *response.status_mut() = StatusCode::CREATED;
    Ok(response)
}

/// `GET operator/grants`: the live grants of the caller's user, with no secret.
pub(crate) async fn list(checked: OperatorCaller, request_id: &str) -> Result<Response, Refusal> {
    let OperatorCaller { auth, caller, place, .. } = checked;
    let grants = run_held(place, move || auth.operator_grants(&caller))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    Ok(json_answer(&json!(grants)))
}

/// `DELETE operator/grants/{id}`: revokes a live grant of the caller's user (`204`), else `404 not_found`. It needs no
/// step-up: a revoke only takes a right away.
pub(crate) async fn revoke(checked: OperatorCaller, path: &str, request_id: &str) -> Result<Response, Refusal> {
    let not_found = || Box::new(ApiError::not_found("the user has no live step-up grant with this id").response());
    let id = path
        .rsplit_once('/')
        .and_then(|(_, id)| percent_decode_str(id).decode_utf8().ok())
        .map(std::borrow::Cow::into_owned)
        .filter(|id| id.len() <= GRANT_ID_BYTES)
        .ok_or_else(not_found)?;
    let OperatorCaller { auth, caller, actor, source, place, .. } = checked;
    let revoked = run_held(place, move || auth.operator_grant_revoke(&caller, &actor, &id, &source))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    if !revoked {
        return Err(not_found());
    }
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    Ok(response)
}
