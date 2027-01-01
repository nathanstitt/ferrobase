//! The test-only operator change `POST operator/_test/change {group, fn?, sessionOnly?}` (plan G16 PR 2, ruling 22). It
//! runs on the change gate of a real change route, and it answers the proof. It changes nothing and writes no change
//! event. A product build has no such route.
//!
//! `POST operator/_test/session-change` is a change of a superuser session: the gate checks its need before the body.
//!
//! `POST operator/_test/runs {group, fn, state?, packageOp?}` begins a run as the caller, and
//! `POST operator/_test/runs/{id} {state?, step?, progress?, result?}` changes it, both through the `RunBoard`. No
//! product route writes a run yet.
//!
//! `POST operator/_test/system-op {kind, specs, dryRun, keepRange, expectFrom}` calls the system path of the package
//! operations, and for a real operation waits for its end: it answers the dry run, `{refused}`, or the row of the
//! operation.
//!
//! `POST operator/_test/auto-upgrade {windowStart, windowEnd}` runs one automatic upgrade now, as the system, for the
//! window of these times in milliseconds (lane D, ruling 23): it answers `{run, state, code}`, or `null` when the window
//! has its row.
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::response::Response;
use axum::routing::post;
use ferrobase_auth::Actor;
use ferrobase_auth::operator::OperatorGroup;
use ferrobase_auth::operator_grants::{StepUpNeed, StepUpProof, is_function_name};
use ferrobase_auth::operator_settings::WriteNeed;
use ferrobase_data::WriteError;
use ferrobase_data::operator_runs::{NewRun, RunChange, RunCredential, RunLinks, RunState};
use ferrobase_sync::auth::SessionKind;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{Value, json};

use super::gate::{self, GateGroup};
use super::{Logged, OpRoute, OperatorCaller, OperatorService, serve, stopped};
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, PREFIX, Refusal, json_answer, read_body, run_held};
use crate::operation::live::SystemRequest;
use crate::operation::request::{Expected, OpKind};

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
    Router::new()
        .route(&format!("{PREFIX}/operator/_test/change"), post(change_route).fallback(other_method_post))
        .route(&format!("{PREFIX}/operator/_test/session-change"), post(session_change_route).fallback(other_method_post))
        .route(&format!("{PREFIX}/operator/_test/runs"), post(runs_route).fallback(other_method_post))
        .route(&format!("{PREFIX}/operator/_test/runs/{{id}}"), post(runs_route).fallback(other_method_post))
        .route(&format!("{PREFIX}/operator/_test/system-op"), post(system_op_route).fallback(other_method_post))
        .route(&format!("{PREFIX}/operator/_test/auto-upgrade"), post(auto_upgrade_route).fallback(other_method_post))
}

async fn auto_upgrade_route(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::TestAutoUpgrade, peer, request).await
}

/// The window of a test attempt, in milliseconds since the Unix epoch.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Window {
    window_start: i64,
    window_end: i64,
}

/// Runs one attempt of the automatic upgrade.
pub(super) async fn auto_upgrade(
    api: &DataApi,
    service: &OperatorService,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
) -> Result<Response, Refusal> {
    let bytes = read_body(api, &parts.headers, body).await?;
    let invalid = || Box::new(ApiError::invalid_request("the body is not of the form of a test window").response());
    let Window { window_start, window_end } = ferrobase_json::from_slice(&bytes).map_err(|_| invalid())?;
    let unavailable = || Box::new(ApiError::new(503, "unavailable_here", "this server runs no automatic upgrades").response());
    let runner = service.auto_upgrade.as_ref().and_then(std::sync::Weak::upgrade).ok_or_else(unavailable)?;
    // The wait of an attempt holds no place of a request in flight.
    drop(checked);
    // Its own task: a client that goes away does not cut the attempt.
    let task = ferrobase_log::spawn(async move {
        let ended = crate::upgrades::attempt::attempt(&runner.ctx, runner.ops.as_ref(), (window_start, window_end)).await;
        ended.map(|end| json!({"run": end.run, "state": end.state.as_str(), "code": end.code}))
    });
    Ok(json_answer(&json!(task.await.map_err(|_| unavailable())?)))
}

async fn system_op_route(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::TestSystemOp, peer, request).await
}

/// The body of a test system operation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SystemOp {
    kind: String,
    specs: Vec<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    keep_range: bool,
    #[serde(default)]
    expect_from: BTreeMap<String, String>,
}

/// Runs an operation of the system path, and waits for the end of a real one.
pub(super) async fn system_op(
    api: &DataApi,
    service: &OperatorService,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
    request_id: &str,
) -> Result<Response, Refusal> {
    let bytes = read_body(api, &parts.headers, body).await?;
    let invalid = || Box::new(ApiError::invalid_request("the body is not of the form of a test system operation").response());
    let SystemOp { kind, specs, dry_run, keep_range, expect_from } = ferrobase_json::from_slice(&bytes).map_err(|_| invalid())?;
    let kind = match kind.as_str() {
        "upgrade" => OpKind::Upgrade,
        "downgrade" => OpKind::Downgrade,
        _ => return Err(invalid()),
    };
    let Some(operations) = service.operations.as_ref().and_then(std::sync::Weak::upgrade) else {
        return Err(Box::new(ApiError::new(503, "unavailable_here", "this server runs no package operations").response()));
    };
    // The wait of an operation holds no place of a request in flight.
    drop(checked);
    let failed = |error| super::auth_refusal(&error, request_id);
    // The test form names a version only.
    let expect_from = expect_from.into_iter().map(|(name, version)| (name, Expected { version, sha: None, to_sha: None })).collect();
    let (answer, task_end) =
        operations.run_system(kind, SystemRequest { specs, dry_run, keep_range, expect_from }).await.map_err(failed)?;
    match (answer.get("operation").and_then(Value::as_str), task_end) {
        (Some(id), Some(task_end)) => Ok(json_answer(&json!(operations.wait_end(id, task_end).await.map_err(failed)?))),
        _ => Ok(json_answer(&answer)),
    }
}

async fn runs_route(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::TestRuns, peer, request).await
}

/// The body of a new test run.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Begin {
    group: String,
    #[serde(rename = "fn")]
    function: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    package_op: Option<String>,
}

/// The body of a change of a test run.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    step: Option<String>,
    #[serde(default)]
    progress: Option<Value>,
    #[serde(default)]
    result: Option<Value>,
}

/// Begins a run (path `_test/runs`), or changes the run of the path.
pub(super) async fn runs(
    api: &DataApi,
    service: &OperatorService,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
    request_id: &str,
) -> Result<Response, Refusal> {
    let bytes = read_body(api, &parts.headers, body).await?;
    let invalid = || Box::new(ApiError::invalid_request("the body is not of the form of a test run").response());
    let id = match parts.uri.path().rsplit_once('/') {
        Some((_, "runs")) | None => None,
        Some((_, id)) => Some(percent_decode_str(id).decode_utf8().map_err(|_| invalid())?.into_owned()),
    };
    let OperatorCaller { auth, caller, actor, place, .. } = checked;
    let Actor::User { id: user, .. } = actor else { return Err(invalid()) };
    let database = auth.database().clone();
    let board = service.board.clone();
    let written = match id {
        None => {
            let begin: Begin = ferrobase_json::from_slice(&bytes).map_err(|_| invalid())?;
            let new = NewRun {
                group: OperatorGroup::parse(&begin.group).ok_or_else(invalid)?.name(),
                function: begin.function,
                actor: user.as_str().to_owned(),
                credential: if caller.kind == SessionKind::ApiToken { RunCredential::Token } else { RunCredential::Session },
                state: begin.state.as_deref().map_or(Some(RunState::Queued), RunState::parse).ok_or_else(invalid)?,
                links: RunLinks { package_op: begin.package_op, backup_set: None },
            };
            run_held(place, move || board.begin(&database, new)).await
        }
        Some(id) => {
            let step: Step = ferrobase_json::from_slice(&bytes).map_err(|_| invalid())?;
            let state = step.state.as_deref().map(|text| RunState::parse(text).ok_or_else(invalid)).transpose()?;
            let change = RunChange { state, step: step.step, progress: step.progress, result: step.result, ..RunChange::default() };
            run_held(place, move || board.change(&database, &id, change)).await
        }
    };
    match written.map_err(|error| stopped(&error, request_id))? {
        Ok(row) => Ok(json_answer(&json!(row))),
        Err(error) => Err(write_refusal(&error)),
    }
}

fn write_refusal(error: &WriteError) -> Refusal {
    let status = if error.code() == "run_not_found" { 404 } else { 409 };
    Box::new(ApiError::new(status, error.code(), &error.to_string()).response())
}

async fn change_route(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::TestChange, peer, request).await
}

async fn session_change_route(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::TestSessionChange, peer, request).await
}

async fn other_method_post(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Method("POST"), peer, request).await
}

/// The test change after the checks before the body, on the change gate: the body names the group.
pub(super) async fn change(
    api: &DataApi,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
    request_id: &str,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let route = OpRoute::TestChange;
    let mut gated = gate::open(api, checked, route, parts, body, GateGroup::InBody, logged).await?;
    let invalid = |message: &str| Box::new(ApiError::invalid_request(message).response());
    let change: Change =
        ferrobase_json::from_slice(&gated.bytes).map_err(|_| invalid("the body is {group, fn?, sessionOnly?} with no other key"))?;
    let group = OperatorGroup::parse(&change.group).ok_or_else(|| invalid("the group is not an operator group"))?;
    logged.group = Some(group.name());
    let function = change.function.unwrap_or_else(|| DEFAULT_FUNCTION.to_string());
    if !is_function_name(&function) {
        return Err(invalid("fn has the form [a-z][a-z0-9_]{0,63}"));
    }
    gated.hold_group(route, group, function, None).await?;
    let need = if change.session_only { StepUpNeed::SessionOnly } else { StepUpNeed::Grantable };
    let (_, proof) = gated.step_up(&parts.headers, need, request_id).await?;
    Ok(proof_answer(&proof))
}

/// A change that only a superuser session may do, with the need before the body. It asks for a grantable step-up, so
/// the `session_only` of a token comes from the gate. It changes nothing.
pub(super) async fn session_change(
    api: &DataApi,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    body: &mut Option<Body>,
    request_id: &str,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let call_group = OperatorGroup::parse("settings:api").ok_or_else(|| Box::new(ApiError::storage().response_of(request_id)))?;
    let group =
        GateGroup::Before { need: WriteNeed::SuperuserSession, call_group, event: "operator.settings.api_token_step_up", function: "set" };
    let gated = gate::open(api, checked, OpRoute::TestSessionChange, parts, body, group, logged).await?;
    let (_, proof) = gated.step_up(&parts.headers, StepUpNeed::Grantable, request_id).await?;
    Ok(proof_answer(&proof))
}

fn proof_answer(proof: &StepUpProof) -> Response {
    let proof = match proof {
        StepUpProof::Session => "session",
        StepUpProof::Grant { .. } => "grant",
        StepUpProof::NotRequired => "notRequired",
    };
    json_answer(&json!({ "proof": proof }))
}
