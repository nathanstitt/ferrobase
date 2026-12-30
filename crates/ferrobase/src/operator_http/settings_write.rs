//! The operator writes of settings (plan G16 PR 3). Each write runs on the change gate (`gate`): the group, the body,
//! the check of the value, then the dry run or the step-up check and the write.
use axum::body::Body;
use axum::http::request::Parts;
use axum::response::Response;
use ferrobase_auth::operator::OperatorGroup;
use ferrobase_auth::operator_grants::StepUpNeed;
use ferrobase_auth::operator_settings::WriteNeed;
use ferrobase_auth::ops::{operator_mfa_check, operator_mfa_set};
use serde::Deserialize;
use serde_json::json;

use super::gate::{self, GateGroup};
use super::{Logged, OpRoute, OperatorCaller, auth_refusal, stopped};
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, Refusal, json_answer, run_held};

/// The body of `PUT mfa`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Mfa {
    require_mfa: bool,
    #[serde(default)]
    dry_run: bool,
}

/// `PUT operator/mfa {requireMfa, dryRun?}`: the org setting `requireMfa`, for a holder of `mfa`.
pub(super) async fn mfa_set(
    api: &DataApi,
    checked: OperatorCaller,
    parts: &Parts,
    body: &mut Option<Body>,
    request_id: &str,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let group = GateGroup::Before {
        need: WriteNeed::Groups(vec![OperatorGroup::Mfa]),
        call_group: OperatorGroup::Mfa,
        event: "operator.mfa.set",
        function: "set",
    };
    let gated = gate::open(api, checked, OpRoute::MfaSet, parts, body, group, logged).await?;
    let Mfa { require_mfa, dry_run } = ferrobase_json::from_slice(&gated.bytes)
        .map_err(|_| Box::new(ApiError::invalid_request("the body is {requireMfa, dryRun?} with no other key").response()))?;
    operator_mfa_check(&gated.caller.auth).map_err(|error| auth_refusal(&error, request_id))?;
    let answer = json!({"requireMfa": require_mfa, "dryRun": dry_run});
    if dry_run {
        return Ok(json_answer(&answer));
    }
    let (OperatorCaller { auth, caller, actor, source, place, .. }, _) =
        gated.step_up(&parts.headers, StepUpNeed::Grantable, request_id).await?;
    run_held(place, move || operator_mfa_set(&auth, &actor, caller.kind, require_mfa, &source))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    Ok(json_answer(&answer))
}
