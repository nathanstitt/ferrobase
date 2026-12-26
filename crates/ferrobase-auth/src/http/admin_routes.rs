//! The admin routes of spec 12.7 that manage users: R39 (`GET /admin/users`), R40 (`POST /admin/users`), R41 and R42
//! (`POST` and `DELETE /admin/users/{id}/invite`), R43 (`PATCH /admin/users/{id}`), R44
//! (`DELETE /admin/users/{id}`), R45 (`POST /admin/users/{id}/password-reset`), R46 (`POST
//! /admin/users/{id}/mfa-reset`, with step-up), R47 (`POST
//! /admin/users/{id}/sign-out`), R48 (`GET /admin/events`), and R49 and R50 (`GET` and `PATCH /admin/settings`, the
//! org settings of spec 24.2; R50 with step-up), and R51 to R53 (the provider rows of spec 20.1; R52 and R53 with
//! step-up). Each route
//! first requires a manager or a superuser (spec 6); the op then checks the actor on the target
//! ([`allow`]).
use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use ferrobase_data::User;
use ferrobase_sync::auth::SessionKind;
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    HttpState,
    guard::{Bearer, ClientInfo, JsonBody, MaybeJsonBody, ProviderIdPath, UlidId},
    session_routes::{caller, request_of},
};
use crate::{
    AuthError, AuthResult,
    account::EVENTS_PAGE,
    events_read::{EventFilter, EventReader},
    invite::{InviteAnswer, InviteArgs, SendMail},
    manage::{Act, USERS_PAGE, allow},
    oidc::providers::{AppleFields, ProviderArgs, ProviderKind, providers_json},
    ops::{DeleteRequest, UserPatch, settings_get, settings_set, user_delete_from, user_end_sessions_from, user_reset_mfa_from},
    service::{Actor, Auth, Caller},
    sessions::source_of,
};

/// The routes R39 to R53.
pub(crate) fn routes() -> Router<HttpState> {
    Router::new()
        .route("/admin/users", get(list_users).post(create_user))
        .route("/admin/users/{id}", patch(change_user).delete(delete_user))
        .route("/admin/users/{id}/invite", post(invite_again).delete(revoke_invite))
        .route("/admin/users/{id}/password-reset", post(reset_link))
        .route("/admin/users/{id}/mfa-reset", post(reset_mfa))
        .route("/admin/users/{id}/sign-out", post(sign_out_user))
        .route("/admin/events", get(events))
        .route("/admin/settings", get(read_settings).patch(change_settings))
        .route("/admin/providers", get(list_providers))
        .route("/admin/providers/{id}", put(set_provider).delete(remove_provider))
}

/// R51: the provider rows, with no secret.
async fn list_providers(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    admin(&state, &bearer, "R51", true).await?;
    let providers = state.auth.blocking(Auth::providers).await?;
    Ok(Json(providers_json(&providers)?).into_response())
}

fn secret_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Zeroizing<String>>, D::Error> {
    <Option<String> as serde::Deserialize>::deserialize(deserializer).map(|text| text.map(Zeroizing::new))
}

/// The body of R52 (spec 12.7): `name` and `enabled` are required here.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ProviderBody {
    kind: ProviderKind,
    name: String,
    #[serde(default)]
    issuer: Option<String>,
    client_id: String,
    #[serde(default, deserialize_with = "secret_text")]
    client_secret: Option<Zeroizing<String>>,
    #[serde(default)]
    apple: Option<AppleFields>,
    #[serde(default)]
    scopes: Option<String>,
    enabled: bool,
}

/// The query `force` of R52 and R53: `true`, or `false` / none.
fn force_of(query: Option<&str>) -> AuthResult<bool> {
    match query_of(query, &["force"])?.get("force").map(String::as_str) {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(invalid("force must be true or false")),
    }
}

/// R52: a provider row, with step-up. For `oidc` the discovery document is read before the row is stored. The query
/// `force=true` lets a disable or a new issuer end the only sign-in method of a user (review 33, item 1), as R53.
async fn set_provider(
    State(state): State<HttpState>,
    ProviderIdPath(id): ProviderIdPath,
    bearer: Bearer,
    client: ClientInfo,
    RawQuery(query): RawQuery,
    JsonBody(body): JsonBody<ProviderBody>,
) -> AuthResult<Response> {
    let force = force_of(query.as_deref())?;
    let (caller, actor) = admin(&state, &bearer, "R52", true).await?;
    state.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
    let ProviderBody { kind, name, issuer, client_id, client_secret, apple, scopes, enabled } = body;
    let args = ProviderArgs { id, kind, name: Some(name), issuer, client_id, client_secret, apple, scopes, enabled: Some(enabled), force };
    let source = source_of(&request_of(&client));
    let provider = state.auth.provider_set_from(&actor, args, &source).await?;
    Ok(Json(provider).into_response())
}

/// R53: the delete of a provider row and of its identities, with step-up. The query `force=true` removes a provider
/// that is the only sign-in method of a user (the ruling after Task 32).
async fn remove_provider(
    State(state): State<HttpState>,
    ProviderIdPath(id): ProviderIdPath,
    bearer: Bearer,
    client: ClientInfo,
    RawQuery(query): RawQuery,
) -> AuthResult<Response> {
    let force = force_of(query.as_deref())?;
    let (caller, actor) = admin(&state, &bearer, "R53", true).await?;
    state.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| auth.provider_remove_from(&actor, &id, force, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R49: the org settings (spec 24.2).
async fn read_settings(State(state): State<HttpState>, bearer: Bearer) -> AuthResult<Response> {
    admin(&state, &bearer, "R49", true).await?;
    let settings = state.auth.blocking(settings_get).await?;
    Ok(Json(settings).into_response())
}

/// The body of R50.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SettingsBody {
    #[serde(default)]
    require_mfa: Option<bool>,
}

/// R50: a change of the org settings, with step-up; each change writes its event and has effect at once.
async fn change_settings(State(state): State<HttpState>, bearer: Bearer, JsonBody(body): JsonBody<SettingsBody>) -> AuthResult<Response> {
    let (caller, actor) = admin(&state, &bearer, "R50", true).await?;
    let settings = state
        .auth
        .blocking(move |auth| {
            auth.require_step_up(&caller)?;
            if let Some(on) = body.require_mfa {
                settings_set(auth, &actor, "requireMfa", json!(on))?;
            }
            settings_get(auth)
        })
        .await?;
    Ok(Json(settings).into_response())
}

/// The caller of `route` and its actor, read from the session row. `superuser_only` requires a superuser (R49 to R53);
/// else a manager or a superuser passes (spec 6). Another caller is `forbidden`.
async fn admin(state: &HttpState, bearer: &Bearer, route: &str, superuser_only: bool) -> AuthResult<(Caller, Actor)> {
    let (caller, actor) = admin_actor(state, bearer, route).await?;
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

/// The caller of `route` and its actor, read from the session row. An API token passes only while its user is a
/// superuser (spec 22). This function does not check the role. The caller MUST make a role check next. `admin` calls
/// `allow`, and R48 calls `EventReader::of`. Without that check, each signed-in user passes.
async fn admin_actor(state: &HttpState, bearer: &Bearer, route: &str) -> AuthResult<(Caller, Actor)> {
    let caller = caller(state, bearer, route).await?;
    let actor = if caller.kind == SessionKind::ApiToken {
        // The scope `admin` works only while the user is a superuser (spec 22).
        let by = caller.clone();
        let actor = state
            .auth
            .blocking(move |auth| auth.api_token_actor(&by))
            .await?
            .ok_or_else(|| AuthError::new("invalid_token", 401, "the API token ended"))?;
        if !matches!(actor, Actor::User { superuser: true, .. }) {
            return Err(AuthError::new("forbidden", 403, "the scope admin works only while the user is a superuser"));
        }
        actor
    } else {
        let session = caller.session.clone();
        state
            .auth
            .blocking(move |auth| auth.actor_of(&session))
            .await?
            .ok_or_else(|| AuthError::new("session_ended", 401, "the session ended"))?
    };
    Ok((caller, actor))
}

/// [`admin`] for a route that writes users (R40 to R47), and the user who causes its writes ([`Auth::admin_writer`]):
/// the signed-in caller, from the session of the route. Its `after` hooks and its audit rows name that user.
async fn admin_write(state: &HttpState, bearer: &Bearer, route: &str) -> AuthResult<(Caller, Actor, Option<User>)> {
    let (caller, actor) = admin(state, bearer, route, false).await?;
    let (of_caller, of_actor) = (caller.clone(), actor.clone());
    let by = state.auth.blocking(move |auth| auth.admin_writer(&of_caller, &of_actor)).await?;
    Ok((caller, actor, by))
}

fn invalid(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// The parameters of a query: each name of `names` at most one time, and no other name.
pub(super) fn query_of(query: Option<&str>, names: &[&'static str]) -> AuthResult<HashMap<&'static str, String>> {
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

/// R39: a page of the users, in id order. The deleted rows are left out; a superuser gets only them with
/// `deleted=true` (spec 6a, ruling 9).
async fn list_users(State(state): State<HttpState>, bearer: Bearer, RawQuery(query): RawQuery) -> AuthResult<Response> {
    let (_, actor) = admin(&state, &bearer, "R39", false).await?;
    let query = query_of(query.as_deref(), &["after", "limit", "deleted"])?;
    let after = query.get("after").cloned();
    if after.as_deref().is_some_and(|after| !ferrobase_data::is_ulid(after)) {
        return Err(invalid("after must be a user id (a ULID)"));
    }
    let limit = limit(query.get("limit"), USERS_PAGE)?;
    let deleted = match query.get("deleted").map(String::as_str) {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(invalid("deleted must be true or false")),
    };
    if deleted && !matches!(actor, Actor::User { superuser: true, .. }) {
        return Err(AuthError::new("forbidden", 403, "only a superuser can list the deleted users"));
    }
    let page = state.auth.blocking(move |auth| auth.admin_users(after, limit, deleted)).await?;
    Ok(Json(page).into_response())
}

/// R43: a change of the name, the role, `disabled`, `superuser` or the demo marker `demoPackage`. `superuser` and
/// `demoPackage` need a superuser and step-up.
async fn change_user(
    State(state): State<HttpState>,
    UlidId(id): UlidId,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(patch): JsonBody<UserPatch>,
) -> AuthResult<Response> {
    let (caller, actor, by) = admin_write(&state, &bearer, "R43").await?;
    if patch.superuser.is_some() || patch.demo_package.is_some() {
        allow(&state.settings, &actor, None, Act::SetSuperuser)?;
        let step = caller.clone();
        state.auth.blocking(move |auth| auth.require_step_up(&step)).await?;
    }
    let source = source_of(&request_of(&client));
    let (user, _) = state.auth.blocking(move |auth| auth.update_user(&actor, by, &id, &patch, &source)).await?;
    Ok(Json(json!({"user": user})).into_response())
}

/// R40: a new user with an invite (spec 16.1). Class M counts each request, by the client address and the email.
async fn create_user(
    State(state): State<HttpState>,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(args): JsonBody<InviteArgs>,
) -> AuthResult<Response> {
    let (_, actor, by) = admin_write(&state, &bearer, "R40").await?;
    state.auth.mail_limit(client.ip, Some(&args.email), crate::mail::MailKind::Invite)?;
    let source = source_of(&request_of(&client));
    let invited = state.auth.blocking(move |auth| auth.invite_from(&actor, by, args, &source)).await?;
    Ok(Json(invited).into_response())
}

/// R41: a new invite token of an invited user; the older one ends. Class M counts each request, by the client address
/// and the target address (`sendTo`, else the user's email).
async fn invite_again(
    State(state): State<HttpState>,
    UlidId(id): UlidId,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(send): JsonBody<SendMail>,
) -> AuthResult<Response> {
    let (_, actor, by) = admin_write(&state, &bearer, "R41").await?;
    let to = match send.send_to.clone() {
        Some(to) => Some(to),
        None => {
            let user = id.clone();
            // An unknown user counts by the client address only; the op then answers `not_found`.
            state.auth.blocking(move |auth| Ok(auth.user_view(&user).ok().and_then(|view| view.email))).await?
        }
    };
    state.auth.mail_limit(client.ip, to.as_deref(), crate::mail::MailKind::Invite)?;
    let source = source_of(&request_of(&client));
    let issued = state.auth.blocking(move |auth| auth.invite_again_from(&actor, by, &id, send, &source)).await?;
    Ok(Json(json!({"invite": InviteAnswer::from(issued)})).into_response())
}

/// R45: a reset token of a user, with step-up (spec 15.4). Class M counts each request, by the client address and the
/// target address (`sendTo`, else the user's email).
async fn reset_link(
    State(state): State<HttpState>,
    UlidId(id): UlidId,
    bearer: Bearer,
    client: ClientInfo,
    JsonBody(send): JsonBody<SendMail>,
) -> AuthResult<Response> {
    let (caller, actor, by) = admin_write(&state, &bearer, "R45").await?;
    state.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
    let to = match send.send_to.clone() {
        Some(to) => Some(to),
        None => {
            let user = id.clone();
            // An unknown user counts by the client address only; the op then answers `not_found`.
            state.auth.blocking(move |auth| Ok(auth.user_view(&user).ok().and_then(|view| view.email))).await?
        }
    };
    state.auth.mail_limit(client.ip, to.as_deref(), crate::mail::MailKind::Reset)?;
    let source = source_of(&request_of(&client));
    let issued = state.auth.blocking(move |auth| auth.password_reset_link_from(&actor, by, &id, send, &source)).await?;
    Ok(Json(json!({"reset": InviteAnswer::from(issued)})).into_response())
}

/// R42: the end of the invite token of a user; the user row stays.
async fn revoke_invite(State(state): State<HttpState>, UlidId(id): UlidId, bearer: Bearer, client: ClientInfo) -> AuthResult<Response> {
    let (_, actor, by) = admin_write(&state, &bearer, "R42").await?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| auth.invite_revoke_from(&actor, by, &id, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The body of R44 and R57 (plan offboard, ruling C1): `options` is the one key, and a body is optional.
#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct DeleteBody {
    #[serde(default)]
    options: Option<serde_json::Value>,
}

impl DeleteBody {
    /// The options of the body, checked ([`DeleteRequest::options_of`]).
    pub(super) fn options(self) -> AuthResult<serde_json::Map<String, serde_json::Value>> {
        DeleteRequest::options_of(self.options)
    }
}

/// `dryRun` of a query: `true` or `false`; absent is false.
pub(super) fn dry_run_of(value: Option<&String>) -> AuthResult<bool> {
    match value.map(String::as_str) {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(invalid("dryRun must be true or false")),
    }
}

/// R44: the delete of a user, with step-up (plan offboard, D4 and rulings C1, C2, C5). The query takes `transferTo`
/// (the id of the new owner of the declared rows) and `dryRun`; the body takes `options`. The answer is the counts.
async fn delete_user(
    State(state): State<HttpState>,
    UlidId(id): UlidId,
    bearer: Bearer,
    client: ClientInfo,
    RawQuery(query): RawQuery,
    MaybeJsonBody(body): MaybeJsonBody<DeleteBody>,
) -> AuthResult<Response> {
    let (caller, actor, by) = admin_write(&state, &bearer, "R44").await?;
    let query = query_of(query.as_deref(), &["transferTo", "dryRun"])?;
    // The write checks the new owner (`transfer_target_invalid`), with the id as a bound value.
    let transfer_to = query.get("transferTo").cloned();
    let request = DeleteRequest { transfer_to, options: body.unwrap_or_default().options()?, dry_run: dry_run_of(query.get("dryRun"))? };
    state.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
    let source = source_of(&request_of(&client));
    let answer = state.auth.blocking(move |auth| user_delete_from(auth, &actor, by, &id, &request, &source)).await?;
    Ok(Json(answer).into_response())
}

/// R46: the MFA reset of a user, with step-up (spec 19.4): the enrolment and the recovery codes go and each session of
/// the user ends. A superuser target needs a superuser; no user resets the own MFA here. It takes no body (spec 12, as
/// R47; the ruling after Task 26).
async fn reset_mfa(State(state): State<HttpState>, UlidId(id): UlidId, bearer: Bearer, client: ClientInfo) -> AuthResult<Response> {
    let (caller, actor, by) = admin_write(&state, &bearer, "R46").await?;
    state.auth.blocking(move |auth| auth.require_step_up(&caller)).await?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| user_reset_mfa_from(auth, &actor, by, &id, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R47: the end of each session of a user.
async fn sign_out_user(State(state): State<HttpState>, UlidId(id): UlidId, bearer: Bearer, client: ClientInfo) -> AuthResult<Response> {
    let (_, actor, by) = admin_write(&state, &bearer, "R47").await?;
    let source = source_of(&request_of(&client));
    state.auth.blocking(move |auth| user_end_sessions_from(auth, &actor, by, &id, &source)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// R48: a page of the auth event log, newest first, with the filters `user`, `event`, `since` and `until`. A superuser
/// reads each row. A manager reads the manager view. A role with an operator group reads the operator events of its
/// groups ([`EventReader`]). Another caller is `forbidden`.
async fn events(State(state): State<HttpState>, bearer: Bearer, RawQuery(query): RawQuery) -> AuthResult<Response> {
    // `EventReader::of` is the role check of this route. The manager check of `admin` would refuse a role that holds
    // only an operator group.
    let (_, actor) = admin_actor(&state, &bearer, "R48").await?;
    let reader = EventReader::of(&state.settings, &actor)?;
    let query = query_of(query.as_deref(), &["user", "event", "since", "until", "before", "limit"])?;
    // The texts become numbers here; `EventFilter::query` makes the checks of the values, which the server call
    // `ctx.auth.events` shares.
    let filter = EventFilter {
        user: query.get("user").cloned(),
        event: query.get("event").cloned(),
        since: number(query.get("since"), "since", i64::MAX)?,
        until: number(query.get("until"), "until", i64::MAX)?,
        before: number(query.get("before"), "before", i64::MAX)?,
        limit: number(query.get("limit"), "limit", i64::from(EVENTS_PAGE))?,
    };
    let query = filter.query()?;
    let page = state.auth.blocking(move |auth| auth.read_events(&reader, query)).await?;
    Ok(Json(page).into_response())
}
