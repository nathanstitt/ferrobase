//! What runs of the Rust packages of one app (plan 4b, Task 7): the state of each installed package (active or inactive),
//! the routers of the active ones, their started services, and the declared top-level paths.
//!
//! No `static` holds any of it: `RustRunning` is a value of the start of `serve` or of the backend of `dev`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context as _, bail};
use axum::extract::{ConnectInfo, Request};
use axum::response::Response;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_auth::service::Auth;
use ferrobase_config::{Layers, Raw, Registry};
use ferrobase_convert::service::{BackgroundGate, Convert};
use ferrobase_data::files::Files;
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{Busy, Database, HookSession, Op, PackageName, Row, ServerCode, User, WriteError, WriteGuards};
use ferrobase_js::push::AppPush;
use ferrobase_js::{AppYjs, PackageConfig, PackageSecrets};
use ferrobase_listen::{Accept, Accepted, ChannelAccept, ConnThrottle, MailTls, TlsMode};
use ferrobase_packages::Supervisor;
use ferrobase_packages::package_auth::PackageAuth;
use ferrobase_packages::package_channels::{ChannelPublisher, PackageChannels, RustChannel, check_channels};
use ferrobase_packages::package_convert::PackageConvert;
use ferrobase_packages::package_data::{CodeSource, DataParts, EntryOwner, EntryReader, EntrySource, EntryValues, decl_values};
use ferrobase_packages::package_guard::PackageGuard;
use ferrobase_packages::package_handles::{PackageMac, PackagePush, PackageSeal, PackageUsers};
use ferrobase_packages::package_rpc::{RustFunction, check_functions};
use ferrobase_packages::package_tls::PackageTls;
use ferrobase_packages::package_yjs::YjsServices;
use ferrobase_packages::peer_handles::HandleTable;
use ferrobase_packages::rust::{ListenerTls, PackageDecl, full_key};
use ferrobase_packages::rust_package::{BoundListener, PackageContext, PackageHandle, PoolSource};
use ferrobase_tls::service::Tls;
use serde_json::json;
use tower::ServiceExt as _;

use crate::app::App;
use crate::calls_service::RustFunctions;
use crate::channel_service::RustChannels;
use crate::claims::{ClaimCache, Claimers};
use crate::dev::native::{is_bundle_path, is_refused_path};
use crate::files_http;
use crate::http::CORE_PATH_PREFIXES;
use crate::listener_settings::Sockets;
use crate::offboard::StartedPackages;
use crate::routes_http::{self, MasterTokenKey, NoCallers, RouteCaller};
use crate::yjs_triggers::RustYjsTriggers;

/// The route of one installed Rust package.
#[derive(Clone)]
pub enum RustRoute {
    /// Its router.
    Active(axum::Router),
    /// Its missing required keys (full keys).
    Inactive {
        /// The full keys.
        missing: Vec<String>,
        /// True for a package that an operation installed or stopped on the running server: it serves after the next
        /// start (plan 4c, ruling 7).
        restart_needed: bool,
    },
}

/// The routes of the Rust packages of one app (a value of the app object). A clone shares the tables.
#[derive(Clone, Default)]
pub struct RustRoutes {
    by_name: Arc<BTreeMap<String, RustRoute>>,
    /// Each declared top-level path with the package that declared it.
    top_level: Arc<Vec<DeclaredPath>>,
    /// Each installed Rust package of the start, active or inactive, in dependency order: the packages whose claimed paths
    /// the top-level dispatch reads (plan dav-1c, ruling 9).
    claimers: Arc<Claimers>,
    /// The typed handles of the start (plan mail-1b, ruling 14): the same table as the contexts, so that the
    /// `PackagePool` of `claimed_paths` gives the same handles as `PackageContext::pool`.
    peers: HandleTable,
}

/// The routes of now, as a function: `dev` replaces its backend, and with it the routers that hold its database.
pub type RoutesSource = Arc<dyn Fn() -> RustRoutes + Send + Sync>;

/// True when `path` is `declared` or lies below it (ruling 13).
pub(crate) fn belongs(path: &str, declared: &str) -> bool {
    path.strip_prefix(declared).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// One declared top-level path of a Rust package (ruling 13). An `exact` path (`PackageDecl::exact_paths`, ruling 62 of
/// plan mail-2) takes only itself; each other path takes itself and the paths below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredPath {
    /// The path, such as `/.well-known/caldav`.
    pub path: String,
    /// The package that declared it.
    pub package: String,
    /// True when the path takes only itself.
    pub exact: bool,
}

impl DeclaredPath {
    /// The declared top-level paths of `decl`, for the package `package`.
    #[must_use]
    pub fn of(package: &str, decl: &PackageDecl) -> Vec<DeclaredPath> {
        decl.top_level_paths
            .iter()
            .map(|path| DeclaredPath { path: (*path).to_string(), package: package.to_string(), exact: decl.exact_paths.contains(path) })
            .collect()
    }
}

/// True when the request `path` goes to the declared top-level path `declared`: an exact path takes only itself, and each
/// other path takes itself and the paths below it ([`belongs`]).
pub(crate) fn served_by(path: &str, declared: &str, exact: bool) -> bool {
    if exact { path == declared } else { belongs(path, declared) }
}

/// True when one request path can go to both paths: each path takes the paths below it unless it is exact. So an exact
/// path overlaps another path only when that path is equal to it, or takes the paths below it and lies above it.
pub(crate) fn overlaps_declared(a: &str, a_exact: bool, b: &str, b_exact: bool) -> bool {
    served_by(a, b, b_exact) || served_by(b, a, a_exact)
}

/// `path` with its dot segments removed (RFC 3986, section 5.2.4). A segment that is `.` or `..` after the decoding of
/// `%2e` (each case) is a dot segment; each other percent-escape stays as it is. `None` when a `..` goes above the root,
/// or when `path` does not start with `/`: such a request is not given to any package.
pub(crate) fn normalize_dot_segments(path: &str) -> Option<String> {
    let rest = path.strip_prefix('/')?;
    let mut out: Vec<&str> = Vec::new();
    let mut segments = rest.split('/').peekable();
    while let Some(segment) = segments.next() {
        let dots = dot_count(segment);
        if dots == 0 {
            out.push(segment);
            continue;
        }
        if dots == 2 {
            // A `..` above the root.
            out.pop()?;
        }
        // A dot segment at the end leaves the path with a trailing slash (`/a/b/..` is `/a/`).
        if segments.peek().is_none() {
            out.push("");
        }
    }
    Some(format!("/{}", out.join("/")))
}

/// 1 for a segment `.`, 2 for `..` (each dot may be `%2e` or `%2E`), and 0 for each other segment.
fn dot_count(segment: &str) -> usize {
    let mut rest = segment.as_bytes();
    let mut dots = 0;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix(b".") {
            rest = after;
        } else if rest.get(..3).is_some_and(|escape| escape.eq_ignore_ascii_case(b"%2e")) {
            rest = rest.get(3..).unwrap_or_default();
        } else {
            return 0;
        }
        dots += 1;
        if dots > 2 {
            return 0;
        }
    }
    dots
}

/// `request` with `path` (the normalized form of its path) in its URI and in its `OriginalUri`; the query stays. A
/// package that a request goes to never sees a dot segment.
///
/// # Errors
/// The request unchanged, when no URI can be made with `path`: the caller does not give it to a package.
pub(crate) fn with_path(mut request: Request, path: &str) -> Result<Request, Box<Request>> {
    if request.uri().path() == path {
        return Ok(request);
    }
    let Some(uri) = uri_with_path(request.uri(), path) else { return Err(Box::new(request)) };
    if let Some(original) = request.extensions_mut().get_mut::<axum::extract::OriginalUri>() {
        // The rebuild of the request URI passed, so this one fails only for parts that `OriginalUri` alone has. Then it
        // keeps the raw value: a package that reads `OriginalUri` (not the URI) can see dot segments in it.
        match uri_with_path(&original.0, path) {
            Some(normalized) => original.0 = normalized,
            None => tracing::debug!(
                event = "original_uri_kept",
                "the OriginalUri of a request keeps its raw path: no URI can be made with the normal path"
            ),
        }
    }
    *request.uri_mut() = uri;
    Ok(request)
}

/// `uri` with the path `path` and its own query.
fn uri_with_path(uri: &axum::http::Uri, path: &str) -> Option<axum::http::Uri> {
    let text = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_string(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(axum::http::uri::PathAndQuery::try_from(text).ok()?);
    axum::http::Uri::from_parts(parts).ok()
}

/// True when one of the paths belongs to the other.
pub(crate) fn overlaps(a: &str, b: &str) -> bool {
    overlaps_declared(a, false, b, false)
}

impl RustRoutes {
    /// The route of the package `name`, when it is a Rust package.
    #[must_use]
    pub fn package(&self, name: &str) -> Option<&RustRoute> {
        self.by_name.get(name)
    }

    /// The route of the declared top-level path that serves `path` (`served_by`).
    #[must_use]
    pub fn top_level(&self, path: &str) -> Option<&RustRoute> {
        self.by_name.get(self.top_level_owner(path)?)
    }

    /// The package whose declared top-level path serves `path` ([`served_by`]).
    fn top_level_owner(&self, path: &str) -> Option<&str> {
        self.top_level.iter().find(|declared| served_by(path, &declared.path, declared.exact)).map(|declared| declared.package.as_str())
    }

    /// The packages whose claims these routes serve.
    pub(crate) fn claimers(&self) -> &Arc<Claimers> {
        &self.claimers
    }

    /// The typed handles of the start that made these routes.
    pub(crate) fn peers(&self) -> &HandleTable {
        &self.peers
    }

    /// Each declared top-level path with the package that declared it.
    pub(crate) fn declared(&self) -> &[DeclaredPath] {
        &self.top_level
    }

    /// Sends `request` to `route`: a router gets it with its full path and with no parameter of an outer route
    /// (`crate::outer_route::without_outer_route`); an inactive package answers 503.
    pub async fn answer(route: &RustRoute, package: &str, request: Request) -> Response {
        match route {
            RustRoute::Active(router) => match router.clone().oneshot(crate::outer_route::without_outer_route(request)).await {
                Ok(response) => response,
                Err(never) => match never {},
            },
            RustRoute::Inactive { missing, restart_needed } => inactive_answer(package, missing, *restart_needed),
        }
    }

    /// These routes after an operation (plan 4c, ruling 7): each package of `installed` (with its declared top-level paths)
    /// is inactive with `restart_needed` until the next start, and each package of `removed` has no route and no claim. A
    /// package of `installed` claims no path until the next start (plan dav-1c, ruling 9).
    #[must_use]
    pub fn after_operation(&self, installed: &[(String, Vec<DeclaredPath>)], removed: &[String]) -> RustRoutes {
        let mut by_name: BTreeMap<String, RustRoute> =
            self.by_name.iter().filter(|(name, _)| !removed.contains(name)).map(|(name, route)| (name.clone(), route.clone())).collect();
        let mut top_level: Vec<DeclaredPath> =
            self.top_level.iter().filter(|declared| !removed.contains(&declared.package)).cloned().collect();
        for (name, paths) in installed {
            by_name.insert(name.clone(), RustRoute::Inactive { missing: Vec::new(), restart_needed: true });
            top_level.retain(|declared| &declared.package != name);
            top_level.extend(paths.iter().cloned());
        }
        let claimers: Claimers = self.claimers.iter().filter(|(name, _)| !removed.contains(name)).cloned().collect();
        RustRoutes { by_name: Arc::new(by_name), top_level: Arc::new(top_level), claimers: Arc::new(claimers), peers: self.peers.clone() }
    }

    /// These routes with the package `name` inactive with `restart_needed` (a package that an operation stopped). Its
    /// claims stay: a request that a claim admits gets 503 `package_inactive`.
    #[must_use]
    pub fn stopped(&self, name: &str) -> RustRoutes {
        let mut by_name: BTreeMap<String, RustRoute> = self.by_name.iter().map(|(key, route)| (key.clone(), route.clone())).collect();
        if by_name.contains_key(name) {
            by_name.insert(name.to_string(), RustRoute::Inactive { missing: Vec::new(), restart_needed: true });
        }
        RustRoutes {
            by_name: Arc::new(by_name),
            top_level: self.top_level.clone(),
            claimers: self.claimers.clone(),
            peers: self.peers.clone(),
        }
    }
}

/// The answer of an inactive package: 503 with the full keys that have no value, and `restartNeeded` for a package that
/// serves after the next start.
fn inactive_answer(package: &str, missing: &[String], restart_needed: bool) -> Response {
    let message = if restart_needed {
        format!("the package {package} is inactive: an operation changed it on the running server, and it serves after a restart")
    } else {
        format!("the package {package} is inactive: a required setting has no value")
    };
    let mut error = json!({ "code": "package_inactive", "message": message, "missing": missing });
    if restart_needed {
        error["restartNeeded"] = json!(true);
    }
    routes_http::error_answer(503, &error, None)
}

/// The claims of the top-level dispatch: the pool whose generation they follow, and their cache (plan dav-1c, ruling 8).
struct ClaimSource {
    pool: PoolSource,
    cache: ClaimCache,
}

/// What the fallback of the app router needs to answer a declared top-level path and a claimed path: the same rules as
/// the routes below `/api/<package>/` (the throttle, the rule of plain HTTP for a bearer, the headers of the answer).
#[derive(Clone)]
pub struct TopLevel {
    routes: RoutesSource,
    caller: Arc<dyn RouteCaller>,
    plain_http: PlainHttpPeers,
    /// `None`: no claim serves (`TopLevel::new` with no `with_claims`).
    claims: Option<Arc<ClaimSource>>,
}

impl TopLevel {
    /// The paths of `routes`, throttled by `caller` and judged by `plain_http`. No claim serves until `with_claims`.
    #[must_use]
    pub fn new(routes: RoutesSource, caller: Arc<dyn RouteCaller>, plain_http: PlainHttpPeers) -> TopLevel {
        TopLevel { routes, caller, plain_http, claims: None }
    }

    /// The routes with claims (ruling 8): each request reads the claims of the current generation of `pool`.
    #[must_use]
    pub fn with_claims(self, pool: PoolSource) -> TopLevel {
        TopLevel { claims: Some(Arc::new(ClaimSource { pool, cache: ClaimCache::default() })), ..self }
    }

    /// No Rust package: no path is declared.
    #[must_use]
    pub fn none() -> TopLevel {
        TopLevel::new(Arc::new(RustRoutes::default), Arc::new(NoCallers), PlainHttpPeers::loopback_only())
    }

    /// The answer for a request to a declared top-level path or to a claimed path that the claim admits, or the request
    /// itself for the web shell (ruling 10: the declared paths first, then the claims).
    ///
    /// # Errors
    /// The request (boxed: it is large), for the static site.
    pub async fn dispatch(&self, request: Request) -> Result<Response, Box<Request>> {
        let routes = (self.routes)();
        let request = match self.declared(&routes, request).await {
            Ok(response) => return Ok(response),
            Err(request) => *request,
        };
        self.claimed(&routes, request).await
    }

    /// The answer for a request to a declared top-level path, or the request itself. `dev` calls it before its native
    /// paths, and [`TopLevel::dispatch_claimed`] after them.
    ///
    /// # Errors
    /// The request, when no package declared its path.
    pub async fn dispatch_declared(&self, request: Request) -> Result<Response, Box<Request>> {
        self.declared(&(self.routes)(), request).await
    }

    /// The answer for a request to a claimed path that the claim admits, or the request itself. `dev` calls it after its
    /// native paths: a request path that ends with `.bundle` below a claimed path is the native client's.
    ///
    /// # Errors
    /// The request, when no claim admits it.
    pub async fn dispatch_claimed(&self, request: Request) -> Result<Response, Box<Request>> {
        self.claimed(&(self.routes)(), request).await
    }

    /// Whether [`TopLevel::dispatch`] gives `path` to a package: a declared top-level path, or a claim that admits the
    /// request. `dev` reads it before it answers a request of another site with a file of `public/` (G117): a path of a
    /// package answers as the package's, as in `serve`.
    #[must_use]
    pub fn owns(&self, method: &axum::http::Method, headers: &axum::http::HeaderMap, path: &str) -> bool {
        let routes = (self.routes)();
        let Some(path) = normalize_dot_segments(path) else { return false };
        if routes.top_level(&path).is_some() {
            return true;
        }
        let Some(claims) = &self.claims else { return false };
        let Some(table) = claims.cache.current(&routes, &claims.pool) else { return false };
        table.claim_of(&path).is_some_and(|claim| claim.admits(method, headers))
    }

    /// Step 1 of ruling 10: a declared top-level path that the normalized request path belongs to (ruling R-P7 b).
    async fn declared(&self, routes: &RustRoutes, request: Request) -> Result<Response, Box<Request>> {
        let Some(path) = normalize_dot_segments(request.uri().path()) else { return Err(Box::new(request)) };
        let (Some(route), Some(package)) = (routes.top_level(&path), routes.top_level_owner(&path)) else { return Err(Box::new(request)) };
        let request = with_path(request, &path)?;
        Ok(self.serve(route, package, request).await)
    }

    /// Step 2 of ruling 10: a claim whose path the normalized request path belongs to (ruling R-P7 b) and whose predicate
    /// admits the request. A request that no claim admits is not throttled here.
    async fn claimed(&self, routes: &RustRoutes, request: Request) -> Result<Response, Box<Request>> {
        let Some(claims) = &self.claims else { return Err(Box::new(request)) };
        let Some(table) = claims.cache.current(routes, &claims.pool) else { return Err(Box::new(request)) };
        let Some(path) = normalize_dot_segments(request.uri().path()) else { return Err(Box::new(request)) };
        let Some(claim) = table.claim_of(&path) else { return Err(Box::new(request)) };
        if !claim.admits(request.method(), request.headers()) {
            return Err(Box::new(request));
        }
        let Some(route) = routes.package(&claim.package) else { return Err(Box::new(request)) };
        let request = with_path(request, &path)?;
        Ok(self.serve(route, &claim.package, request).await)
    }

    /// The answer of `route` for `request`, after the throttle and the transport rule (`admit_request`). The request that
    /// the package gets has the client address of the server as an extension ([`ferrobase_js::ClientAddress`]).
    async fn serve(&self, route: &RustRoute, package: &str, mut request: Request) -> Response {
        let admitted = match request.extensions().get::<ConnectInfo<SocketAddr>>() {
            None => Err(Box::new(routes_http::refuse(500, "server_error", "the server could not answer this request"))),
            Some(ConnectInfo(peer)) => self.admitted(&request, peer.ip()),
        };
        let response = match admitted {
            // The package reads its body itself; a refusal leaves it unread, so the layer reads the rest for a while and the
            // connection closes after the answer (as for the routes of `/api/<package>`).
            Err(refusal) => {
                let clock: Arc<dyn ferrobase_data::Clock> = Arc::new(ferrobase_data::SystemClock);
                files_http::finish_unread(&clock, Some(request.into_body()), *refusal)
            }
            Ok(client) => {
                // The package reads the client address of the server; it does not compute one of its own.
                request.extensions_mut().insert(routes_http::client_of(client));
                RustRoutes::answer(route, package, request).await
            }
        };
        routes_http::finish(response).await
    }

    fn admitted(&self, request: &Request, peer: IpAddr) -> Result<IpAddr, Box<Response>> {
        routes_http::admit_request(self.caller.as_ref(), &self.plain_http, request.headers(), request.extensions(), peer)
    }
}

/// Whether a Rust package runs: it is active when each required setting and secret has a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Activity {
    /// Each required setting and secret has a value: the package runs.
    Active,
    /// A required setting or secret has no value: the package does not start.
    Inactive,
}

impl Activity {
    /// The word of the state in a log line, an op answer and a row of `package list`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Activity::Active => "active",
            Activity::Inactive => "inactive",
        }
    }
}

/// The state of one installed Rust package.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PackageState {
    /// The package.
    pub package: String,
    /// Whether the package runs.
    pub state: Activity,
    /// The full keys of the required settings and secrets that have no value.
    pub missing: Vec<String>,
}

impl PackageState {
    fn of(package: &PackageName, missing: Vec<String>) -> PackageState {
        let state = if missing.is_empty() { Activity::Active } else { Activity::Inactive };
        PackageState { package: package.to_string(), state, missing }
    }
}

/// What runs of the Rust packages of one app.
pub struct RustRunning {
    /// The state of each installed Rust package, in dependency order.
    pub states: Vec<PackageState>,
    /// The routers.
    pub routes: RustRoutes,
    /// The handles of the started packages. A handle is `Send` and not `Sync`; the lock makes this value `Sync`, so that a
    /// reference to a backend that holds it can cross an `await` (the dev session does so). It is taken one time, at the stop.
    handles: Mutex<Vec<(PackageName, PackageHandle)>>,
    /// The functions of the started packages, in the table that the call service reads.
    functions: RustFunctions,
    /// The channels of the started packages, in the table that the channel service reads.
    channels: RustChannels,
    /// The started packages, in the table that the offboard source reads.
    started: StartedPackages,
    /// The typed handles of the started packages (plan mail-1b, ruling 14), shared by each context of this start. The
    /// entry of a package goes out before its services stop.
    peers: HandleTable,
    /// The write guards of the database (plan dav-4, Task 3c): the guard of a package goes out before its services stop.
    guards: WriteGuards,
    /// The listeners of an org of a shard, by full name (plan 9-1, ruling 19); empty for `serve`.
    pub doors: ListenerDoors,
    /// The triggers of the `yjs` fields of the packages: a package that stops has none.
    yjs_triggers: RustYjsTriggers,
}

/// The listeners of the started packages of an org of a shard, by full name (`<package>.<name>`, plan 9-1, ruling 19):
/// the sender of the channel source of each one and its declared kind. The shard sends each connection of its listener
/// socket through it. When the listener stops, its source drops, and a send fails.
#[derive(Clone, Default)]
pub struct ListenerDoors(Arc<BTreeMap<String, ListenerDoor>>);

/// One listener of an org of a shard: the sender of its channel source and the TLS kind that its package declares.
#[derive(Clone)]
pub struct ListenerDoor {
    /// The sender of the channel source.
    pub sender: tokio::sync::mpsc::Sender<Accepted>,
    /// The declared kind: the shard gives an `Implicit` listener only a connection whose TLS the front ended, and a
    /// `None` or `StartTls` listener only a plain one (plan 9-1, the Task 8 ruling I1).
    pub tls: ListenerTls,
}

impl ListenerDoors {
    /// The listener `full` (`<package>.<name>`), when a started package serves it.
    #[must_use]
    pub fn get(&self, full: &str) -> Option<&ListenerDoor> {
        self.0.get(full)
    }
}

/// The connections that wait for the accept of one listener of an org of a shard.
const DOOR_CAPACITY: usize = 64;

impl RustRunning {
    /// The value of a start that failed, only to stop the packages that started before the failure.
    fn stopping(
        handles: Vec<(PackageName, PackageHandle)>,
        functions: RustFunctions,
        channels: RustChannels,
        started: StartedPackages,
        peers: HandleTable,
        guards: WriteGuards,
    ) -> RustRunning {
        RustRunning {
            states: Vec::new(),
            routes: RustRoutes::default(),
            handles: Mutex::new(handles),
            functions,
            channels,
            started,
            peers,
            guards,
            doors: ListenerDoors::default(),
            yjs_triggers: RustYjsTriggers::default(),
        }
    }

    /// Stops the services of the package `name` (plan 4c, ruling 7: a live uninstall stops them before the backup) and
    /// logs `package_stopped`. False when the package has no started services. A package that stopped has no function and
    /// no channel for a new request: a call of it is `unknown_function`, and a new `chsub` of its channel is
    /// `unknown_channel`. An open subscription of its channel ends with `chclosed` and `channel_changed` (ruling AF of plan
    /// 2d-2, through `RustChannels::remove`).
    pub async fn stop_one(&self, name: &PackageName) -> bool {
        let handle = {
            let mut handles = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(index) = handles.iter().position(|(package, _)| package == name) else { return false };
            handles.remove(index).1
        };
        self.functions.remove(name.as_str());
        self.channels.remove(name.as_str());
        self.yjs_triggers.stopped(name.as_str());
        // A user delete runs no offboard step of a package that stops.
        self.started.remove(name);
        // No other package gets a handle of a package that stops.
        self.peers.remove(name.as_str());
        // No write runs the guard of a package that stops.
        self.guards.remove(name);
        handle.stop().await;
        tracing::info!(event = "package_stopped", package = %name, "package_stopped: the services of the package {name} ended");
        true
    }

    /// Stops each handle that is not stopped yet, in reverse order.
    pub async fn stop(&self) {
        let handles = std::mem::take(&mut *self.handles.lock().unwrap_or_else(PoisonError::into_inner));
        for (package, handle) in handles.into_iter().rev() {
            self.functions.remove(package.as_str());
            self.channels.remove(package.as_str());
            self.yjs_triggers.stopped(package.as_str());
            self.started.remove(&package);
            self.peers.remove(package.as_str());
            self.guards.remove(&package);
            handle.stop().await;
            tracing::info!(event = "package_stopped", package = %package, "package_stopped: the services of the package {package} ended");
        }
    }
}

/// Checks the top-level paths of the installed Rust packages (ruling 13).
///
/// # Errors
/// `path_conflict` with the two paths and their owners.
pub fn check_paths(app: &App) -> anyhow::Result<()> {
    let mut taken: Vec<(&str, &str, bool)> = CORE_PATH_PREFIXES.iter().map(|prefix| (*prefix, "the core", false)).collect();
    for package in app.packages.iter().filter_map(|package| package.rust()) {
        let decl = package.decl();
        for path in decl.top_level_paths {
            let exact = decl.exact_paths.contains(path);
            if is_refused_path(path) || is_bundle_path(path) {
                bail!(
                    "path_conflict: the path {path} of the package {} is a path that `dev` answers for the native client of React Native",
                    decl.name
                );
            }
            if let Some((other, owner, _)) =
                taken.iter().find(|(other, _, other_exact)| overlaps_declared(path, exact, other, *other_exact))
            {
                bail!(
                    "path_conflict: the path {path} of the package {} and the path {other} of {owner} overlap: a path and each path below it belong to one owner",
                    decl.name
                );
            }
            taken.push((path, decl.name, exact));
        }
    }
    Ok(())
}

/// What a required key is: a setting of the layers or a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// A setting: a value of the layers (the process env, the `.env` file, the configuration file, `package.json`).
    Setting,
    /// A secret: the env, the `.env` file or the stored value.
    Secret,
}

/// The full keys of the required keys of `decl` that have no value, in the order of the declaration. `has_value` answers
/// for one full key.
///
/// # Errors
/// The error of `has_value`.
pub fn missing_keys(decl: &PackageDecl, mut has_value: impl FnMut(&str, KeyKind) -> anyhow::Result<bool>) -> anyhow::Result<Vec<String>> {
    let mut missing = Vec::new();
    for key in decl.required {
        let kind = if decl.secrets.iter().any(|secret| secret.key == *key) { KeyKind::Secret } else { KeyKind::Setting };
        let full = full_key(decl.name, key);
        if !has_value(&full, kind)? {
            missing.push(full);
        }
    }
    Ok(missing)
}

/// What `start_rust_packages` needs.
pub struct RustStart<'a> {
    /// The app.
    pub app: &'a App,
    /// The layers of the settings.
    pub layers: &'a Layers,
    /// The registry with the keys of the packages.
    pub registry: &'a Registry,
    /// The auth service: its stored secrets.
    pub auth: &'a Arc<Auth>,
    /// The open database.
    pub database: &'a Arc<Database>,
    /// The pool of the server code, as a function.
    pub pool: PoolSource,
    /// The resolved settings.
    pub config: &'a PackageConfig,
    /// The secrets of the packages.
    pub secrets: Arc<dyn PackageSecrets>,
    /// The bound sockets of the listeners of each package, by package and short name, with the mode of each.
    pub listeners: Sockets,
    /// The server code of the data handles of the packages, read at each write (plan dav-1b, ruling 4). In `serve` it is
    /// `pinned_code` of the live generation, so that a write names the generation of its code.
    pub code: CodeSource,
    /// The files service, for `PackageContext::files` (spec 8.3).
    pub files: Option<Arc<Files>>,
    /// The TLS service, `None` when `tls.mode` is off (and in `dev`, ruling 22). A listener with a TLS mode gets a
    /// `MailTls` over its resolver, and each active package gets the names handle (`PackageContext::tls`).
    pub tls: Option<Arc<Tls>>,
    /// The one push service of the backend (the `PushService`), for `PackageContext::push` (plan mail-1b, ruling 10): a
    /// package's send is in the same budget as a send of server code. `None` gives each context no push handle.
    pub push: Option<Arc<dyn AppPush>>,
    /// The throttle of the new connections of each bound listener: class L of the auth throttle (ruling 9).
    pub throttle: Arc<dyn ConnThrottle>,
    /// The table of the functions that a client calls: each package that starts adds its functions to it.
    pub functions: RustFunctions,
    /// The table of the channels that a client subscribes to: each package that starts adds its channels to it.
    pub channels: RustChannels,
    /// The table of the started packages that the offboard source of the backend reads: each package that starts adds
    /// itself with its scope, so a user delete runs its offboard steps (plan offboard, F11).
    pub started: StartedPackages,
    /// The publish of a Rust package (`PackageContext::channels`): the delivery to the hub.
    pub publisher: Arc<dyn ChannelPublisher>,
    /// The one convert service of the process or of the dev session: each package gets this handle, never a new service
    /// (`PackageContext::convert`).
    pub convert: Arc<Convert>,
    /// The org gate of the backend (ruling 24 of plan mail-2): each package of this start gets a clone of it, so the
    /// background calls of the org run one at a time. It is made one time for each backend, never here.
    pub convert_background: BackgroundGate,
    /// The supervisor of an org of a shard (plan 9-1, rulings 19, 20 and 22); `None` for `serve` and `dev`. With a
    /// supervisor, each context sends its events to it, and each listener that an active package declares is a bound
    /// listener with a channel source and no socket ([`RustRunning::doors`]); `listeners` is then empty.
    pub supervised: Option<Arc<dyn Supervisor>>,
    /// The `yjs` documents of the packages and their triggers.
    pub yjs: RustYjs,
}

/// What `PackageContext::yjs` and the triggers of the packages need. The default gives each context no service.
#[derive(Default)]
pub struct RustYjs {
    /// The service over the rooms of the hub.
    pub service: Option<Arc<dyn AppYjs>>,
    /// The table of the triggers, declared before the start.
    pub triggers: RustYjsTriggers,
}

/// At its drop, turns off the triggers of `names`: the packages that did not start, or each package when the start
/// fails. A job that waits for one then ends.
struct UnstartedTriggers {
    triggers: RustYjsTriggers,
    names: Vec<String>,
}

impl Drop for UnstartedTriggers {
    fn drop(&mut self) {
        for name in &self.names {
            self.triggers.off(name);
        }
    }
}

/// Server code with the generation of the writer that it belongs to: its `pinned` gives both (plan dav-1b, ruling
/// T7-code), as `LiveCode` of the hub does, so the writer refuses the write after another generation is installed.
struct PinnedCode {
    code: Arc<dyn ServerCode>,
    generation: u64,
}

impl ServerCode for PinnedCode {
    fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        self.code.session(ops)
    }

    fn guard(
        &self,
        session: &mut dyn HookSession,
        user: &User,
        origin: &ferrobase_data::Origin,
        ops: &[Op],
        old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        self.code.guard(session, user, origin, ops, old)
    }

    fn pinned(&self) -> Option<(Arc<dyn ServerCode>, u64)> {
        Some((self.code.clone(), self.generation))
    }

    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        self.code.seat_session()
    }

    fn offboard_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        self.code.offboard_session()
    }
}

/// The code source of the data handles: at each call, the server code and the writer generation that `read` gives (one
/// generation, read one time), as code whose `pinned` names that generation. `None` when `read` gives none.
pub(crate) fn pinned_code(read: impl Fn() -> Option<(Arc<dyn ServerCode>, u64)> + Send + Sync + 'static) -> CodeSource {
    Arc::new(move || read().map(|(code, generation)| Arc::new(PinnedCode { code, generation }) as Arc<dyn ServerCode>))
}

/// The entry source of the package of `decl` (plan dav-1b, ruling 9 (b)): at each call, the identity, the generation and
/// the access of the pool that `pool` gives, and a reader of the values of the data registries that `decl` declares in that
/// same pool. The registries are read only when the reader is called. `None` with no pool.
///
/// The reader reads the registrations of the pool's current generation, so the values can be newer than the generation of
/// the key when a swap runs between the two reads. This is safe: a swap keeps the access of the pool (it refuses a change of
/// the peers), and the next check sees the newer generation and computes the set again. The values are never older than
/// the key, so a withdrawn entry does not stay in the set of a later generation.
fn entry_source(pool: PoolSource, decl: &'static PackageDecl) -> EntrySource {
    Arc::new(move || {
        let pool = pool()?;
        let (generation, access) = (pool.generation().0, pool.access());
        let owner: EntryOwner = Arc::downgrade(&pool) as EntryOwner;
        let values: EntryReader = Arc::new(move || decl_values(decl.registries, |name| pool.registry_data(name)));
        Some(EntryValues { owner, generation, access, values })
    })
}

/// The settings of the package of `decl` as its context gets them: each declared key with its resolved value.
fn settings_of(decl: &PackageDecl, package: &PackageName, config: &PackageConfig) -> BTreeMap<String, Option<serde_json::Value>> {
    decl.config.iter().map(|key| (key.key.to_owned(), config.get(package, key.key).flatten().cloned())).collect()
}

/// The default name of the TLS listeners of a package (ruling 12): its first static name, else the first name of the TLS
/// service (the first of `tls.domains`). `None` when there is no name at all.
fn default_name(own: &[String], domains: &[String]) -> Option<String> {
    own.first().or_else(|| domains.first()).map(|name| name.to_ascii_lowercase())
}

/// The static TLS names of each active Rust package (ruling 13), called with the settings that its context gets. An
/// inactive package gives none. `tls_service::start_tls` adds them to the names of `tls.domains` (ruling 14).
#[must_use]
pub fn static_tls_names(app: &App, config: &PackageConfig, states: &[PackageState]) -> Vec<(PackageName, Vec<String>)> {
    let mut names = Vec::new();
    for package in &app.packages {
        let Some(rust) = package.rust() else { continue };
        let active = states.iter().any(|state| state.package == package.name.to_string() && state.state == Activity::Active);
        if !active {
            continue;
        }
        let own = rust.tls_names(&settings_of(rust.decl(), &package.name, config));
        if !own.is_empty() {
            names.push((package.name.clone(), own));
        }
    }
    names
}

/// The two kinds of listener that a context holds: a listener with no TLS mode gives its one socket (`take_listener`); a
/// listener with a TLS mode gives a [`BoundListener`] (`take_bound`) in every form, the `/plain` form too (mode `Plain`, no
/// `MailTls`). The decl decides, not the form of the bind.
type Split = (BTreeMap<String, TcpListener>, BTreeMap<String, BoundListener>);

/// What each bound listener of one package gets: the TLS of its mode (`None` when TLS is off) and the throttle.
struct BoundParts<'a> {
    tls: Option<&'a MailTls>,
    throttle: &'a Arc<dyn ConnThrottle>,
}

fn split_listeners(
    decl: &PackageDecl,
    sockets: BTreeMap<String, (Vec<TcpListener>, TlsMode)>,
    parts: &BoundParts<'_>,
) -> anyhow::Result<Split> {
    let (mut plain, mut bound) = (BTreeMap::new(), BTreeMap::new());
    for (name, (mut owned, mode)) in sockets {
        let Some(listener) = decl.listeners.iter().find(|listener| listener.name == name) else {
            bail!("listener_unknown: the package {} declares no listener {name}", decl.name);
        };
        if listener.tls == ListenerTls::None {
            let (Some(socket), true, TlsMode::Plain) = (owned.pop(), owned.is_empty(), mode) else {
                bail!("listener_bind: the listener {}.{name} has no TLS mode: it takes one plain socket", decl.name);
            };
            plain.insert(name, socket);
            continue;
        }
        // A bind in a TLS form needs the TLS service (`check_binds` refuses it with TLS off); the `/plain` form gets no TLS.
        let tls = match (mode, parts.tls) {
            (TlsMode::Plain, _) => None,
            (_, Some(tls)) => Some(tls.clone()),
            (_, None) => bail!("listener_needs_tls: the listener {}.{name} is bound in a TLS form, and tls.mode is off", decl.name),
        };
        bound.insert(name, BoundListener { sockets: owned, accepts: Vec::new(), mode, tls, throttle: Arc::clone(parts.throttle) });
    }
    Ok((plain, bound))
}

/// The listeners of the package of `decl` in an org of a shard (plan 9-1, rulings 19 and 20): each declared listener is a
/// bound listener in the mode `Plain` with one channel source and no socket (TLS, when there is TLS, ends at the
/// supervisor in front of it), and the senders of the sources by full name, with the declared kind of each. The local
/// address of a source is the declared port on the unspecified address: the shard has no address of its own for it.
fn fronted_listeners(decl: &PackageDecl, throttle: &Arc<dyn ConnThrottle>) -> (BTreeMap<String, BoundListener>, Vec<Door>) {
    let (mut bound, mut doors) = (BTreeMap::new(), Vec::new());
    for listener in decl.listeners {
        let local = SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, listener.port));
        let (sender, source) = ChannelAccept::channel(local, DOOR_CAPACITY);
        let accepts: Vec<Box<dyn Accept>> = vec![Box::new(source)];
        bound.insert(
            listener.name.to_string(),
            BoundListener { sockets: Vec::new(), accepts, mode: TlsMode::Plain, tls: None, throttle: Arc::clone(throttle) },
        );
        doors.push(Door {
            short: listener.name.to_string(),
            full: format!("{}.{}", decl.name, listener.name),
            door: ListenerDoor { sender, tls: listener.tls },
        });
    }
    (bound, doors)
}

/// The channel source of one listener of an org of a shard, before its package starts.
struct Door {
    /// The short name of the listener.
    short: String,
    /// The full name, `<package>.<name>`.
    full: String,
    door: ListenerDoor,
}

/// The `MailTls` of the listeners of the package of `decl` (rulings 11 and 12), `None` when TLS is off.
fn mail_tls_of(tls: Option<&Arc<Tls>>, own: &[String], package: &PackageName) -> anyhow::Result<Option<MailTls>> {
    let Some(tls) = tls else { return Ok(None) };
    let resolver = tls.resolver();
    let Some(name) = default_name(own, &resolver.names()) else {
        bail!("listener_needs_tls: the TLS service of the package {package} has no name");
    };
    MailTls::new(resolver, &name).map(Some).map_err(|error| anyhow::anyhow!("the TLS of the listeners of {package}: {error}"))
}

/// The full keys of the required keys of `decl` that have no value now.
fn missing_of(decl: &PackageDecl, layers: &Layers, registry: &Registry, auth: &Arc<Auth>) -> anyhow::Result<Vec<String>> {
    missing_keys(decl, |key, kind| match kind {
        KeyKind::Setting => Ok(layers.raw(registry, key).is_some()),
        // The text of the error of the store is dropped: only its code goes on, as for a secret of server code.
        KeyKind::Secret => auth
            .secrets()
            .get(auth, key)
            .map(|found| found.is_some())
            .map_err(|error| anyhow::anyhow!("the secret {key} cannot be read ({})", error.code)),
    })
}

/// The state of each installed Rust package, in dependency order, with no log line: the binds of the listeners need it
/// before the packages start (`start_rust_packages` decides again, from the same values).
///
/// # Errors
/// A stored secret that cannot be read.
pub fn package_states(app: &App, layers: &Layers, registry: &Registry, auth: &Arc<Auth>) -> anyhow::Result<Vec<PackageState>> {
    let mut states = Vec::new();
    for package in &app.packages {
        let Some(rust) = package.rust() else { continue };
        states.push(PackageState::of(&package.name, missing_of(rust.decl(), layers, registry, auth)?));
    }
    Ok(states)
}

/// Decides the state of each installed Rust package, builds the routers of the active ones and starts them (rulings 16, 17).
///
/// # Errors
/// `package_start_failed`: a package that is active did not start. The packages that started are stopped.
pub async fn start_rust_packages(start: RustStart<'_>) -> anyhow::Result<RustRunning> {
    let RustStart {
        app,
        layers,
        registry,
        auth,
        database,
        pool,
        config,
        secrets,
        mut listeners,
        code,
        files,
        tls,
        push,
        throttle,
        functions,
        channels,
        started,
        publisher,
        convert,
        convert_background,
        supervised,
        yjs,
    } = start;
    let names = app.packages.iter().map(|package| package.name.to_string()).collect();
    let mut unstarted = UnstartedTriggers { triggers: yjs.triggers.clone(), names };
    let mut doors = BTreeMap::new();
    let access = Arc::new(app.access()?);
    // Plan 9-3, Q9: the name that the DNS proof of a custom name points to, which only the supervisor sets.
    let verify_name = match layers.raw(registry, crate::serve_settings::VERIFY_NAME_KEY) {
        Some((Raw::Texts(texts), _)) => texts.into_iter().next(),
        _ => None,
    };
    // The names of the functions and the channels are checked before any package starts (rulings 17 and 20 of plan 2d-2),
    // for each installed package, active or not: a wrong name or option stops the start with nothing to stop.
    let mut declared: BTreeMap<PackageName, Vec<RustFunction>> = BTreeMap::new();
    let mut declared_channels: BTreeMap<PackageName, Vec<RustChannel>> = BTreeMap::new();
    for package in &app.packages {
        let Some(rust) = package.rust() else { continue };
        let list = rust.functions();
        check_functions(rust.decl().name, &list).map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
        declared.insert(package.name.clone(), list);
        let list = rust.channels();
        check_channels(rust.decl().name, &list, &app.schema, &access)
            .map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
        declared_channels.insert(package.name.clone(), list);
    }
    let mut states = Vec::new();
    let mut by_name = BTreeMap::new();
    let mut top_level = Vec::new();
    let mut claimers: Claimers = Vec::new();
    let mut handles: Vec<(PackageName, PackageHandle)> = Vec::new();
    // Ruling 14: an entry only for a package that started; an inactive package and one that failed have none.
    let peers = HandleTable::default();
    // The guard of a package is in the table of the database only while the package runs (plan dav-4, Task 3c).
    let guards = database.write_guards().clone();
    // Each state is decided before any package starts: a stored secret that cannot be read then stops the start with no
    // package to stop. Each state is kept with its package, so no path between two starts can miss a state and return
    // with no stop of the started packages (final wave of mail-1b, item R34).
    let mut decided = Vec::new();
    for package in &app.packages {
        if let Some(rust) = package.rust() {
            decided.push((package, rust, PackageState::of(&package.name, missing_of(rust.decl(), layers, registry, auth)?)));
        }
    }
    for (package, rust, state) in decided {
        let decl = rust.decl();
        // Active or inactive: the claim of an inactive package answers 503 `package_inactive` (ruling 9).
        claimers.push((package.name.to_string(), rust.clone()));
        tracing::info!(
            event = "package_state",
            package = %package.name,
            state = state.state.as_str(),
            missing = ?state.missing,
            "package_state: the package {} is {}{}",
            package.name,
            state.state.as_str(),
            if state.missing.is_empty() { String::new() } else { format!("; no value for {}", state.missing.join(", ")) }
        );
        top_level.extend(DeclaredPath::of(&package.name.to_string(), decl));
        if state.missing.is_empty() {
            let scope = PackageScope {
                package: package.name.clone(),
                private_tables: decl.private_tables.iter().map(|table| table.to_ascii_lowercase()).collect::<BTreeSet<_>>(),
                access: access.clone(),
            };
            let settings = settings_of(decl, &package.name, config);
            let sockets = listeners.remove(&package.name).unwrap_or_default();
            // A `MailTls` only for a package that has a listener in a TLS mode: its default name is the package's first
            // static name (ruling 12), from the same settings as the names that the TLS service serves.
            let needs_tls = sockets.values().any(|(_, mode)| *mode != TlsMode::Plain);
            let mail = if needs_tls { mail_tls_of(tls.as_ref(), &rust.tls_names(&settings), &package.name) } else { Ok(None) };
            let split = mail.and_then(|mail| split_listeners(decl, sockets, &BoundParts { tls: mail.as_ref(), throttle: &throttle }));
            let (plain, bound) = match split {
                Ok(split) => split,
                Err(error) => {
                    RustRunning::stopping(handles, functions, channels, started, peers, guards).stop().await;
                    return Err(error);
                }
            };
            // An org of a shard binds no socket: `listeners` is empty, and each declared listener gets a channel source.
            let (bound, package_doors) = match &supervised {
                Some(_) => fronted_listeners(decl, &throttle),
                None => (bound, Vec::new()),
            };
            let own_channels = declared_channels.remove(&package.name).unwrap_or_default();
            // The seal handle and the offboard steps write in the same scope as the package's database handle.
            let seal = PackageSeal::new(package.name.clone(), auth.clone(), database.clone(), scope.clone());
            let offboard_scope = Arc::new(scope.clone());
            let context = PackageContext::new(
                package.name.clone(),
                PackageDb::new(database.clone(), scope),
                pool.clone(),
                settings,
                secrets.clone(),
                plain,
            )
            .with_auth(PackageAuth::new(auth.clone()))
            .with_seal(seal)
            .with_mac(PackageMac::new(package.name.clone(), auth.clone()))
            .with_users(PackageUsers::new(package.name.clone(), auth.clone()))
            .with_follow(database.clone())
            .with_handles(peers.clone())
            .with_data(DataParts {
                database: database.clone(),
                access: access.clone(),
                code: code.clone(),
                entries: entry_source(pool.clone(), decl),
                files: files.clone(),
            })
            .with_bound(bound)
            .with_channels(PackageChannels::new(package.name.clone(), publisher.clone(), &own_channels))
            .with_convert(PackageConvert::new(convert.clone(), convert_background.clone()))
            .with_verify_name(verify_name.clone());
            let context = match &tls {
                Some(tls) => context.with_tls(PackageTls::new(package.name.clone(), Arc::clone(tls))),
                None => context,
            };
            // Each context holds the same service: a second one would split the budget of `push.sendsPerMinute`.
            let context = match &push {
                Some(push) => context.with_push(PackagePush::new(Arc::clone(push))),
                None => context,
            };
            let context = match &supervised {
                Some(supervisor) => context.with_supervisor(Arc::clone(supervisor)),
                None => context,
            };
            let context = match &yjs.service {
                Some(service) => {
                    let key = Arc::new(MasterTokenKey::of(auth));
                    context.with_yjs(YjsServices { service: Arc::clone(service), key })
                }
                None => context,
            };
            let cx = Arc::new(context);
            let router = rust.router(&cx);
            match rust.start(cx.clone()).await {
                Ok(handle) => {
                    // In an org of a shard, a declared listener that the package did not take as a bound listener is one
                    // that the shard cannot serve (it took the plain socket of `take_listener`, which a shard never gives):
                    // the open is refused (plan 9-1, ruling 20).
                    let untaken: Vec<&str> =
                        package_doors.iter().filter(|door| cx.take_bound(&door.short).is_some()).map(|door| door.full.as_str()).collect();
                    if !untaken.is_empty() {
                        let message = format!(
                            "the package {} does not serve its listener {} as a bound listener, and an org of a shard has no socket of its own",
                            package.name,
                            untaken.join(", ")
                        );
                        handles.push((package.name.clone(), handle));
                        RustRunning::stopping(handles, functions, channels, started, peers, guards).stop().await;
                        return Err(crate::StartRefusal::new("listener_in_shard", message).into());
                    }
                    doors.extend(package_doors.into_iter().map(|door| (door.full, door.door)));
                    by_name.insert(package.name.to_string(), RustRoute::Active(router));
                    handles.push((package.name.clone(), handle));
                    peers.insert(package.name.as_str(), rust.handles(&cx));
                    // Only an active package that started has functions: a call of another is `unknown_function`.
                    functions.install(&package.name, &cx, declared.remove(&package.name).unwrap_or_default());
                    // The same for channels: a channel of a package that is not active is `unknown_channel`.
                    channels.install(&package.name, &cx, own_channels);
                    // The same for triggers.
                    yjs.triggers.install(package.name.as_str(), &cx);
                    // The same for the offboard steps: a user delete runs none of a package that is not active.
                    started.add(&package.name, offboard_scope);
                    // The same for the write guard: a write runs none of a package that is not active.
                    if let Some(guard) = rust.guard(&cx) {
                        guards.add(&package.name, Arc::new(PackageGuard::new(cx.clone(), guard)));
                    }
                }
                Err(error) => {
                    RustRunning::stopping(handles, functions, channels, started, peers, guards).stop().await;
                    return Err(anyhow::anyhow!("package_start_failed: the package {} did not start: {error}", package.name));
                }
            }
        } else {
            by_name.insert(package.name.to_string(), RustRoute::Inactive { missing: state.missing.clone(), restart_needed: false });
        }
        states.push(state);
    }
    let routes =
        RustRoutes { by_name: Arc::new(by_name), top_level: Arc::new(top_level), claimers: Arc::new(claimers), peers: peers.clone() };
    // Only a package that did not start is off now.
    unstarted.names.retain(|name| !handles.iter().any(|(package, _)| package.as_str() == name));
    Ok(RustRunning {
        states,
        routes,
        handles: Mutex::new(handles),
        functions,
        channels,
        started,
        peers,
        guards,
        doors: ListenerDoors(Arc::new(doors)),
        yjs_triggers: yjs.triggers,
    })
}

/// The state of each Rust row of `rows`, computed with no server (ruling 23): the process env, the `.env` file and the
/// configuration file of `data`, and the keys of the stored secrets (never their values). A package that this binary does
/// not hold has no state.
///
/// # Errors
/// The layers do not read, or the stored secrets cannot be listed.
pub fn offline_states(data: &std::path::Path, rust: &[&str]) -> anyhow::Result<Vec<PackageState>> {
    let available = crate::rust_packages::compiled_in()?;
    let decls: Vec<&'static PackageDecl> = rust.iter().filter_map(|name| available.find(name)).map(|package| package.decl()).collect();
    if decls.is_empty() {
        return Ok(Vec::new());
    }
    let mut registry = crate::serve_settings::registry()?;
    for decl in &decls {
        let keys: Vec<ferrobase_config::PackageKey> = decl
            .config
            .iter()
            .map(|key| ferrobase_config::PackageKey { key: key.key.to_owned(), secret: false })
            .chain(decl.secrets.iter().map(|key| ferrobase_config::PackageKey { key: key.key.to_owned(), secret: true }))
            .collect();
        registry.add_package_keys(decl.name, &keys)?;
    }
    let start = crate::AuthStart { flags: Vec::new(), set: Vec::new(), env_file: None, config: None, no_config: false };
    let layers = crate::serve_settings::layers(data, None, None, &start)?;
    let secret_keys: Vec<String> = registry.secret_keys().map(String::from).collect();
    let stored: BTreeSet<String> = ferrobase_auth::config_secrets::list_offline_for(data, &secret_keys)
        .map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))
        .context("cannot list the stored secrets")?
        .into_iter()
        .filter(|view| view.source.is_some())
        .map(|view| view.key)
        .collect();
    let mut states = Vec::new();
    for decl in decls {
        let missing = missing_keys(decl, |key, kind| match kind {
            KeyKind::Setting => Ok(layers.raw(&registry, key).is_some()),
            KeyKind::Secret => Ok(layers.secret_source(&registry, key).is_some() || stored.contains(key)),
        })?;
        states.push(PackageState::of(&PackageName::parse(decl.name)?, missing));
    }
    Ok(states)
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex};

    use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
    use ferrobase_config::{Layers, Registry};
    use ferrobase_data::PackageName;
    use ferrobase_data::schema::Schema;
    use ferrobase_js::{Bundle, Pool, PoolSettings};
    use ferrobase_js::{PackageConfig, PackageSecretError, PackageSecrets};
    use ferrobase_packages::rust::{CapabilitiesDecl, PackageDecl};
    use ferrobase_packages::rust_package::{
        PackageContext, PackageError, PackageFuture, PackageHandle, PackagePool, RustPackage, RustPackages,
    };
    use ferrobase_packages::shared_path::{SharedPath, SharedPredicate};
    use serde_json::json;

    use std::future::IntoFuture as _;
    use std::net::{IpAddr, SocketAddr};

    use axum::extract::Request;
    use axum::response::IntoResponse as _;
    use ferrobase_auth::http::PlainHttpPeers;

    use ferrobase_listen::{ConnThrottle, TlsMode};
    use ferrobase_packages::rust::{ListenerDecl, ListenerTls};
    use ferrobase_tls::service::{Mode, Tls, TlsConfig, TlsGuard};

    use ferrobase_convert::service::{BackgroundGate, Convert, ConvertSettings, WorkerCommand};

    use super::RustFunctions;
    use super::{
        Activity, DeclaredPath, RoutesSource, RustRoute, RustRoutes, RustRunning, RustStart, TopLevel, check_paths, default_name,
        normalize_dot_segments, start_rust_packages,
    };
    use super::{ChannelPublisher, RustChannels};
    use crate::app::App;
    use crate::routes_http::{self, CallerRefusal, RouteCaller};

    const fn decl(name: &'static str, paths: &'static [&'static str]) -> PackageDecl {
        PackageDecl {
            name,
            version: "0.0.1",
            crate_name: "test-crate",
            description: "A package for the tests of the paths",
            peer_versions: &[],
            schema: None,
            migrations: &[],
            private_tables: &[],
            registries: &[],
            config: &[],
            secrets: &[],
            required: &[],
            listeners: &[],
            top_level_paths: paths,
            exact_paths: &[],
            capabilities: CapabilitiesDecl { fetch: &[], sql: false },
            has_seed: false,
            client: None,
            wrapped_tables: &[],
            audit: &[],
        }
    }

    /// `decl` with the paths `exact` taken as exact paths.
    const fn decl_exact(name: &'static str, paths: &'static [&'static str], exact: &'static [&'static str]) -> PackageDecl {
        PackageDecl { exact_paths: exact, ..decl(name, paths) }
    }

    /// A publisher with no hub: the tests of this module publish nothing.
    struct NoPublisher;

    impl ChannelPublisher for NoPublisher {
        fn publish(&self, _channel: &str, _key: Option<&str>, _data: serde_json::Value) {}

        fn max_message_bytes(&self) -> usize {
            ferrobase_js::channels::MAX_CHANNEL_MESSAGE_BYTES
        }
    }

    struct Stub(&'static PackageDecl);

    impl RustPackage for Stub {
        fn decl(&self) -> &'static PackageDecl {
            self.0
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            Box::pin(async { Ok(PackageHandle::none()) })
        }
    }

    /// The app that installs the packages `decls`, each with its paths.
    async fn app_with(decls: &[&'static PackageDecl]) -> (tempfile::TempDir, App) {
        app_of(decls.iter().map(|decl| Arc::new(Stub(decl)) as Arc<dyn RustPackage>).collect()).await
    }

    /// The app that installs `packages`.
    async fn app_of(packages: Vec<Arc<dyn RustPackage>>) -> (tempfile::TempDir, App) {
        let dir = ferrobase_testlog::private_tempdir();
        let names: Vec<&str> = packages.iter().map(|package| package.decl().name).collect();
        std::fs::write(dir.path().join("package.json"), json!({"ferrobase": {"packages": names}}).to_string()).unwrap();
        // No data directory: no operator rows.
        let app = App::load(dir.path(), &crate::core_package::ManagerRoles::NONE, RustPackages::new(packages).unwrap()).await.unwrap();
        (dir, app)
    }

    /// A package that records the end of its services, and fails to start when `fails`.
    struct Probe {
        decl: &'static PackageDecl,
        ends: Arc<Mutex<Vec<&'static str>>>,
        fails: bool,
    }

    impl RustPackage for Probe {
        fn decl(&self) -> &'static PackageDecl {
            self.decl
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            let (name, ends, fails) = (self.decl.name, self.ends.clone(), self.fails);
            Box::pin(async move {
                if fails {
                    return Err(PackageError { code: "probe_failed", message: "the probe does not start".to_string() });
                }
                Ok(PackageHandle::new(move || {
                    Box::pin(async move {
                        ends.lock().unwrap().push(name);
                    })
                }))
            })
        }

        /// The probe gives its name as a typed handle of the type `str`.
        fn handles(&self, _cx: &Arc<PackageContext>) -> ferrobase_packages::peer_handles::PackageHandles {
            ferrobase_packages::peer_handles::PackageHandles::default().with::<str>(Arc::from(self.decl.name))
        }
    }

    /// A package with two functions of the same name.
    struct Twins;

    impl RustPackage for Twins {
        fn decl(&self) -> &'static PackageDecl {
            &TWINS
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            Box::pin(async { Ok(PackageHandle::none()) })
        }

        fn functions(&self) -> Vec<ferrobase_packages::package_rpc::RustFunction> {
            let one = || {
                ferrobase_packages::package_rpc::RustFunction::typed(
                    "same",
                    ferrobase_js::rpc::FunctionScope::Read,
                    "unknown",
                    "unknown",
                    |_call, args: serde_json::Value| async move { Ok::<serde_json::Value, ferrobase_packages::package_rpc::RustRpcError>(args) },
                )
            };
            vec![one(), one()]
        }
    }

    const TWINS: PackageDecl = decl("twins", &[]);

    /// Two functions with one name stop the start with `rpc_name_taken` before any package starts (the first package of
    /// the list would otherwise be running when the second is refused), and nothing is installed.
    #[tokio::test]
    async fn a_duplicate_function_name_stops_the_start() {
        let ends: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let first = Arc::new(Probe { decl: &FIRST, ends: ends.clone(), fails: false }) as Arc<dyn RustPackage>;
        let (_dir, app) = app_of(vec![first, Arc::new(Twins)]).await;
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let (layers, registry, config) = (Layers::default(), Registry::new([]).unwrap(), PackageConfig::default());
        let functions = RustFunctions::default();
        let result = start_rust_packages(RustStart {
            app: &app,
            layers: &layers,
            registry: &registry,
            auth: auth.auth(),
            database: auth.database(),
            pool: Arc::new(|| None),
            config: &config,
            secrets: Arc::new(NoSecrets),
            listeners: BTreeMap::new(),
            code: Arc::new(|| None),
            files: None,
            tls: None,
            push: None,
            throttle: Arc::new(AdmitAll),
            functions: functions.clone(),
            channels: RustChannels::default(),
            started: crate::offboard::StartedPackages::default(),
            publisher: Arc::new(NoPublisher),
            convert: unused_convert(),
            convert_background: BackgroundGate::new(),
            supervised: None,
            yjs: Default::default(),
        })
        .await;
        let text = format!("{:#}", result.err().expect("the start fails"));
        assert!(text.contains("rpc_name_taken") && text.contains("twins.same"), "{text}");
        assert!(functions.scope("twins.same").is_none(), "no function is installed");
        assert!(ends.lock().unwrap().is_empty(), "no package started, so none ended");
    }

    /// A package with two channels of the same name.
    struct ChannelTwins;

    impl RustPackage for ChannelTwins {
        fn decl(&self) -> &'static PackageDecl {
            &CHANNEL_TWINS
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            Box::pin(async { Ok(PackageHandle::none()) })
        }

        fn channels(&self) -> Vec<ferrobase_packages::package_channels::RustChannel> {
            let one = || ferrobase_packages::package_channels::RustChannel {
                name: "same",
                subscribe: ferrobase_packages::package_channels::RustChannelRule::SignedIn,
                publish: None,
                max_bytes: None,
                publish_per_second: None,
            };
            vec![one(), one()]
        }
    }

    const CHANNEL_TWINS: PackageDecl = decl("chtwins", &[]);

    /// Two channels with one name stop the start with `channel_name_taken` before any package starts (plan 2d-2, ruling
    /// 20), and nothing is installed.
    #[tokio::test]
    async fn a_duplicate_channel_name_stops_the_start() {
        let ends: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let first = Arc::new(Probe { decl: &FIRST, ends: ends.clone(), fails: false }) as Arc<dyn RustPackage>;
        let (_dir, app) = app_of(vec![first, Arc::new(ChannelTwins)]).await;
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let (layers, registry, config) = (Layers::default(), Registry::new([]).unwrap(), PackageConfig::default());
        let result = start_rust_packages(RustStart {
            app: &app,
            layers: &layers,
            registry: &registry,
            auth: auth.auth(),
            database: auth.database(),
            pool: Arc::new(|| None),
            config: &config,
            secrets: Arc::new(NoSecrets),
            listeners: BTreeMap::new(),
            code: Arc::new(|| None),
            files: None,
            tls: None,
            push: None,
            throttle: Arc::new(AdmitAll),
            functions: RustFunctions::default(),
            channels: RustChannels::default(),
            started: crate::offboard::StartedPackages::default(),
            publisher: Arc::new(NoPublisher),
            convert: unused_convert(),
            convert_background: BackgroundGate::new(),
            supervised: None,
            yjs: Default::default(),
        })
        .await;
        let text = result.err().map_or_default(|error| format!("{error:#}"));
        assert!(text.contains("channel_name_taken") && text.contains("chtwins.same"), "the start fails: {text}");
        assert!(ends.lock().unwrap().is_empty(), "no package started, so none ended");
    }

    /// A convert service for a start that never converts: its worker command names no program.
    fn unused_convert() -> Arc<Convert> {
        Arc::new(Convert::new(ConvertSettings::default(), WorkerCommand { program: "unused".into(), args: Vec::new() }))
    }

    struct NoSecrets;

    impl PackageSecrets for NoSecrets {
        fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<zeroize::Zeroizing<String>>, PackageSecretError> {
            Ok(None)
        }
    }

    const FIRST: PackageDecl = decl("aaprobe", &[]);
    const LAST: PackageDecl = decl("zzprobe", &[]);

    /// Starts the two probes in this order; the last fails when `fail_last`. The ends that they recorded come with the
    /// result.
    async fn start_probes(fail_last: bool) -> (anyhow::Result<RustRunning>, Arc<Mutex<Vec<&'static str>>>) {
        let ends: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let probe = |decl, fails| Arc::new(Probe { decl, ends: ends.clone(), fails }) as Arc<dyn RustPackage>;
        let (_dir, app) = app_of(vec![probe(&FIRST, false), probe(&LAST, fail_last)]).await;
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let (layers, registry, config) = (Layers::default(), Registry::new([]).unwrap(), PackageConfig::default());
        let result = start_rust_packages(RustStart {
            app: &app,
            layers: &layers,
            registry: &registry,
            auth: auth.auth(),
            database: auth.database(),
            pool: Arc::new(|| None),
            config: &config,
            secrets: Arc::new(NoSecrets),
            listeners: BTreeMap::new(),
            code: Arc::new(|| None),
            files: None,
            tls: None,
            push: None,
            throttle: Arc::new(AdmitAll),
            functions: RustFunctions::default(),
            channels: RustChannels::default(),
            started: crate::offboard::StartedPackages::default(),
            publisher: Arc::new(NoPublisher),
            convert: unused_convert(),
            convert_background: BackgroundGate::new(),
            supervised: None,
            yjs: Default::default(),
        })
        .await;
        (result, ends)
    }

    /// Ruling T7-code: the code that the source gives names the writer generation that the read gave with it, so a write
    /// of a data handle carries it (`decided`) and the writer refuses it after another generation. The twin: a read with
    /// no pool gives no code (the write is busy).
    #[test]
    fn the_code_source_names_the_generation_of_its_code() {
        let source = super::pinned_code(|| Some((Arc::new(ferrobase_data::NoServerCode) as Arc<dyn ferrobase_data::ServerCode>, 7)));
        let code = source().expect("a code");
        assert_eq!(code.pinned().map(|(_, generation)| generation), Some(7));

        let none = super::pinned_code(|| None);
        assert!(none().is_none());
    }

    /// A throttle of the tests that admits each connection.
    struct AdmitAll;

    impl ConnThrottle for AdmitAll {
        fn admit(&self, _peer: SocketAddr) -> bool {
            true
        }
    }

    /// What the start of a package saw in its context: the names handle, and the mode and the TLS of `secure`.
    type Seen = Arc<Mutex<Option<(bool, Option<(TlsMode, bool)>)>>>;

    /// A package with the listener `secure` (STARTTLS) that records what its context holds.
    struct Holder {
        seen: Seen,
    }

    const HOLDER: PackageDecl =
        PackageDecl { listeners: &[ListenerDecl { name: "secure", port: 7071, tls: ListenerTls::StartTls }], ..decl("holder", &[]) };

    impl RustPackage for Holder {
        fn decl(&self) -> &'static PackageDecl {
            &HOLDER
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            let bound = cx.take_bound("secure").map(|bound| (bound.mode, bound.tls.is_some()));
            *self.seen.lock().unwrap() = Some((cx.tls().is_some(), bound));
            Box::pin(async { Ok(PackageHandle::none()) })
        }
    }

    /// The TLS service in files mode for `a.test`, from the fixed keys of the tests.
    async fn files_tls() -> (Arc<Tls>, TlsGuard) {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};

        let ca_key = KeyPair::from_pem(include_str!("../tests/fixtures/tls/test-only-ca.pem")).unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let root = params.self_signed(&ca_key).unwrap().der().clone();
        let issuer = Issuer::from_ca_cert_der(&root, ca_key).unwrap();
        let key = KeyPair::from_pem(include_str!("../tests/fixtures/tls/test-only-leaf.pem")).unwrap();
        let chain = CertificateParams::new(vec!["a.test".to_owned()]).unwrap().signed_by(&key, &issuer).unwrap().pem().into_bytes();
        let key = key.serialize_pem().into_bytes();
        let source = Box::new(move || Ok((zeroize::Zeroizing::new(chain.clone()), zeroize::Zeroizing::new(key.clone()))));
        let store = Arc::new(ferrobase_tls::store::MemoryStore::default());
        let config = TlsConfig {
            domains: vec!["a.test".to_owned()],
            mode: Mode::Files { source, store },
            clock: Arc::new(ferrobase_data::SystemClock),
            packages: Vec::new(),
            max_names: ferrobase_tls::service::MAX_DYNAMIC_NAMES,
        };
        Tls::start(config).await.unwrap()
    }

    /// Starts `Holder` with one socket of `secure` in `mode`, and the TLS service `tls`; gives what its start saw.
    async fn holder_start(mode: TlsMode, tls: Option<Arc<Tls>>) -> Option<(bool, Option<(TlsMode, bool)>)> {
        let seen: Seen = Arc::default();
        let (_dir, app) = app_of(vec![Arc::new(Holder { seen: seen.clone() })]).await;
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let (layers, registry, config) = (Layers::default(), Registry::new([]).unwrap(), PackageConfig::default());
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let holder = PackageName::parse("holder").unwrap();
        let listeners = BTreeMap::from([(holder, BTreeMap::from([("secure".to_owned(), (vec![socket], mode))]))]);
        let running = start_rust_packages(RustStart {
            app: &app,
            layers: &layers,
            registry: &registry,
            auth: auth.auth(),
            database: auth.database(),
            pool: Arc::new(|| None),
            config: &config,
            secrets: Arc::new(NoSecrets),
            listeners,
            code: Arc::new(|| None),
            files: None,
            tls,
            push: None,
            throttle: Arc::new(AdmitAll),
            functions: RustFunctions::default(),
            channels: RustChannels::default(),
            started: crate::offboard::StartedPackages::default(),
            publisher: Arc::new(NoPublisher),
            convert: unused_convert(),
            convert_background: BackgroundGate::new(),
            supervised: None,
            yjs: Default::default(),
        })
        .await
        .expect("the package starts");
        running.stop().await;
        seen.lock().unwrap().take()
    }

    /// With the TLS service, a package gets the names handle (`with_tls`: `PackageContext::tls` is `Some`) and its
    /// STARTTLS listener gets a `MailTls`. The twins: with TLS off there is no handle and the `/plain` bind has no TLS; with
    /// the service, a `/plain` bind still has no TLS (ruling 22, R3).
    #[tokio::test]
    async fn the_tls_service_reaches_the_context_and_the_listener() {
        let (tls, guard) = files_tls().await;
        assert_eq!(holder_start(TlsMode::StartTls, Some(tls.clone())).await, Some((true, Some((TlsMode::StartTls, true)))));
        assert_eq!(holder_start(TlsMode::Plain, Some(tls)).await, Some((true, Some((TlsMode::Plain, false)))));
        guard.end().await;
        assert_eq!(holder_start(TlsMode::Plain, None).await, Some((false, Some((TlsMode::Plain, false)))));
    }

    /// Ruling 12: the default name of a listener is the package's first static name, else the first name of the TLS
    /// service; none with no name at all.
    #[test]
    fn the_default_name_is_the_first_static_name() {
        let domains = vec!["a.test".to_owned(), "b.test".to_owned()];
        let own = vec!["Mail.A.Test".to_owned(), "imap.a.test".to_owned()];
        assert_eq!(default_name(&own, &domains).as_deref(), Some("mail.a.test"));
        assert_eq!(default_name(&[], &domains).as_deref(), Some("a.test"));
        assert_eq!(default_name(&[], &[]), None);
    }

    /// An active package that does not start stops the start with `package_start_failed`, which names it, and the packages
    /// that started before it are stopped. The twin: when each package starts, no service ends before `stop`, and `stop`
    /// ends them in reverse order.
    #[tokio::test]
    async fn a_package_that_does_not_start_stops_the_start_and_the_started_ones() {
        let (result, ends) = start_probes(true).await;
        let text = format!("{:#}", result.err().expect("the start fails"));
        assert!(text.contains("package_start_failed") && text.contains("zzprobe") && text.contains("does not start"), "{text}");
        assert_eq!(*ends.lock().unwrap(), ["aaprobe"], "the package that started is stopped");

        let (result, ends) = start_probes(false).await;
        let running = result.expect("both start");
        assert_eq!(running.states.iter().map(|state| state.state).collect::<Vec<_>>(), [Activity::Active, Activity::Active]);
        assert!(ends.lock().unwrap().is_empty(), "no service ends before the stop");
        running.stop().await;
        assert_eq!(*ends.lock().unwrap(), ["zzprobe", "aaprobe"], "the stop runs in reverse order");
    }

    /// Ruling 14: a package that started has an entry with its handles; the entry goes out at `stop_one` (a live uninstall)
    /// and at `stop` (the stop of `serve`, and of a `dev` backend before the next one starts). The twin: the other package
    /// keeps its entry after the `stop_one`.
    #[tokio::test]
    async fn a_stop_removes_the_handles_of_the_package() {
        let (result, _ends) = start_probes(false).await;
        let running = result.expect("both start");
        let name = |package: &str| running.peers.get::<str>(package).map(|handle| handle.to_string());
        // The packages whose offboard steps a user delete runs (plan offboard, F11).
        let started = || running.started.snapshot().keys().map(ToString::to_string).collect::<BTreeSet<_>>();
        let set = |names: &[&str]| names.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        assert_eq!((name("aaprobe"), name("zzprobe")), (Some("aaprobe".to_string()), Some("zzprobe".to_string())));
        assert_eq!(started(), set(&["aaprobe", "zzprobe"]));

        assert!(running.stop_one(&PackageName::parse("aaprobe").unwrap()).await, "aaprobe had services");
        assert_eq!((name("aaprobe"), name("zzprobe")), (None, Some("zzprobe".to_string())), "only aaprobe is out");
        assert_eq!(started(), set(&["zzprobe"]), "a stopped package has no offboard step");

        running.stop().await;
        assert_eq!(name("zzprobe"), None, "no entry after the stop");
        assert_eq!(started(), set(&[]), "no offboard step after the stop");
    }

    /// A package that records its start and gives no service.
    struct Starter {
        decl: &'static PackageDecl,
        starts: Arc<Mutex<Vec<&'static str>>>,
    }

    impl RustPackage for Starter {
        fn decl(&self) -> &'static PackageDecl {
            self.decl
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            self.starts.lock().unwrap().push(self.decl.name);
            Box::pin(async { Ok(PackageHandle::none()) })
        }
    }

    /// A package with a required secret. The test auth service does not know its key, so the read of the secret fails.
    const SECRET_PROBE: PackageDecl = PackageDecl {
        secrets: &[ferrobase_packages::rust::KeyDecl {
            key: "token",
            key_type: ferrobase_packages::manifest::ConfigType::String,
            default: None,
            description: "A secret whose read fails in the test",
        }],
        required: &["token"],
        ..decl("zzsecret", &[])
    };

    /// Starts each package of `decls` as a `Starter`, in this order; gives the result and the starts.
    async fn start_starters(decls: &[&'static PackageDecl]) -> (anyhow::Result<RustRunning>, Vec<&'static str>) {
        let starts: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let packages = decls.iter().map(|decl| Arc::new(Starter { decl, starts: starts.clone() }) as Arc<dyn RustPackage>).collect();
        let (_dir, app) = app_of(packages).await;
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let (layers, registry, config) = (Layers::default(), Registry::new([]).unwrap(), PackageConfig::default());
        let result = start_rust_packages(RustStart {
            app: &app,
            layers: &layers,
            registry: &registry,
            auth: auth.auth(),
            database: auth.database(),
            pool: Arc::new(|| None),
            config: &config,
            secrets: Arc::new(NoSecrets),
            listeners: BTreeMap::new(),
            code: Arc::new(|| None),
            files: None,
            tls: None,
            push: None,
            throttle: Arc::new(AdmitAll),
            functions: RustFunctions::default(),
            channels: RustChannels::default(),
            started: crate::offboard::StartedPackages::default(),
            publisher: Arc::new(NoPublisher),
            convert: unused_convert(),
            convert_background: BackgroundGate::new(),
            supervised: None,
            yjs: Default::default(),
        })
        .await;
        let started = starts.lock().unwrap().clone();
        (result, started)
    }

    /// A stored secret of a later package that cannot be read stops the start before any package starts: no package runs
    /// with no stop, and none has an entry in the handle table. The twin: with no such package, each package starts.
    #[tokio::test]
    async fn a_failed_read_of_a_secret_starts_no_package() {
        let (result, started) = start_starters(&[&FIRST, &SECRET_PROBE]).await;
        let text = format!("{:#}", result.err().expect("the start fails"));
        assert!(text.contains("pkg.zzsecret.token") && text.contains("cannot be read"), "{text}");
        assert!(started.is_empty(), "no package started: {started:?}");

        let (result, started) = start_starters(&[&FIRST, &LAST]).await;
        let running = result.expect("both start");
        assert_eq!(started, ["aaprobe", "zzprobe"], "each package starts");
        running.stop().await;
    }

    const API: PackageDecl = decl("apix", &["/api/x"]);
    const OTA: PackageDecl = decl("otax", &["/ota"]);
    const WS: PackageDecl = decl("wsx", &["/ws/a"]);
    const ACME: PackageDecl = decl("acmex", &["/.well-known/acme-challenge"]);
    const DEV: PackageDecl = decl("devx", &["/__ferrobase/dev"]);
    const WELL_KNOWN: PackageDecl = decl("wellx", &["/.well-known"]);
    const DAV: PackageDecl = decl("dav", &["/dav"]);
    const CAL: PackageDecl = decl("cal", &["/dav/cal"]);
    const DAVX: PackageDecl = decl("davx", &["/davx"]);
    const NEAR: PackageDecl = decl("near", &["/apix", "/oth", "/.well-known/caldav", "/wsa"]);

    /// R3: a path that is or lies below a path of the core is `path_conflict`; so is a path above one (`/.well-known`
    /// holds `/.well-known/acme-challenge`).
    #[tokio::test]
    async fn a_path_of_the_core_is_a_conflict() {
        for decl in [&API, &OTA, &WS, &ACME, &DEV, &WELL_KNOWN] {
            let (_dir, app) = app_with(&[decl]).await;
            let error = check_paths(&app).expect_err(decl.name);
            let text = format!("{error:#}");
            assert!(text.contains("path_conflict") && text.contains(decl.top_level_paths[0]) && text.contains(decl.name), "{text}");
        }
    }

    static SHADOW: [PackageDecl; 12] = [
        decl("shadowa", &["/assets"]),
        decl("shadowb", &["/assets/app"]),
        decl("shadowc", &["/status"]),
        decl("shadowd", &["/index.bundle"]),
        decl("shadowe", &["/index.html"]),
        decl("shadowf", &["/manifest.json"]),
        decl("shadowg", &["/message"]),
        decl("shadowh", &["/open-url"]),
        decl("shadowi", &["/inspector/device"]),
        decl("shadowj", &["/x/y.bundle"]),
        decl("shadowk", &["/_one"]),
        decl("shadowl", &["/symbolicate"]),
    ];

    /// A top-level path that the web app or the stock React Native paths of `dev` answer (the static files, `/status`,
    /// the bundles, the assets, the sockets) is `path_conflict`: a package path would shadow it. The twin: a path that
    /// only starts with the letters of one, and a path with `bundle` inside a segment, is no conflict.
    #[tokio::test]
    async fn a_path_of_the_web_app_or_the_native_dev_is_a_conflict() {
        for decl in &SHADOW {
            let (_dir, app) = app_with(&[decl]).await;
            let text = format!("{:#}", check_paths(&app).expect_err(decl.top_level_paths[0]));
            assert!(text.contains("path_conflict") && text.contains(decl.top_level_paths[0]), "{text}");
        }
        static NEAR_APP: PackageDecl = decl("nearapp", &["/assetsx", "/statuses", "/my.bundles", "/bundle", "/x.bundle/y"]);
        let (_dir, app) = app_with(&[&NEAR_APP]).await;
        check_paths(&app).expect("a name that starts like a path of the app is no conflict");
    }

    /// R3: two packages whose paths overlap are `path_conflict`, and the message names both paths and both owners. The
    /// twins: `/dav` and `/davx` do not overlap, and a path that only starts with the letters of a core path is no conflict.
    #[tokio::test]
    async fn two_packages_may_not_overlap() {
        let (_dir, app) = app_with(&[&DAV, &CAL]).await;
        let text = format!("{:#}", check_paths(&app).expect_err("overlap"));
        for part in ["path_conflict", "/dav", "/dav/cal", "dav", "cal"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let (_dir, app) = app_with(&[&DAV, &DAVX]).await;
        check_paths(&app).expect("/dav and /davx do not overlap");
        let (_dir, app) = app_with(&[&NEAR]).await;
        check_paths(&app).expect("a name that starts like a core path is no conflict");
    }

    // A fictional package: `/feeds` is exact with no dot in it, and `/files.d` takes the paths below it with a dot in it.
    const FEEDS: PackageDecl = decl_exact("feeds", &["/feeds", "/files.d"], &["/feeds"]);
    const FEEDS_BELOW: PackageDecl = decl("feedsbelow", &["/feeds/news"]);
    const FEEDS_ABOVE: PackageDecl = decl_exact("feedsabove", &["/hub"], &["/hub"]);
    const FEEDS_UNDER: PackageDecl = decl("feedsunder", &["/hub/feed"]);
    const FEEDS_TOO: PackageDecl = decl_exact("feedstoo", &["/feeds"], &["/feeds"]);
    const FILES_BELOW: PackageDecl = decl_exact("filesbelow", &["/files.d/x"], &["/files.d/x"]);

    /// Ruling 62 of plan mail-2: each declared path goes by its flag, not by its form. The exact path `/feeds` takes only
    /// itself; the path `/files.d` (a dot, no flag) takes itself and the paths below it.
    #[test]
    fn an_exact_path_takes_only_itself() {
        let routes = RustRoutes {
            by_name: Arc::new(BTreeMap::from([("feeds".to_string(), RustRoute::Active(axum::Router::new()))])),
            top_level: Arc::new(DeclaredPath::of("feeds", &FEEDS)),
            ..Default::default()
        };
        for (path, owner) in [
            ("/feeds", Some("feeds")),
            ("/feeds/news", None),
            ("/feedsx", None),
            ("/files.d", Some("feeds")),
            ("/files.d/x", Some("feeds")),
            ("/files.dx", None),
        ] {
            assert_eq!(routes.top_level_owner(path), owner, "{path}");
            assert_eq!(routes.top_level(path).is_some(), owner.is_some(), "{path}");
        }
    }

    /// The start check of the paths (ruling 62 of plan mail-2): an exact path overlaps another path only when that path is
    /// equal to it, or takes the paths below it and lies above it. The twins: a path below an exact path, and an exact
    /// path above a path, are no conflict.
    #[tokio::test]
    async fn an_exact_path_overlaps_only_itself_and_the_paths_above_it() {
        for (pair, conflict) in [
            ([&FEEDS, &FEEDS_BELOW], false),
            ([&FEEDS_ABOVE, &FEEDS_UNDER], false),
            ([&FEEDS, &FEEDS_TOO], true),
            ([&FEEDS, &FILES_BELOW], true),
        ] {
            let (_dir, app) = app_with(&pair).await;
            let names = (pair[0].name, pair[1].name);
            match check_paths(&app) {
                Ok(()) => assert!(!conflict, "{names:?} must be a conflict"),
                Err(error) => assert!(conflict && format!("{error:#}").contains("path_conflict"), "{names:?}: {error:#}"),
            }
        }
    }

    /// A caller source whose throttle refuses each request (429), as a client that is over the limit of 1c.
    struct Throttled;

    impl RouteCaller for Throttled {
        fn admit(&self, _client: IpAddr) -> Result<(), CallerRefusal> {
            Err(CallerRefusal { code: "rate_limited", status: 429, message: "too many requests".to_string(), retry_after: Some(1) })
        }

        fn caller<'a>(
            &'a self,
            _token: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ferrobase_js::RouteIdentity, CallerRefusal>> + Send + 'a>> {
            Box::pin(async { Err(CallerRefusal { code: "invalid_token", status: 401, message: "no".to_string(), retry_after: None }) })
        }
    }

    /// A caller source that trusts the proxy range `127.0.0.1/32` (as `http.trustedProxy`) and refuses each bearer.
    struct TrustsLoopback;

    impl RouteCaller for TrustsLoopback {
        fn client_address(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr {
            let trusted: [ipnet::IpNet; 1] = ["127.0.0.1/32".parse().unwrap()];
            ferrobase_auth::http::address::client_address(peer, forwarded_for, &trusted)
        }

        fn caller<'a>(
            &'a self,
            _token: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ferrobase_js::RouteIdentity, CallerRefusal>> + Send + 'a>> {
            Box::pin(async { Err(CallerRefusal { code: "invalid_token", status: 401, message: "no".to_string(), retry_after: None }) })
        }
    }

    /// G19, ruling 12: a Rust package route reads the client address of the server as an extension of its request, below
    /// `/api/<package>` and on a declared top-level path. Behind a trusted proxy it is the forwarded client.
    #[tokio::test]
    async fn a_rust_package_route_reads_the_client_address_behind_a_trusted_proxy() {
        let reads = axum::Router::new().fallback(|request: Request| async move {
            match request.extensions().get::<ferrobase_js::ClientAddress>() {
                Some(client) => format!("{} {}", client.address, client.network),
                None => "none".to_string(),
            }
        });
        let routes = RustRoutes {
            by_name: Arc::new(BTreeMap::from([("crm".to_string(), RustRoute::Active(reads))])),
            top_level: Arc::new(DeclaredPath::of("crm", &decl("crm", &["/hook"]))),
            ..Default::default()
        };
        let source: RoutesSource = Arc::new(move || routes.clone());
        let caller: Arc<dyn RouteCaller> = Arc::new(TrustsLoopback);
        let service = routes_http::RouteService::new(
            Box::new(|| None),
            caller.clone(),
            routes_http::RouteSettings::standard(std::time::Duration::from_secs(10)),
            "http://127.0.0.1".to_string(),
            Arc::new(ferrobase_data::SystemClock),
        )
        .with_rust(source.clone());
        let top = TopLevel::new(source, caller, PlainHttpPeers::loopback_only());
        let app = routes_http::router(Arc::new(service)).fallback(move |request: Request| {
            let top = top.clone();
            async move {
                match top.dispatch(request).await {
                    Ok(response) => response,
                    Err(_) => axum::http::StatusCode::NOT_FOUND.into_response(),
                }
            }
        });
        for path in ["/api/crm/client", "/hook"] {
            let mut request = axum::http::Request::builder()
                .uri(path)
                .header("x-forwarded-for", "2001:db8:1:2::5")
                .body(axum::body::Body::empty())
                .unwrap();
            request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
            let response = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, tower::ServiceExt::oneshot(app.clone(), request))
                .await
                .expect("the answer did not come")
                .unwrap();
            assert_eq!(response.status().as_u16(), 200, "{path}");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(String::from_utf8_lossy(&body), "2001:db8:1:2::5 2001:db8:1:2::/64", "{path}");
        }
    }

    /// The head of the answer to a POST of `path` that declares a body of 1 MB and sends none, on a server whose throttle
    /// refuses. A refusal that leaves a declared body unread must close the connection (the layer reads the rest of the
    /// body for a while first), so that the kernel does not reset it and the client keeps the answer.
    async fn refused_head(path: &str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let routes = RustRoutes {
            by_name: Arc::new(BTreeMap::from([("crm".to_string(), RustRoute::Active(axum::Router::new()))])),
            top_level: Arc::new(DeclaredPath::of("crm", &decl("crm", &["/hook"]))),
            ..Default::default()
        };
        let source: RoutesSource = Arc::new(move || routes.clone());
        let caller: Arc<dyn RouteCaller> = Arc::new(Throttled);
        let service = routes_http::RouteService::new(
            Box::new(|| None),
            caller.clone(),
            routes_http::RouteSettings::standard(std::time::Duration::from_secs(10)),
            "http://127.0.0.1".to_string(),
            Arc::new(ferrobase_data::SystemClock),
        )
        .with_rust(source.clone());
        let top = TopLevel::new(source, caller, PlainHttpPeers::loopback_only());
        let app = routes_http::router(Arc::new(service)).fallback(move |request: Request| {
            let top = top.clone();
            async move {
                match top.dispatch(request).await {
                    Ok(response) => response,
                    Err(_) => axum::http::StatusCode::NOT_FOUND.into_response(),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        ferrobase_log::spawn(axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).into_future());

        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        let head = format!("POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 1000000\r\n\r\n");
        socket.write_all(head.as_bytes()).await.unwrap();
        let mut answer = String::new();
        let read = async {
            let mut buffer = [0_u8; 1024];
            while !answer.contains("\r\n\r\n") {
                let read = socket.read(&mut buffer).await.unwrap();
                assert!(read > 0, "the connection closed before the answer: {answer:?}");
                answer.push_str(&String::from_utf8_lossy(&buffer[..read]));
            }
        };
        tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, read).await.expect("the answer did not come");
        answer.to_ascii_lowercase()
    }

    const CLAIMER: PackageDecl = decl("claimer", &[]);

    /// A package that claims `/fbalias` and answers each request with `claimed`. Its predicate admits each method but `GET`,
    /// or panics when `panics`.
    struct Claimer {
        panics: bool,
    }

    impl RustPackage for Claimer {
        fn decl(&self) -> &'static PackageDecl {
            &CLAIMER
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new().fallback(|| async { "claimed" })
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            Box::pin(async { Ok(PackageHandle::none()) })
        }

        fn claimed_paths(&self, _pool: &PackagePool) -> Vec<SharedPath> {
            let panics = self.panics;
            let predicate: SharedPredicate = Arc::new(move |method, _headers| {
                if panics {
                    panic!("a test panic of a predicate");
                }
                method != axum::http::Method::GET
            });
            vec![SharedPath { path: "/fbalias".to_string(), predicate }]
        }
    }

    /// A pool with no server code: the claims need its generation only.
    async fn empty_pool() -> Arc<Pool> {
        let settings = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 1,
            shared_call_memory_bytes: 16 << 20,
            shared_thread_memory_bytes: 8 * (16 << 20),
            ..PoolSettings::default()
        };
        let bundle = Bundle::single(PackageName::parse("crm").unwrap(), "", None, "b1");
        ferrobase_log::spawn_blocking(move || {
            Pool::start_with_timer(bundle, Arc::new(Schema::default()), settings, Arc::new(ferrobase_data::FrozenTimer::new()))
        })
        .await
        .unwrap()
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"))
    }

    /// The top-level dispatch of the one package `claimer`, with claims on `pool`.
    fn claim_dispatch(claimer: Claimer, caller: Arc<dyn RouteCaller>, pool: &Arc<Pool>) -> TopLevel {
        let package: Arc<dyn RustPackage> = Arc::new(claimer);
        // The router of `Claimer::router`, which needs no context.
        let router = axum::Router::new().fallback(|| async { "claimed" });
        let routes = RustRoutes {
            by_name: Arc::new(BTreeMap::from([("claimer".to_string(), RustRoute::Active(router))])),
            top_level: Arc::new(Vec::new()),
            claimers: Arc::new(vec![("claimer".to_string(), package)]),
            ..Default::default()
        };
        let pool = pool.clone();
        TopLevel::new(Arc::new(move || routes.clone()), caller, PlainHttpPeers::loopback_only())
            .with_claims(Arc::new(move || Some(pool.clone())))
    }

    /// The answer of `top` to `PROPFIND /fbalias/x` (or `method`) from `peer`, with Basic credentials when `basic`. `None`:
    /// the request went on to the web shell.
    async fn claim_answer(top: &TopLevel, method: &str, peer: &str, basic: bool) -> Option<(u16, String)> {
        let mut builder = Request::builder().method(method).uri("/fbalias/x");
        if basic {
            builder = builder.header("authorization", "Basic dTpw");
        }
        let mut request = builder.body(axum::body::Body::empty()).unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let response = top.dispatch(request).await.ok()?;
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        Some((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// C3 (the transport rule on a claimed path, fact R7): a request that the claim admits, with Basic credentials over
    /// plain HTTP from a peer that is not loopback, is 403 `insecure_transport`, and the package does not answer. The twin:
    /// the same request from loopback gets the package's answer.
    #[tokio::test]
    async fn the_transport_rule_holds_on_a_claimed_path() {
        let pool = empty_pool().await;
        let top = claim_dispatch(Claimer { panics: false }, Arc::new(routes_http::NoCallers), &pool);
        let (status, body) = claim_answer(&top, "PROPFIND", "10.9.9.8:50000", true).await.expect("the claim admits it");
        assert_eq!(status, 403, "{body}");
        assert!(body.contains("insecure_transport") && !body.contains("claimed"), "{body}");
        assert_eq!(claim_answer(&top, "PROPFIND", "127.0.0.1:50000", true).await, Some((200, "claimed".to_string())));
    }

    /// Ruling 10: the throttle of class R counts a request that a claim admits, and not one that its predicate refuses
    /// (that one goes on to the web shell).
    #[tokio::test]
    async fn the_throttle_counts_only_a_request_that_the_claim_admits() {
        let pool = empty_pool().await;
        let top = claim_dispatch(Claimer { panics: false }, Arc::new(Throttled), &pool);
        assert_eq!(claim_answer(&top, "PROPFIND", "127.0.0.1:50000", false).await.map(|(status, _)| status), Some(429));
        assert_eq!(claim_answer(&top, "GET", "127.0.0.1:50000", false).await, None, "the predicate refuses a GET");
    }

    /// The routes of the one package `claimer` (`package`), with the router of `Claimer::router`.
    fn claimer_routes(package: Arc<dyn RustPackage>) -> RustRoutes {
        RustRoutes {
            by_name: Arc::new(BTreeMap::from([(
                "claimer".to_string(),
                RustRoute::Active(axum::Router::new().fallback(|| async { "claimed" })),
            )])),
            top_level: Arc::new(Vec::new()),
            claimers: Arc::new(vec![("claimer".to_string(), package)]),
            ..Default::default()
        }
    }

    /// A top-level dispatch of `routes`, with claims on `pool` and a cache of its own.
    fn dispatch_of(routes: RustRoutes, pool: &Arc<Pool>) -> TopLevel {
        let pool = pool.clone();
        TopLevel::new(Arc::new(move || routes.clone()), Arc::new(routes_http::NoCallers), PlainHttpPeers::loopback_only())
            .with_claims(Arc::new(move || Some(pool.clone())))
    }

    /// Ruling 9: an operation that removes a package removes its claims, and the request goes on to the web shell;
    /// `stopped` keeps them. The twin: before the operation the claim serves.
    #[tokio::test]
    async fn an_operation_that_removes_a_package_removes_its_claims() {
        let pool = empty_pool().await;
        let routes = claimer_routes(Arc::new(Claimer { panics: false }));
        let names = |routes: &RustRoutes| routes.claimers().iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&routes.stopped("claimer")), ["claimer"]);
        let after = routes.after_operation(&[], &["claimer".to_string()]);
        assert!(names(&after).is_empty(), "{:?}", names(&after));
        let before = dispatch_of(routes, &pool);
        assert_eq!(claim_answer(&before, "PROPFIND", "127.0.0.1:50000", false).await, Some((200, "claimed".to_string())));
        assert_eq!(claim_answer(&dispatch_of(after, &pool), "PROPFIND", "127.0.0.1:50000", false).await, None);
    }

    /// Ruling 8: the clones of one `TopLevel` (the listeners of one `dev` session) share one claim cache: the claims are
    /// computed one time for a generation. The twin: two `TopLevel` values with their own caches compute them two times.
    #[tokio::test]
    async fn the_clones_of_a_top_level_share_the_claims() {
        let pool = empty_pool().await;
        let calls = Arc::new(Mutex::new(0_usize));
        let routes = claimer_routes(Arc::new(Counting(calls.clone())));
        let first = dispatch_of(routes.clone(), &pool);
        for top in [first.clone(), first.clone(), first] {
            assert_eq!(claim_answer(&top, "PROPFIND", "127.0.0.1:50000", false).await, Some((200, "claimed".to_string())));
        }
        assert_eq!(*calls.lock().unwrap(), 1, "one computation for the clones");
        for top in [dispatch_of(routes.clone(), &pool), dispatch_of(routes, &pool)] {
            assert_eq!(claim_answer(&top, "PROPFIND", "127.0.0.1:50000", false).await, Some((200, "claimed".to_string())));
        }
        assert_eq!(*calls.lock().unwrap(), 3, "each new TopLevel has its own cache");
    }

    /// A package that claims `/fbalias` (each request) and counts the calls of `claimed_paths`.
    struct Counting(Arc<Mutex<usize>>);

    impl RustPackage for Counting {
        fn decl(&self) -> &'static PackageDecl {
            &CLAIMER
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            Box::pin(async { Ok(PackageHandle::none()) })
        }

        fn claimed_paths(&self, _pool: &PackagePool) -> Vec<SharedPath> {
            *self.0.lock().unwrap() += 1;
            vec![SharedPath { path: "/fbalias".to_string(), predicate: Arc::new(|_, _| true) }]
        }
    }

    /// A predicate that panics does not take down the dispatch: the request goes on to the web shell, and the next request
    /// is answered the same way.
    #[tokio::test]
    async fn a_predicate_that_panics_sends_the_request_to_the_web_shell() {
        let pool = empty_pool().await;
        let top = claim_dispatch(Claimer { panics: true }, Arc::new(routes_http::NoCallers), &pool);
        assert_eq!(claim_answer(&top, "PROPFIND", "127.0.0.1:50000", false).await, None);
        assert_eq!(claim_answer(&top, "PROPFIND", "127.0.0.1:50000", false).await, None);
        let good = claim_dispatch(Claimer { panics: false }, Arc::new(routes_http::NoCallers), &pool);
        assert_eq!(claim_answer(&good, "PROPFIND", "127.0.0.1:50000", false).await, Some((200, "claimed".to_string())));
    }

    // B1 (ruling R-P7 b). `%2e%2e%2f` is `..%2f` after the decoding of `%2e` only (an encoded slash stays encoded), so it
    // is a plain segment, and the path stays as it is.
    #[test]
    fn dot_segments_are_removed() {
        let table: &[(&str, Option<&str>)] = &[
            ("/a/./b", Some("/a/b")),
            ("/a/../b", Some("/b")),
            ("/a/%2e%2E/b", Some("/b")),
            ("/a/.%2E/b", Some("/b")),
            ("/a/%2E/b", Some("/a/b")),
            ("/a/b/..", Some("/a/")),
            ("/a/b/.", Some("/a/b/")),
            ("/a/..", Some("/")),
            ("/..", None),
            ("/a/../..", None),
            ("/a/../../b", None),
            ("/%2e%2e", None),
            ("/a/%2e%2e%2f", Some("/a/%2e%2e%2f")),
            ("/a/%2e%2e%2fb/../c", Some("/a/c")),
            ("/a%20b/./c", Some("/a%20b/c")),
            ("/a/.b/", Some("/a/.b/")),
            ("/a/b..", Some("/a/b..")),
            ("/a/...", Some("/a/...")),
            ("/a/%2e%2e%2e", Some("/a/%2e%2e%2e")),
            ("/a/%2", Some("/a/%2")),
            ("/a//../b", Some("/a/b")),
            ("/", Some("/")),
            ("/drive/y", Some("/drive/y")),
            ("", None),
            ("*", None),
            ("a/b", None),
        ];
        for (path, expected) in table {
            assert_eq!(normalize_dot_segments(path).as_deref(), *expected, "{path:?}");
        }
    }

    /// A package router that answers with the URI that it sees and the `OriginalUri` of the request.
    fn echo_router() -> axum::Router {
        axum::Router::new()
            .fallback(|uri: axum::http::Uri, original: axum::extract::OriginalUri| async move { format!("{uri} {}", original.0) })
    }

    /// A package that claims `/drive` for each request.
    struct DriveClaimer;

    impl RustPackage for DriveClaimer {
        fn decl(&self) -> &'static PackageDecl {
            &CLAIMER
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            echo_router()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            Box::pin(async { Ok(PackageHandle::none()) })
        }

        fn claimed_paths(&self, _pool: &PackagePool) -> Vec<SharedPath> {
            vec![SharedPath { path: "/drive".to_string(), predicate: Arc::new(|_, _| true) }]
        }
    }

    /// The answer of `top` to `PROPFIND uri`, a request that carries its raw URI as its `OriginalUri` (as the app router
    /// gives it). `None`: the request went on to the web shell (or the core), and its URI is unchanged.
    async fn echo_answer(top: &TopLevel, uri: &str) -> Option<String> {
        let mut request = Request::builder().method("PROPFIND").uri(uri).body(axum::body::Body::empty()).unwrap();
        let raw = request.uri().clone();
        request.extensions_mut().insert(axum::extract::OriginalUri(raw.clone()));
        request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:50000".parse::<SocketAddr>().unwrap()));
        match top.dispatch(request).await {
            Ok(response) => {
                assert_eq!(response.status(), 200, "{uri}");
                let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
                Some(String::from_utf8_lossy(&bytes).into_owned())
            }
            Err(request) => {
                assert_eq!(request.uri(), &raw, "a request that no package takes keeps its URI");
                None
            }
        }
    }

    /// The three cases of B2 for `top`, which gives `/drive` to the echo package.
    async fn assert_normalized_dispatch(top: &TopLevel) {
        assert_eq!(echo_answer(top, "/drive/../api/x").await, None, "a path that normalizes out of /drive");
        assert_eq!(echo_answer(top, "/x/../drive/y").await.as_deref(), Some("/drive/y /drive/y"));
        assert_eq!(echo_answer(top, "/drive/./y?q=1").await.as_deref(), Some("/drive/y?q=1 /drive/y?q=1"));
        assert_eq!(echo_answer(top, "/drive/%2e%2e/%2e%2e/x").await, None, "a path above the root");
        assert_eq!(echo_answer(top, "/drive/y").await.as_deref(), Some("/drive/y /drive/y"));
    }

    // B2 (ruling R-P7 b): the match of a claimed path runs on the normalized path, and the package sees that path.
    #[tokio::test]
    async fn a_claimed_path_is_matched_and_given_without_dot_segments() {
        let pool = empty_pool().await;
        let routes = RustRoutes {
            by_name: Arc::new(BTreeMap::from([("claimer".to_string(), RustRoute::Active(echo_router()))])),
            top_level: Arc::new(Vec::new()),
            claimers: Arc::new(vec![("claimer".to_string(), Arc::new(DriveClaimer) as Arc<dyn RustPackage>)]),
            peers: ferrobase_packages::peer_handles::HandleTable::default(),
        };
        assert_normalized_dispatch(&dispatch_of(routes, &pool)).await;
    }

    // B2 for a declared top-level path.
    #[tokio::test]
    async fn a_declared_path_is_matched_and_given_without_dot_segments() {
        let routes = RustRoutes {
            by_name: Arc::new(BTreeMap::from([("echo".to_string(), RustRoute::Active(echo_router()))])),
            top_level: Arc::new(DeclaredPath::of("echo", &decl("echo", &["/drive"]))),
            ..Default::default()
        };
        let top = TopLevel::new(Arc::new(move || routes.clone()), Arc::new(routes_http::NoCallers), PlainHttpPeers::loopback_only());
        assert_normalized_dispatch(&top).await;
    }

    /// The status and the body of the answer of the router of `/api/{*rest}` to `GET uri`, where the Rust package `echo`
    /// has the echo router.
    async fn api_answer(uri: &str) -> (u16, String) {
        let mut request = Request::builder().uri(uri).body(axum::body::Body::empty()).unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:50000".parse::<SocketAddr>().unwrap()));
        api_answer_of("echo", echo_router(), request).await
    }

    /// The status and the body of the answer of the router of `/api/{*rest}` to `request`, where the Rust package
    /// `package` has the router `router`.
    async fn api_answer_of(package: &str, router: axum::Router, request: Request) -> (u16, String) {
        use tower::ServiceExt as _;

        let routes =
            RustRoutes { by_name: Arc::new(BTreeMap::from([(package.to_string(), RustRoute::Active(router))])), ..Default::default() };
        let service = routes_http::RouteService::new(
            Box::new(|| None),
            Arc::new(routes_http::NoCallers),
            routes_http::RouteSettings::standard(std::time::Duration::from_secs(10)),
            "http://127.0.0.1".to_string(),
            Arc::new(ferrobase_data::SystemClock),
        )
        .with_rust(Arc::new(move || routes.clone()));
        let response = routes_http::router(Arc::new(service)).oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Fix round 1 of Task 1b: a Rust package below `/api/<package>` sees its path with no dot segment (in the URI and in
    /// `OriginalUri`), and a path that climbs above `/api/<package>` is the 404 JSON and does not reach the package.
    #[tokio::test]
    async fn a_rust_route_below_api_gets_its_path_without_dot_segments() {
        for (uri, seen) in [
            ("/api/echo/a/../b", "/api/echo/b"),
            ("/api/echo/./b?q=1", "/api/echo/b?q=1"),
            ("/api/echo/%2e/b", "/api/echo/b"),
            ("/api/echo/b", "/api/echo/b"),
        ] {
            assert_eq!(api_answer(uri).await, (200, format!("{seen} {seen}")), "{uri}");
        }
        for uri in ["/api/echo/../x", "/api/echo/a/../../x", "/api/echo/..", "/api/echo/%2E%2E/echo/x"] {
            let (status, body) = api_answer(uri).await;
            assert_eq!(status, 404, "{uri}: {body}");
            assert!(body.contains("not_found") && !body.contains("/api/echo"), "{uri}: {body}");
        }
    }

    /// A route of a Rust package below `/api/<package>` gets only the path parameter and the matched path of its own
    /// route, not those of `/api/{*rest}`. Of the extensions of the request, it gets the peer address, the original URI,
    /// the TLS mark and the upgrade of the connection; another extension does not reach it.
    #[tokio::test]
    async fn a_rust_route_gets_no_parameter_of_the_outer_route() {
        #[derive(Clone)]
        struct Other;

        let seen = |axum::extract::Path(id): axum::extract::Path<String>, matched: axum::extract::MatchedPath, request: Request| async move {
            let extensions = request.extensions();
            let original = extensions.get::<axum::extract::OriginalUri>().map_or_else(String::new, |original| original.0.to_string());
            json!({
                "id": id,
                "matched": matched.as_str(),
                "peer": extensions.get::<axum::extract::ConnectInfo<SocketAddr>>().is_some(),
                "original": original,
                "tls": extensions.get::<ferrobase_auth::http::TlsTransport>().is_some(),
                "upgrade": extensions.get::<hyper::upgrade::OnUpgrade>().is_some(),
                "other": extensions.get::<Other>().is_some(),
            })
            .to_string()
        };
        let router = axum::Router::new().route("/api/echo/items/{id}", axum::routing::get(seen));
        let mut request = Request::builder().uri("/api/echo/items/abc").body(axum::body::Body::empty()).unwrap();
        let upgrade = hyper::upgrade::on(Request::new(axum::body::Body::empty()));
        let extensions = request.extensions_mut();
        extensions.insert(axum::extract::ConnectInfo("127.0.0.1:50000".parse::<SocketAddr>().unwrap()));
        extensions.insert(axum::extract::OriginalUri("/api/echo/items/abc?raw=1".parse().unwrap()));
        extensions.insert(ferrobase_auth::http::TlsTransport);
        extensions.insert(upgrade);
        extensions.insert(Other);
        let (status, body) = api_answer_of("echo", router, request).await;
        assert_eq!(status, 200, "{body}");
        let answer: serde_json::Value = serde_json::from_str(&body).unwrap();
        let expected = json!({
            "id": "abc",
            "matched": "/api/echo/items/{id}",
            "peer": true,
            "original": "/api/echo/items/abc?raw=1",
            "tls": true,
            "upgrade": true,
            "other": false,
        });
        assert_eq!(answer, expected);
    }

    /// A refusal of the throttle (429) before the body of a Rust route or a top-level path closes the connection, as the
    /// refusal of a JavaScript route does.
    #[tokio::test]
    async fn a_refusal_of_a_rust_route_closes_the_connection() {
        for path in ["/api/crm/ping", "/hook"] {
            let head = refused_head(path).await;
            assert!(head.starts_with("http/1.1 429"), "{path}: {head}");
            assert!(head.contains("connection: close"), "{path}: {head}");
        }
    }
}
