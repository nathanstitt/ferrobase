//! The operator routes of the v1 API below `/api/ferrobase/v1/operator/` (plan G16 PR 2, rulings 2, 3, 21 to 23). An
//! app screen calls them as a signed-in user. A script calls them with an API token.
//!
//! First, each request runs the checks of `access::checked`. These are the throttle, the rule of plain HTTP, the
//! bearer and the limit of the credential. Then the scopes of a token, the refusal of an impersonation or package
//! session, the actor and the group need. Next come the body, the work on a blocking thread, and one log line. The server reads
//! no body byte before these checks pass. A change also runs `Auth::operator_step_up` after its group check, on the
//! change gate (`gate`).
//!
//! The run routes (`runs`) give the runs of long operator work: a long-poll on one run and a list. The [`RunBoard`]
//! wakes the polls.
//!
//! The log line has the target `ferrobase::operator_api` and the event `operator_api`. It never holds a body, a header
//! value, a grant or a key value. An error line of the same target has the event `operator_api_error`.
mod access;
mod gate;
mod grants;
mod reads;
mod runs;
mod settings_read;
mod settings_write;
#[cfg(feature = "test-support")]
mod test_routes;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::ALLOW;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;
use axum::routing::{any, delete, get, put};
use ferrobase_auth::operator_grants::{GrantReason, OperatorRefusal, STEP_UP_HEADER};
use ferrobase_auth::{Auth, AuthError};
use zeroize::Zeroizing;

use crate::config_view::ConfigSnapshot;
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, PREFIX, REQUEST_ID, Refusal, error_code, finish_unread};
use crate::operation::live::Operations;
use crate::routes_http::refuse;
#[cfg(feature = "test-support")]
use crate::upgrades::Runner;

pub(crate) use self::access::OperatorCaller;
pub use self::runs::{MAX_WAITING_POLLS, POLL_WAIT, RunBoard, mark_at_start};
use self::runs::{invalid, query_of, query_refusal};
use self::settings_write::UpgradeWatch;

/// The target of the log line of an operator request.
const TARGET: &str = "ferrobase::operator_api";

/// Where a request reads the auth service of now: the service of the instance, or of the backend that runs in `dev`.
/// `None` while no service runs (the answer is `503 server_busy`).
pub type AuthSource = Arc<dyn Fn() -> Option<Arc<Auth>> + Send + Sync>;

/// The operator functions of one server.
pub struct OperatorService {
    auth: AuthSource,
    board: Arc<RunBoard>,
    poll_wait: Duration,
    max_waiting: usize,
    /// The data directory of the server; `None` in `dev`, which makes no pre-migration set.
    data: Option<PathBuf>,
    /// What the start read of the settings; `None` in `dev`.
    config: Option<Arc<ConfigSnapshot>>,
    /// The live values of `upgrades.*`; `None` in `dev`.
    upgrades: Option<Arc<UpgradeWatch>>,
    /// Why no scheduler of the automatic upgrades runs; `None` when one runs, and in `dev`, which takes no write.
    no_scheduler: Option<&'static str>,
    /// True in an org of a shard, whose supervisor owns the settings.
    supervised: bool,
    /// The package operations of `serve`; `None` in `dev` and in the test server.
    operations: Option<Weak<Operations>>,
    /// What the test route needs to start an attempt; `None` where no scheduler runs.
    #[cfg(feature = "test-support")]
    auto_upgrade: Option<Weak<Runner>>,
}

impl OperatorService {
    /// The service on the auth source `auth`.
    #[must_use]
    pub fn new(auth: AuthSource) -> OperatorService {
        OperatorService {
            auth,
            board: RunBoard::new(),
            poll_wait: POLL_WAIT,
            max_waiting: MAX_WAITING_POLLS,
            data: None,
            config: None,
            upgrades: None,
            no_scheduler: None,
            supervised: false,
            operations: None,
            #[cfg(feature = "test-support")]
            auto_upgrade: None,
        }
    }

    /// The service with the runner of the automatic upgrades.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub(crate) fn with_auto_upgrade(mut self, runner: Weak<Runner>) -> OperatorService {
        self.auto_upgrade = Some(runner);
        self
    }

    /// The service with the package operations of the server.
    #[must_use]
    pub(crate) fn with_operations(mut self, operations: Weak<Operations>) -> OperatorService {
        self.operations = Some(operations);
        self
    }

    /// The service of an org of a shard when `supervised`: it refuses each write of a setting.
    #[must_use]
    pub(crate) fn with_supervised(mut self, supervised: bool) -> OperatorService {
        self.supervised = supervised;
        self
    }

    /// The service with the live values of `upgrades.*`, which a write of them sets.
    #[must_use]
    pub(crate) fn with_upgrades(mut self, upgrades: Arc<UpgradeWatch>) -> OperatorService {
        self.upgrades = Some(upgrades);
        self
    }

    /// The service of a server on which no scheduler of the automatic upgrades runs, for `reason` when it is `Some`: a
    /// write that leaves `upgrades.auto` `on` warns.
    #[must_use]
    pub(crate) fn with_no_scheduler(mut self, reason: Option<&'static str>) -> OperatorService {
        self.no_scheduler = reason;
        self
    }

    /// The service with the settings that the start of the server read.
    #[must_use]
    pub fn with_config(mut self, config: Arc<ConfigSnapshot>) -> OperatorService {
        self.config = Some(config);
        self
    }

    /// The service of the server on the data directory `data`.
    #[must_use]
    pub fn with_data_dir(mut self, data: PathBuf) -> OperatorService {
        self.data = Some(data);
        self
    }

    /// The service with the run notifier `board`, which the writers of the runs share.
    #[must_use]
    pub fn with_board(mut self, board: Arc<RunBoard>) -> OperatorService {
        self.board = board;
        self
    }

    /// The service with the longest wait of a poll `wait`, on the clock of the API.
    #[must_use]
    pub fn with_poll_wait(mut self, wait: Duration) -> OperatorService {
        self.poll_wait = wait;
        self
    }

    /// The service with at most `most` polls that wait at the same time.
    #[must_use]
    pub fn with_max_waiting(mut self, most: usize) -> OperatorService {
        self.max_waiting = most;
        self
    }

    /// The auth service of now.
    fn auth(&self) -> Option<Arc<Auth>> {
        (self.auth)()
    }
}

/// The operator routes. The catch-alls `operator`, `operator/` and `operator/{*rest}` keep an unknown operator path in
/// the log of the operator API.
pub(crate) fn routes() -> Router<Arc<DataApi>> {
    let at = |path: &str| format!("{PREFIX}/operator/{path}");
    let router = Router::new()
        .route(&format!("{PREFIX}/operator"), any(unknown))
        .route(&at(""), any(unknown))
        .route(&at("me"), get(me).fallback(other_method_get))
        .route(&at("grants"), get(grants_list).post(grants_create).fallback(other_method_grants))
        .route(&at("grants/{id}"), delete(grants_revoke).fallback(other_method_delete))
        .route(&at("runs"), get(runs_list).fallback(other_method_get))
        .route(&at("runs/{id}"), get(runs_get).fallback(other_method_get))
        .route(&at("packages"), get(packages_list).fallback(other_method_get))
        .route(&at("packages/ops"), get(packages_ops).fallback(other_method_get))
        .route(&at("packages/{name}/grants"), get(packages_grants).fallback(other_method_get))
        .route(&at("backups"), get(backups_list).fallback(other_method_get))
        .route(&at("mfa"), get(mfa_read).put(mfa_set).fallback(other_method_mfa))
        .route(&at("settings"), get(settings).fallback(other_method_get))
        .route(&at("settings/{key}"), put(settings_set).delete(settings_remove).fallback(other_method_setting))
        .route(&at("{*rest}"), any(unknown));
    #[cfg(feature = "test-support")]
    let router = router.merge(test_routes::routes());
    router
}

/// The fixed name of each operator route, for the log line (ruling 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpRoute {
    /// `GET me`.
    Me,
    /// `POST grants`.
    GrantsCreate,
    /// `GET grants`.
    GrantsList,
    /// `DELETE grants/{id}`.
    GrantsRevoke,
    /// `GET runs`.
    RunsList,
    /// `GET runs/{id}`.
    RunsGet,
    /// `GET packages`.
    PackagesList,
    /// `GET packages/ops`.
    PackagesOps,
    /// `GET packages/{name}/grants`.
    PackagesGrants,
    /// `GET backups`.
    BackupsList,
    /// `GET mfa`.
    MfaRead,
    /// `PUT mfa`.
    MfaSet,
    /// `GET settings`.
    SettingsRead,
    /// `PUT settings/{key}`.
    SettingsSet,
    /// `DELETE settings/{key}`.
    SettingsRemove,
    /// `POST _test/runs` and `POST _test/runs/{id}` (only with `test-support`).
    #[cfg(feature = "test-support")]
    TestRuns,
    /// `POST _test/change` (only with `test-support`).
    #[cfg(feature = "test-support")]
    TestChange,
    /// `POST _test/session-change` (only with `test-support`).
    #[cfg(feature = "test-support")]
    TestSessionChange,
    /// `POST _test/system-op` (only with `test-support`).
    #[cfg(feature = "test-support")]
    TestSystemOp,
    /// `POST _test/auto-upgrade` (only with `test-support`).
    #[cfg(feature = "test-support")]
    TestAutoUpgrade,
    /// A path that the operator API does not have.
    Unknown,
    /// A path of the operator API with another method; the value is the `Allow` header.
    Method(&'static str),
}

/// What an operator route needs before its body is read (ruling 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Need {
    /// The scope `read` of a token, beside `admin`: each answer that gives data needs it.
    read: bool,
    /// The groups that the caller must hold.
    group: GroupNeed,
    /// The auth event kind of a `forbidden` before the body of a change (ruling 12). A read has `None`. The test
    /// change has `None` too, because it writes no event (ruling 22).
    event: Option<&'static str>,
}

/// The group need of a route before its body is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupNeed {
    /// No group: the route reads or changes only the caller's own rows.
    None,
    /// At least one group: the body names the group, and the route checks it after the body.
    Any,
    /// A group of one of these families (`OperatorGroup::family`).
    Families(&'static [&'static str]),
}

impl OpRoute {
    /// The name of the route in the log line.
    pub(crate) fn name(self) -> &'static str {
        match self {
            OpRoute::Me => "me",
            OpRoute::GrantsCreate => "grants.create",
            OpRoute::GrantsList => "grants.list",
            OpRoute::GrantsRevoke => "grants.revoke",
            OpRoute::RunsList => "runs.list",
            OpRoute::RunsGet => "runs.get",
            OpRoute::PackagesList => "packages.list",
            OpRoute::PackagesOps => "packages.ops",
            OpRoute::PackagesGrants => "packages.grants",
            OpRoute::BackupsList => "backups.list",
            OpRoute::MfaRead => "mfa.read",
            OpRoute::MfaSet => "mfa.set",
            OpRoute::SettingsRead => "settings.read",
            OpRoute::SettingsSet => "settings.set",
            OpRoute::SettingsRemove => "settings.remove",
            #[cfg(feature = "test-support")]
            OpRoute::TestRuns => "test.runs",
            #[cfg(feature = "test-support")]
            OpRoute::TestChange => "test.change",
            #[cfg(feature = "test-support")]
            OpRoute::TestSessionChange => "test.session_change",
            #[cfg(feature = "test-support")]
            OpRoute::TestSystemOp => "test.system_op",
            #[cfg(feature = "test-support")]
            OpRoute::TestAutoUpgrade => "test.auto_upgrade",
            OpRoute::Unknown => "unknown",
            OpRoute::Method(_) => "method",
        }
    }

    /// The need of the route; `None` for an unknown path or method, which gives no data and runs no work.
    pub(crate) fn need(self) -> Option<Need> {
        let need = |read, group, event| Some(Need { read, group, event });
        match self {
            OpRoute::Me | OpRoute::GrantsList | OpRoute::RunsList | OpRoute::RunsGet => need(true, GroupNeed::None, None),
            #[cfg(feature = "test-support")]
            OpRoute::TestRuns | OpRoute::TestSystemOp | OpRoute::TestAutoUpgrade => need(false, GroupNeed::None, None),
            OpRoute::PackagesList | OpRoute::PackagesOps => need(true, GroupNeed::Families(&["packages"]), None),
            OpRoute::PackagesGrants => need(true, GroupNeed::Families(&["grants", "packages"]), None),
            OpRoute::BackupsList => need(true, GroupNeed::Families(&["backups"]), None),
            OpRoute::MfaRead => need(true, GroupNeed::Families(&["mfa"]), None),
            OpRoute::SettingsRead => need(true, GroupNeed::Families(&["settings", "secrets"]), None),
            OpRoute::GrantsRevoke => need(false, GroupNeed::None, None),
            OpRoute::GrantsCreate => need(false, GroupNeed::Any, Some("operator.grant.created")),
            #[cfg(feature = "test-support")]
            OpRoute::TestChange => need(false, GroupNeed::Any, None),
            #[cfg(feature = "test-support")]
            OpRoute::TestSessionChange => need(false, GroupNeed::Any, None),
            OpRoute::MfaSet => need(false, GroupNeed::Any, Some("operator.mfa.set")),
            OpRoute::SettingsSet => need(false, GroupNeed::Any, Some("operator.settings.set")),
            OpRoute::SettingsRemove => need(false, GroupNeed::Any, Some("operator.settings.removed")),
            OpRoute::Unknown | OpRoute::Method(_) => None,
        }
    }
}

/// What the log line of a request holds. No body, header value, grant or key value (ruling 23).
#[derive(Default)]
pub(crate) struct Logged {
    user: Option<String>,
    credential: Option<String>,
    /// The group that the route checked: a name that parses as a group, never other text of the client.
    group: Option<String>,
}

async fn me(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Me, peer, request).await
}

async fn grants_create(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::GrantsCreate, peer, request).await
}

async fn grants_list(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::GrantsList, peer, request).await
}

async fn grants_revoke(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::GrantsRevoke, peer, request).await
}

async fn runs_list(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::RunsList, peer, request).await
}

async fn runs_get(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::RunsGet, peer, request).await
}

async fn packages_list(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::PackagesList, peer, request).await
}

async fn packages_ops(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::PackagesOps, peer, request).await
}

async fn packages_grants(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::PackagesGrants, peer, request).await
}

async fn backups_list(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::BackupsList, peer, request).await
}

async fn mfa_read(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::MfaRead, peer, request).await
}

async fn mfa_set(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::MfaSet, peer, request).await
}

async fn settings(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::SettingsRead, peer, request).await
}

async fn settings_set(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::SettingsSet, peer, request).await
}

async fn settings_remove(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::SettingsRemove, peer, request).await
}

async fn other_method_setting(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Method("PUT, DELETE"), peer, request).await
}

async fn unknown(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Unknown, peer, request).await
}

async fn other_method_get(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Method("GET, HEAD"), peer, request).await
}

async fn other_method_mfa(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Method("GET, HEAD, PUT"), peer, request).await
}

async fn other_method_grants(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Method("GET, HEAD, POST"), peer, request).await
}

async fn other_method_delete(State(api): State<Arc<DataApi>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    serve(&api, OpRoute::Method("DELETE"), peer, request).await
}

/// One request: the checks, the work, the request id and the log line.
pub(crate) async fn serve(api: &Arc<DataApi>, route: OpRoute, peer: SocketAddr, request: Request) -> Response {
    let started = Instant::now();
    let request_id = api.request_id();
    let mut logged = Logged::default();
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let response = match api.operator.clone() {
        Some(service) => {
            answer(api, &service, (route, &request_id), &parts, peer, &mut body, &mut logged).await.unwrap_or_else(|refusal| *refusal)
        }
        None => ApiError::not_found("no such path below /api/ferrobase/v1").response(),
    };
    let mut response = finish_unread(api, body, response);
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert(REQUEST_ID, value);
    }
    log_line(&request_id, route, &logged, &response, started);
    response
}

/// The checks, then the work of `route`.
async fn answer(
    api: &Arc<DataApi>,
    service: &OperatorService,
    (route, request_id): (OpRoute, &str),
    parts: &axum::http::request::Parts,
    peer: SocketAddr,
    body: &mut Option<Body>,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let checked = access::checked(api, service, (route, request_id), parts, peer, logged).await?;
    match route {
        OpRoute::Me => grants::me(checked, &parts.headers, request_id).await,
        OpRoute::GrantsCreate => grants::create(api, checked, parts, body, request_id, logged).await,
        OpRoute::GrantsList => grants::list(checked, request_id).await,
        OpRoute::GrantsRevoke => grants::revoke(checked, parts.uri.path(), request_id).await,
        OpRoute::RunsList => runs::list(checked, &parts.uri, request_id).await,
        OpRoute::RunsGet => runs::get(api, service, checked, parts, request_id).await,
        OpRoute::PackagesList => reads::packages(api, checked, request_id).await,
        OpRoute::PackagesOps => reads::package_ops(checked, &parts.uri, request_id).await,
        OpRoute::PackagesGrants => reads::package_grants(checked, &parts.uri, request_id).await,
        OpRoute::BackupsList => reads::backups(service, checked, &parts.uri, request_id).await,
        OpRoute::MfaRead => reads::mfa(checked, request_id).await,
        OpRoute::MfaSet => settings_write::mfa_set(api, checked, parts, body, request_id, logged).await,
        OpRoute::SettingsRead => settings_read::settings(service, checked, request_id).await,
        OpRoute::SettingsSet | OpRoute::SettingsRemove => {
            settings_write::setting(api, service, checked, route, parts, body, (request_id, logged)).await
        }
        #[cfg(feature = "test-support")]
        OpRoute::TestRuns => test_routes::runs(api, service, checked, parts, body, request_id).await,
        #[cfg(feature = "test-support")]
        OpRoute::TestChange => test_routes::change(api, checked, parts, body, request_id, logged).await,
        #[cfg(feature = "test-support")]
        OpRoute::TestSessionChange => test_routes::session_change(api, checked, parts, body, request_id, logged).await,
        #[cfg(feature = "test-support")]
        OpRoute::TestSystemOp => test_routes::system_op(api, service, checked, parts, body, request_id).await,
        #[cfg(feature = "test-support")]
        OpRoute::TestAutoUpgrade => test_routes::auto_upgrade(api, service, checked, parts, body).await,
        // `access::checked` refuses each of these before it gives a caller.
        OpRoute::Unknown | OpRoute::Method(_) => Err(no_route(route)),
    }
}

/// The answer of a path with no work: 404 `not_found`, or the JSON 405 with `Allow`.
fn no_route(route: OpRoute) -> Refusal {
    match route {
        OpRoute::Method(allow) => {
            let mut response = refuse(405, "method_not_allowed", "this path has no route for this method");
            response.headers_mut().insert(ALLOW, HeaderValue::from_static(allow));
            Box::new(response)
        }
        _ => Box::new(ApiError::not_found("no such path below /api/ferrobase/v1/operator").response()),
    }
}

/// The answer of an auth error. A fault of the server (status 500 and more) goes to the log with its cause, and its
/// body has the request id.
pub(crate) fn auth_refusal(error: &AuthError, request_id: &str) -> Refusal {
    refused(error, None, request_id)
}

/// The answer of a refusal of the step-up check, with `reason` in the body for a grant (or no grant).
pub(crate) fn refusal_of(refusal: &OperatorRefusal, request_id: &str) -> Response {
    *refused(&refusal.error, refusal.reason.map(GrantReason::code), request_id)
}

fn refused(error: &AuthError, reason: Option<&str>, request_id: &str) -> Refusal {
    // A refusal of the read-only mode is no fault of the server, and a failed seat check has its own error line.
    if error.status >= 500 && !matches!(error.code, "read_only" | "seat_check_failed") {
        let cause = error.cause.as_deref().unwrap_or("");
        tracing::error!(target: TARGET, event = "operator_api_error", code = error.code, error = %error.message, cause, request_id, "an operator request failed");
    }
    // The message of a 500 can hold the text of the database: it goes to the log only.
    if error.status == 500 {
        return Box::new(ApiError::storage().response_of(request_id));
    }
    let mut answer = ApiError::new(error.status, error.code, &error.message);
    answer.reason = reason.map(str::to_owned);
    answer.retry_after = error.retry_after;
    Box::new(answer.response_of(request_id))
}

/// The `500 storage` of a blocking task that did not end.
pub(crate) fn stopped(error: &tokio::task::JoinError, request_id: &str) -> Refusal {
    tracing::error!(target: TARGET, event = "operator_api_error", %error, request_id, "the work of an operator request stopped");
    Box::new(ApiError::storage().response_of(request_id))
}

/// The grant of the header `X-Ferrobase-Step-Up`, or none. A value that is not visible ASCII is kept as text that is no
/// grant, so the step-up check refuses it as `grant_unknown`.
///
/// # Errors
///
/// `400 invalid_request` for two such headers.
pub(crate) fn grant_header(headers: &HeaderMap) -> Result<Option<Zeroizing<String>>, Refusal> {
    let mut values = headers.get_all(STEP_UP_HEADER).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(Box::new(ApiError::invalid_request("the request has two X-Ferrobase-Step-Up headers").response()));
    }
    Ok(first.map(|value| Zeroizing::new(String::from_utf8_lossy(value.as_bytes()).into_owned())))
}

/// The one log line of a request (ruling 23).
fn log_line(request_id: &str, route: OpRoute, logged: &Logged, response: &Response, started: Instant) {
    let status = response.status().as_u16();
    let code = if status >= 400 { error_code(response) } else { None };
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::info!(
        target: TARGET,
        event = "operator_api",
        request_id,
        user = logged.user.as_deref().unwrap_or(""),
        credential = logged.credential.as_deref().unwrap_or(""),
        route = route.name(),
        group = logged.group.as_deref().unwrap_or(""),
        status,
        code = code.unwrap_or(""),
        ms,
        "operator_api"
    );
}
