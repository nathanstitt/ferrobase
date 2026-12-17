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
use ferrobase_config::{Layers, Registry};
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{Database, PackageName};
use ferrobase_js::{PackageConfig, PackageSecrets};
use ferrobase_packages::rust::{PackageDecl, full_key};
use ferrobase_packages::rust_package::{PackageContext, PackageHandle, PoolSource};
use serde_json::json;
use tower::ServiceExt as _;

use crate::app::App;
use crate::http::CORE_PATH_PREFIXES;
use crate::routes_http::{self, NoCallers, RouteCaller};

/// The route of one installed Rust package.
#[derive(Clone)]
pub enum RustRoute {
    /// Its router.
    Active(axum::Router),
    /// Its missing required keys (full keys).
    Inactive {
        /// The full keys.
        missing: Vec<String>,
    },
}

/// The routes of the Rust packages of one app (a value of the app object). A clone shares the tables.
#[derive(Clone, Default)]
pub struct RustRoutes {
    by_name: Arc<BTreeMap<String, RustRoute>>,
    /// Each declared top-level path with the package that declared it.
    top_level: Arc<Vec<(String, String)>>,
}

/// The routes of now, as a function: `dev` replaces its backend, and with it the routers that hold its database.
pub type RoutesSource = Arc<dyn Fn() -> RustRoutes + Send + Sync>;

/// True when `path` is `declared` or lies below it (ruling 13).
fn belongs(path: &str, declared: &str) -> bool {
    path.strip_prefix(declared).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// True when one of the paths belongs to the other.
fn overlaps(a: &str, b: &str) -> bool {
    belongs(a, b) || belongs(b, a)
}

impl RustRoutes {
    /// The route of the package `name`, when it is a Rust package.
    #[must_use]
    pub fn package(&self, name: &str) -> Option<&RustRoute> {
        self.by_name.get(name)
    }

    /// The route of the declared top-level path that `path` belongs to.
    #[must_use]
    pub fn top_level(&self, path: &str) -> Option<&RustRoute> {
        let (_, package) = self.top_level.iter().find(|(declared, _)| belongs(path, declared))?;
        self.by_name.get(package)
    }

    /// The package whose declared top-level path `path` belongs to.
    fn top_level_owner(&self, path: &str) -> Option<&str> {
        self.top_level.iter().find(|(declared, _)| belongs(path, declared)).map(|(_, package)| package.as_str())
    }

    /// Sends `request` to `route`: a router gets it with its full path; an inactive package answers 503.
    pub async fn answer(route: &RustRoute, package: &str, request: Request) -> Response {
        match route {
            RustRoute::Active(router) => match router.clone().oneshot(request).await {
                Ok(response) => response,
                Err(never) => match never {},
            },
            RustRoute::Inactive { missing } => inactive_answer(package, missing),
        }
    }
}

/// The answer of an inactive package: 503 with the full keys that have no value.
fn inactive_answer(package: &str, missing: &[String]) -> Response {
    let error = json!({
        "code": "package_inactive",
        "message": format!("the package {package} is inactive: a required setting has no value"),
        "missing": missing,
    });
    routes_http::error_answer(503, &error, None)
}

/// What the fallback of the app router needs to answer a declared top-level path: the same rules as the routes below
/// `/api/<package>/` (the throttle, the rule of plain HTTP for a bearer, the headers of the answer).
#[derive(Clone)]
pub struct TopLevel {
    routes: RoutesSource,
    caller: Arc<dyn RouteCaller>,
    plain_http: PlainHttpPeers,
}

impl TopLevel {
    /// The paths of `routes`, throttled by `caller` and judged by `plain_http`.
    #[must_use]
    pub fn new(routes: RoutesSource, caller: Arc<dyn RouteCaller>, plain_http: PlainHttpPeers) -> TopLevel {
        TopLevel { routes, caller, plain_http }
    }

    /// No Rust package: no path is declared.
    #[must_use]
    pub fn none() -> TopLevel {
        TopLevel::new(Arc::new(RustRoutes::default), Arc::new(NoCallers), PlainHttpPeers::loopback_only())
    }

    /// The answer for a request to a declared top-level path, or the request itself when no package declared its path.
    ///
    /// # Errors
    /// The request (boxed: it is large), for the static site.
    pub async fn dispatch(&self, request: Request) -> Result<Response, Box<Request>> {
        let routes = (self.routes)();
        let path = request.uri().path().to_owned();
        let (Some(route), Some(package)) = (routes.top_level(&path), routes.top_level_owner(&path)) else { return Err(Box::new(request)) };
        let response = match request.extensions().get::<ConnectInfo<SocketAddr>>() {
            None => routes_http::refuse(500, "server_error", "the server could not answer this request"),
            Some(ConnectInfo(peer)) => match self.refusal(&request, peer.ip()) {
                Some(refusal) => refusal,
                None => RustRoutes::answer(route, package, request).await,
            },
        };
        Ok(routes_http::finish(response).await)
    }

    fn refusal(&self, request: &Request, peer: IpAddr) -> Option<Response> {
        routes_http::admit_request(self.caller.as_ref(), &self.plain_http, request.headers(), request.extensions(), peer)
    }
}

/// The state of one installed Rust package.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PackageState {
    /// The package.
    pub package: String,
    /// `active` or `inactive`.
    pub state: &'static str,
    /// The full keys of the required settings and secrets that have no value.
    pub missing: Vec<String>,
}

impl PackageState {
    fn of(package: &PackageName, missing: Vec<String>) -> PackageState {
        let state = if missing.is_empty() { "active" } else { "inactive" };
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
}

impl RustRunning {
    /// Stops each handle, in reverse order.
    pub async fn stop(self) {
        let handles = self.handles.into_inner().unwrap_or_else(PoisonError::into_inner);
        for (package, handle) in handles.into_iter().rev() {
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
    let mut taken: Vec<(&str, &str)> = CORE_PATH_PREFIXES.iter().map(|prefix| (*prefix, "the core")).collect();
    for package in app.packages.iter().filter_map(|package| package.rust()) {
        let decl = package.decl();
        for path in decl.top_level_paths {
            if let Some((other, owner)) = taken.iter().find(|(other, _)| overlaps(path, other)) {
                bail!(
                    "path_conflict: the path {path} of the package {} and the path {other} of {owner} overlap: a path and each path below it belong to one owner",
                    decl.name
                );
            }
            taken.push((path, decl.name));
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
    /// The bound sockets of the listeners of each package, by package and short name.
    pub listeners: BTreeMap<PackageName, BTreeMap<String, TcpListener>>,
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
    let RustStart { app, layers, registry, auth, database, pool, config, secrets, mut listeners } = start;
    let access = Arc::new(app.access()?);
    let mut states = Vec::new();
    let mut by_name = BTreeMap::new();
    let mut top_level = Vec::new();
    let mut handles: Vec<(PackageName, PackageHandle)> = Vec::new();
    for package in &app.packages {
        let Some(rust) = package.rust() else { continue };
        let decl = rust.decl();
        let state = PackageState::of(&package.name, missing_of(decl, layers, registry, auth)?);
        tracing::info!(
            event = "package_state",
            package = %package.name,
            state = state.state,
            missing = ?state.missing,
            "package_state: the package {} is {}{}",
            package.name,
            state.state,
            if state.missing.is_empty() { String::new() } else { format!("; no value for {}", state.missing.join(", ")) }
        );
        top_level.extend(decl.top_level_paths.iter().map(|path| ((*path).to_owned(), package.name.to_string())));
        if state.missing.is_empty() {
            let scope = PackageScope {
                package: package.name.clone(),
                private_tables: decl.private_tables.iter().map(|table| table.to_ascii_lowercase()).collect::<BTreeSet<_>>(),
                access: access.clone(),
            };
            let settings =
                decl.config.iter().map(|key| (key.key.to_owned(), config.get(&package.name, key.key).flatten().cloned())).collect();
            let cx = Arc::new(PackageContext::new(
                package.name.clone(),
                PackageDb::new(database.clone(), scope),
                pool.clone(),
                settings,
                secrets.clone(),
                listeners.remove(&package.name).unwrap_or_default(),
            ));
            let router = rust.router(&cx);
            match rust.start(cx).await {
                Ok(handle) => {
                    by_name.insert(package.name.to_string(), RustRoute::Active(router));
                    handles.push((package.name.clone(), handle));
                }
                Err(error) => {
                    RustRunning { states: Vec::new(), routes: RustRoutes::default(), handles: Mutex::new(handles) }.stop().await;
                    return Err(anyhow::anyhow!("package_start_failed: the package {} did not start: {error}", package.name));
                }
            }
        } else {
            by_name.insert(package.name.to_string(), RustRoute::Inactive { missing: state.missing.clone() });
        }
        states.push(state);
    }
    let routes = RustRoutes { by_name: Arc::new(by_name), top_level: Arc::new(top_level) };
    Ok(RustRunning { states, routes, handles: Mutex::new(handles) })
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
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
    use ferrobase_config::{Layers, Registry};
    use ferrobase_data::PackageName;
    use ferrobase_js::{PackageConfig, PackageSecretError, PackageSecrets};
    use ferrobase_packages::rust::{CapabilitiesDecl, PackageDecl};
    use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, RustPackage, RustPackages};
    use serde_json::json;

    use super::{RustRunning, RustStart, check_paths, start_rust_packages};
    use crate::app::App;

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
            capabilities: CapabilitiesDecl { fetch: &[], sql: false },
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
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<&str> = packages.iter().map(|package| package.decl().name).collect();
        std::fs::write(dir.path().join("package.json"), json!({"ferrobase": {"packages": names}}).to_string()).unwrap();
        let app = App::load(dir.path(), &[], RustPackages::new(packages).unwrap()).await.unwrap();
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
        })
        .await;
        (result, ends)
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
        assert_eq!(running.states.iter().map(|state| state.state).collect::<Vec<_>>(), ["active", "active"]);
        assert!(ends.lock().unwrap().is_empty(), "no service ends before the stop");
        running.stop().await;
        assert_eq!(*ends.lock().unwrap(), ["zzprobe", "aaprobe"], "the stop runs in reverse order");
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
}
