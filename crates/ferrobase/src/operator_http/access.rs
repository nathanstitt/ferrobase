//! The checks of an operator request before its body (plan G16 PR 2, ruling 3).
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::http::header::{ORIGIN, USER_AGENT};
use ferrobase_auth::events::Source;
use ferrobase_auth::operator::{GroupSet, OperatorGroup};
use ferrobase_auth::sessions::source_of;
use ferrobase_auth::{Actor, Auth, AuthError, Caller};
use ferrobase_sync::auth::{Binding, Identity, Scopes, SessionKind};

use super::{GroupNeed, Logged, Need, OpRoute, OperatorService, auth_refusal, no_route, stopped};
use crate::data_http::limit::InFlight;
use crate::data_http::{DataApi, Refusal, caller_of, credential_of, rate_limited};
use crate::routes_http::{admit_request, busy, refuse};

/// The caller of an operator request after each check of ruling 3. Each request reads the groups again from the users
/// row. Thus a change of role or of the superuser flag applies at once.
pub(crate) struct OperatorCaller {
    /// The auth service of the request.
    pub(crate) auth: Arc<Auth>,
    /// The caller, as the auth service takes it.
    pub(crate) caller: Caller,
    /// The actor, read from the session row or the token row and its user.
    pub(crate) actor: Actor,
    /// The groups of the actor.
    pub(crate) groups: GroupSet,
    /// Where the request came from, as an event row keeps it.
    pub(crate) source: Source,
    /// The place of the request in the limit of its credential: the work holds it until it ends.
    pub(crate) place: InFlight,
}

/// The checks of ruling 3 in order. No body byte is read here.
///
/// # Errors
///
/// The answer of the first check that refuses:
/// - the refusal of `admit_request` or of the bearer, or `429 rate_limited`;
/// - `404 not_found` or `405` for an unknown path or method;
/// - `403 insufficient_scope` for a token with no `admin`, or with no `read` on a route that gives data;
/// - `403 not_allowed` for an impersonation session or a package session;
/// - `401 invalid_token` or `session_ended` for an ended credential;
/// - `403 forbidden` for a token of a user who is not a superuser now, or for a caller that lacks the group need;
/// - `503 server_busy` with no auth service.
pub(crate) async fn checked(
    api: &DataApi,
    service: &OperatorService,
    (route, request_id): (OpRoute, &str),
    parts: &axum::http::request::Parts,
    peer: SocketAddr,
    logged: &mut Logged,
) -> Result<OperatorCaller, Refusal> {
    let client = admit_request(api.caller.as_ref(), &api.plain_http, &parts.headers, &parts.extensions, peer.ip())?;
    let identity = caller_of(api, &parts.headers, None, request_id).await?;
    let credential = credential_of(&identity);
    logged.user = Some(identity.user.id.as_str().to_owned());
    logged.credential = Some(credential.clone());
    let place = api.limits.admit(&credential, api.now()).map_err(|_| Box::new(rate_limited()))?;
    let Some(need) = route.need() else { return Err(no_route(route)) };
    let source = source_of_request(&parts.headers, client);
    // The log line names the group of the route, also for a refusal. `settings` is a family and no group, so the
    // settings read has none.
    if let GroupNeed::Families(families) = need.group {
        logged.group = families.first().and_then(|family| OperatorGroup::parse(family)).map(|group| group.name());
    }
    let (auth, caller, actor, groups) = authorized(service, need, &identity, &source, request_id).await?;
    if let GroupNeed::Families(families) = need.group
        && let Some(held) = families.iter().find(|family| groups.holds_family(family))
    {
        logged.group = OperatorGroup::parse(held).map(|group| group.name());
    }
    Ok(OperatorCaller { auth, caller, actor, groups, source, place })
}

/// The checks of the credential of `route` again, for a request that waited. In the wait, a session or a token can end.
/// A user can be disabled, and the rights of the user can change. It gives the rights of now.
///
/// # Errors
///
/// The answer that [`checked`] gives for the same credential now.
pub(super) async fn again(
    api: &DataApi,
    service: &OperatorService,
    (route, request_id): (OpRoute, &str),
    headers: &axum::http::HeaderMap,
    source: &Source,
) -> Result<(Actor, GroupSet), Refusal> {
    let identity = caller_of(api, headers, None, request_id).await?;
    let Some(need) = route.need() else { return Err(no_route(route)) };
    let (_, _, actor, groups) = authorized(service, need, &identity, source, request_id).await?;
    Ok((actor, groups))
}

/// The checks of ruling 3 after the limit of the credential. These are the scopes of a token and the refusal of an
/// impersonation session or a package session. Then come the actor and the group need.
async fn authorized(
    service: &OperatorService,
    need: Need,
    identity: &Identity,
    source: &Source,
    request_id: &str,
) -> Result<(Arc<Auth>, Caller, Actor, GroupSet), Refusal> {
    if identity.kind == SessionKind::ApiToken {
        // A token with no scopes holds none: fail closed.
        let scopes = identity.scopes.unwrap_or(Scopes { read: false, write: false, admin: false });
        if !scopes.admin {
            return Err(Box::new(refuse(403, "insufficient_scope", "the token has no scope admin")));
        }
        if need.read && !scopes.read {
            return Err(Box::new(refuse(403, "insufficient_scope", "the token has no scope read")));
        }
    }
    if matches!(identity.kind, SessionKind::Impersonation | SessionKind::Package) {
        return Err(Box::new(refuse(403, "not_allowed", "an impersonation or package session cannot call an operator route")));
    }
    let Some(auth) = service.auth() else { return Err(Box::new(busy())) };
    let caller = caller_of_identity(identity);
    let actor = actor_of(&auth, &caller, request_id).await?;
    if caller.kind == SessionKind::ApiToken && !matches!(actor, Actor::User { superuser: true, .. }) {
        refused_change(&auth, need, &actor, source).await;
        return Err(Box::new(refuse(403, "forbidden", "the scope admin works only while the user is a superuser")));
    }
    let groups = auth.operator_groups(&actor);
    if need.group == GroupNeed::Any && !groups.holds_any() {
        refused_change(&auth, need, &actor, source).await;
        return Err(Box::new(refuse(403, "forbidden", "the user holds no operator group")));
    }
    if let GroupNeed::Families(families) = need.group
        && !families.iter().any(|family| groups.holds_family(family))
    {
        refused_change(&auth, need, &actor, source).await;
        return Err(Box::new(refuse(403, "forbidden", "the user does not hold the operator group")));
    }
    Ok((auth, caller, actor, groups))
}

/// The bounded event of a change route that refused with `forbidden` before its body (ruling 12). The body names the
/// group, so the row has none. A route with no event kind (a read, the test change) writes none. The write ends
/// before the answer, so a refusal and its row are seen together.
async fn refused_change(auth: &Arc<Auth>, need: Need, actor: &Actor, source: &Source) {
    let Some(kind) = need.event else { return };
    let (auth, actor, source) = (auth.clone(), actor.clone(), source.clone());
    if let Err(error) = ferrobase_log::spawn_blocking(move || auth.operator_refused(&actor, kind, None, None, &source)).await {
        tracing::warn!(
            target: super::TARGET,
            event = "operator_api_error",
            %error,
            "the event of a refused operator change was not written"
        );
    }
}

/// The caller of `identity`, as the auth service takes it: the session is the id of the binding.
fn caller_of_identity(identity: &Identity) -> Caller {
    let session = match &identity.binding {
        Binding::Session { id, .. } | Binding::ApiToken(id) => id.clone(),
    };
    Caller { user: identity.user.id.clone(), session, kind: identity.kind, scopes: identity.scopes }
}

/// The actor of `caller`, read on a blocking thread.
async fn actor_of(auth: &Arc<Auth>, caller: &Caller, request_id: &str) -> Result<Actor, Refusal> {
    let (auth, by) = (auth.clone(), caller.clone());
    let read = ferrobase_log::spawn_blocking(move || {
        if by.kind == SessionKind::ApiToken {
            auth.api_token_actor(&by).map(|actor| actor.ok_or_else(|| AuthError::new("invalid_token", 401, "the API token ended")))
        } else {
            auth.actor_of(&by.session).map(|actor| actor.ok_or_else(|| AuthError::new("session_ended", 401, "the session ended")))
        }
    })
    .await;
    let actor = match read {
        Ok(Ok(Ok(actor))) => actor,
        Ok(Ok(Err(error)) | Err(error)) => return Err(auth_refusal(&error, request_id)),
        Err(error) => return Err(stopped(&error, request_id)),
    };
    Ok(actor)
}

/// The source of a request for an event: the client address and the user agent (`source_of` cuts it to 256
/// characters).
fn source_of_request(headers: &axum::http::HeaderMap, client: IpAddr) -> Source {
    let user_agent = headers.get(USER_AGENT).and_then(|value| value.to_str().ok()).unwrap_or("");
    source_of(&ferrobase_auth::Request { ip: client, user_agent, browser: headers.contains_key(ORIGIN) })
}
