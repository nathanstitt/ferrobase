//! The gate of each operator change that runs the step-up check (plan G16 PR 3, rulings 6, 7, 31). It has two phases.
//!
//! [`open`] takes the caller of `access::checked`, checks the exact group need of a route that knows it from the path,
//! then reads the body. [`Gated::step_up`] reads the grant header and runs `Auth::operator_step_up`. The route checks
//! the value between the two, and a dry run ends there, so a dry run needs no step-up.
use axum::body::Body;
use axum::http::HeaderMap;
use axum::http::request::Parts;
use bytes::Bytes;
use ferrobase_auth::Actor;
use ferrobase_auth::operator::OperatorGroup;
use ferrobase_auth::operator_grants::{GrantReason, OperatorCall, StepUpNeed, StepUpProof};
use ferrobase_auth::operator_settings::{WriteNeed, need_holds};
use ferrobase_sync::auth::SessionKind;

use super::{Logged, OpRoute, OperatorCaller, TARGET, grant_header, refusal_of, stopped};
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, Refusal, read_body};
use crate::routes_http::refuse;

/// Where the group of a change comes from.
pub(crate) enum GateGroup {
    /// The route and its path give the need, so it is checked before the body.
    Before {
        /// Who may do the change.
        need: WriteNeed,
        /// The group of the call: of the step-up check, of a grant and of the event.
        call_group: OperatorGroup,
        /// The event kind of a `forbidden`.
        event: &'static str,
        /// The function of the call.
        function: &'static str,
    },
    /// The body names the group: the route reads it and calls `Gated::hold_group`. Only the test change does this.
    #[cfg(feature = "test-support")]
    InBody,
}

/// A change that passed the checks before and of its body.
pub(crate) struct Gated {
    /// The caller of the request.
    pub(crate) caller: OperatorCaller,
    /// The whole body.
    pub(crate) bytes: Bytes,
    call_group: Option<OperatorGroup>,
    function: Option<String>,
}

/// Checks the need of `group` when the route knows it, then reads the body.
///
/// # Errors
///
/// - `403 forbidden` before the body, with the bounded event of `group`;
/// - `403 reauth_required` (`session_only`) before the body for an API token on a change of a superuser session;
/// - the refusals of `read_body`.
pub(crate) async fn open(
    api: &DataApi,
    checked: OperatorCaller,
    route: OpRoute,
    parts: &Parts,
    body: &mut Option<Body>,
    group: GateGroup,
    logged: &mut Logged,
) -> Result<Gated, Refusal> {
    let (call_group, function) = match group {
        GateGroup::Before { need, call_group, event, function } => {
            logged.group = Some(call_group.name());
            if !need_holds(&need, &checked.actor, checked.caller.kind, &checked.groups) {
                // `access::checked` lets the token of a superuser through only. Such a token holds each group, so
                // what it lacks here is the session.
                if need == WriteNeed::SuperuserSession
                    && checked.caller.kind == SessionKind::ApiToken
                    && matches!(checked.actor, Actor::User { superuser: true, .. })
                {
                    return Err(session_only());
                }
                refused_event(&checked, route, event, call_group, function.to_string()).await;
                return Err(forbidden());
            }
            (Some(call_group), Some(function.to_string()))
        }
        #[cfg(feature = "test-support")]
        GateGroup::InBody => (None, None),
    };
    let bytes = read_body(api, &parts.headers, body).await?;
    Ok(Gated { caller: checked, bytes, call_group, function })
}

impl Gated {
    /// Checks the group that the body names, and keeps it for the step-up check.
    ///
    /// # Errors
    ///
    /// `403 forbidden`, with the bounded event `event` when the route has one.
    #[cfg(feature = "test-support")]
    pub(crate) async fn hold_group(
        &mut self,
        route: OpRoute,
        group: OperatorGroup,
        function: String,
        event: Option<&'static str>,
    ) -> Result<(), Refusal> {
        if !self.caller.groups.holds(&group) {
            if let Some(kind) = event {
                refused_event(&self.caller, route, kind, group, function).await;
            }
            return Err(forbidden());
        }
        self.call_group = Some(group);
        self.function = Some(function);
        Ok(())
    }

    /// Reads the grant header and runs the step-up check of the change.
    ///
    /// # Errors
    ///
    /// The refusals of `grant_header` and of `Auth::operator_step_up`; `403 forbidden` when no group was checked.
    pub(crate) async fn step_up(
        self,
        headers: &HeaderMap,
        need: StepUpNeed,
        request_id: &str,
    ) -> Result<(OperatorCaller, StepUpProof), Refusal> {
        let (Some(group), Some(function)) = (self.call_group, self.function) else { return Err(forbidden()) };
        let grant = grant_header(headers)?;
        let checked = self.caller;
        // The caller goes to the blocking thread with its place in the limit, and comes back with the answer.
        let (checked, passed) = ferrobase_log::spawn_blocking(move || {
            let call = OperatorCall { group: &group, function: &function, need };
            let grant = grant.as_deref().map(String::as_str);
            let passed = checked.auth.operator_step_up(&checked.caller, &checked.actor, call, grant, &checked.source);
            (checked, passed)
        })
        .await
        .map_err(|error| stopped(&error, request_id))?;
        let proof = passed.map_err(|refusal| Box::new(refusal_of(&refusal, request_id)))?;
        Ok((checked, proof))
    }
}

/// The `reauth_required` (`session_only`) of the step-up check, given before the body.
fn session_only() -> Refusal {
    let mut answer = ApiError::new(403, "reauth_required", "this change needs the step-up proof of a signed-in session");
    answer.reason = Some(GrantReason::SessionOnly.code().to_owned());
    Box::new(answer.response())
}

fn forbidden() -> Refusal {
    Box::new(refuse(403, "forbidden", "the user does not hold the operator group"))
}

/// The bounded event of a change that refused with `forbidden` (plan G16 PR 2, ruling 12). The write ends before the
/// answer, so a refusal and its row are seen together.
async fn refused_event(checked: &OperatorCaller, route: OpRoute, kind: &'static str, group: OperatorGroup, function: String) {
    let (auth, actor, source) = (checked.auth.clone(), checked.actor.clone(), checked.source.clone());
    let write = move || auth.operator_refused(&actor, kind, Some(&group), Some(&function), &source);
    if let Err(error) = ferrobase_log::spawn_blocking(write).await {
        tracing::warn!(
            target: TARGET,
            event = "operator_api_error",
            route = route.name(),
            %error,
            "the event of a refused operator change was not written"
        );
    }
}
