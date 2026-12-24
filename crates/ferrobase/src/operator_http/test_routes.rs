//! The test-only operator change `POST operator/_test/change {group, fn?, sessionOnly?}` (plan G16 PR 2, ruling 22). It
//! runs the checks of a real change route and `Auth::operator_step_up`, and it answers the proof. It changes nothing
//! and writes no change event. A product build has no such route.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::response::Response;
use axum::routing::post;
use ferrobase_auth::operator::OperatorGroup;
use ferrobase_auth::operator_grants::{OperatorCall, StepUpNeed, StepUpProof};
use serde::Deserialize;
use serde_json::json;

use super::{Logged, OpRoute, OperatorCaller, grant_header, refusal_of, serve, stopped};
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, PREFIX, Refusal, json_answer, read_body, run_held};
use crate::routes_http::refuse;

/// The function of a test change with no `fn`.
const DEFAULT_FUNCTION: &str = "test_change";

/// The body of a test change.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Change {
    group: String,
    #[serde(rename = "fn", default)]
    function: Option<String>,
    #[serde(default)]
    session_only: bool,
}

/// The test routes of the operator API.
pub(super) fn routes() -> Router<Arc<DataApi>> {
    Router::new().route(&format!("{PREFIX}/operator/_test/change"), post(change_route).fallback(other_method_post))
}

async fn change_route(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::TestChange, peer, request).await
}

async fn other_method_post(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Method("POST"), peer, request).await
}

/// True for a function name of the form `[a-z][a-z0-9_]{0,63}`: the event of a grant use names it.
fn is_function_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// The test change after the checks before the body: the body, the group of the body, then the step-up check.
pub(super) async fn change(
    api: &DataApi,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
    request_id: &str,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let bytes = read_body(api, &parts.headers, body).await?;
    let invalid = |message: &str| Box::new(ApiError::invalid_request(message).response());
    let change: Change = serde_json::from_slice(&bytes).map_err(|_| invalid("the body is {group, fn?, sessionOnly?} with no other key"))?;
    let group = OperatorGroup::parse(&change.group).ok_or_else(|| invalid("the group is not an operator group"))?;
    logged.group = Some(group.name());
    let function = change.function.unwrap_or_else(|| DEFAULT_FUNCTION.to_string());
    if !is_function_name(&function) {
        return Err(invalid("fn has the form [a-z][a-z0-9_]{0,63}"));
    }
    if !checked.groups.holds(&group) {
        return Err(Box::new(refuse(403, "forbidden", "the user does not hold the operator group")));
    }
    let grant = grant_header(&parts.headers)?;
    let need = if change.session_only { StepUpNeed::SessionOnly } else { StepUpNeed::Grantable };
    let OperatorCaller { auth, caller, actor, source, place, .. } = checked;
    let checked = run_held(place, move || {
        let call = OperatorCall { group: &group, function: &function, need };
        auth.operator_step_up(&caller, &actor, call, grant.as_deref().map(String::as_str), &source)
    })
    .await
    .map_err(|error| stopped(&error, request_id))?;
    let proof = match checked {
        Ok(StepUpProof::Session) => "session",
        Ok(StepUpProof::Grant { .. }) => "grant",
        Ok(StepUpProof::NotRequired) => "notRequired",
        Err(refusal) => return Err(Box::new(refusal_of(&refusal, request_id))),
    };
    Ok(json_answer(&json!({ "proof": proof })))
}
