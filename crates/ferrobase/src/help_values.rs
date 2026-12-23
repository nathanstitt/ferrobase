//! The help values of the server (plan 4e, rulings 28, 36 and 37): `GET /api/packages/help-values`.
//!
//! A help topic shows the value of a setting (`{{notes-host}}`) and hides itself on a `bool` setting (`hiddenWhen`). A
//! value is per deployment, so the client bundle cannot hold it (a prebuilt bundle serves many deployments): the client
//! asks the server. The answer holds the declared help tokens and the `bool` settings that a topic of the same package
//! names, from the settings that the start resolved (the values `config.get` reads). It never holds a secret:
//! [`PackageConfig`] holds settings only, and a setting that no token or topic names is not in the answer.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::HeaderValue;
use axum::http::header::CONTENT_TYPE;
use axum::response::Response;
use axum::routing::get;
use ferrobase_auth::http::PlainHttpPeers;
use ferrobase_auth::http::guard::INSECURE_TRANSPORT;
use ferrobase_build::{ClientPackages, read_help_topics};
use ferrobase_data::PackageName;
use ferrobase_js::{PackageConfig, ScopeNeed};

use crate::app::App;
use crate::files_http::insecure_bearer;
use crate::routes_http::{RouteCaller, bearer, caller_with, finish, refuse, refused, request_client};

/// The path of the route.
pub const HELP_VALUES_PATH: &str = "/api/packages/help-values";

/// The answer of `GET /api/packages/help-values` (ruling 28).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct HelpValues {
    /// Each declared help token, with the value of its setting, or `None` when the setting has no value.
    pub tokens: BTreeMap<String, Option<String>>,
    /// Each `bool` setting (`pkg.<package>.<key>`) that a `hiddenWhen` of a topic of its package names.
    pub conditions: BTreeMap<String, bool>,
}

/// The values for `app` from the settings that the start resolved (`PackageConfig`, the values that `config.get` reads):
/// each declared help token, and each `bool` setting of `conditions`.
#[must_use]
pub fn help_values_of(packages: &ClientPackages, conditions: &BTreeSet<String>, config: &PackageConfig) -> HelpValues {
    let mut values = HelpValues::default();
    for package in packages {
        let Ok(name) = PackageName::parse(&package.name) else { continue };
        // A key outside the package's own settings has no value here, whatever the manifest says.
        let own = format!("pkg.{}.", package.name);
        let setting = |full: &str| full.strip_prefix(&own).and_then(|key| config.get(&name, key)).flatten();
        for (token, full) in &package.help_tokens {
            let value = setting(full).and_then(serde_json::Value::as_str).map(str::to_owned);
            values.tokens.insert(token.clone(), value);
        }
        for full in package.config_bools.iter().filter(|full| conditions.contains(*full)) {
            let on = setting(full).and_then(serde_json::Value::as_bool).unwrap_or(false);
            values.conditions.insert(full.clone(), on);
        }
    }
    values
}

/// The condition keys (`pkg.<package>.<key>`, with no `!`) that the `hiddenWhen` of the topics of `packages` name, read
/// from the help directories of the packages under the app `app`. A topic names a setting of its own package only
/// (ruling 29): another key is not in the set. A help directory that cannot be read gives a warning
/// (`help_unreadable`) and no key (the build of the app checks the help files; a prebuilt app has none). This fails open:
/// with no key, the answer has no value for that condition, and the client then shows each topic that the condition
/// would hide. A condition only hides help text, so it guards nothing.
#[must_use]
pub fn help_conditions_of(app: &std::path::Path, packages: &ClientPackages) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for package in packages {
        let Some(help) = &package.help else { continue };
        let read = match read_help_topics(app, &package.name, &package.dir, help) {
            Ok(read) => read,
            Err(error) => {
                tracing::warn!(code = "help_unreadable", package = %package.name, %error, "help_unreadable: the help topics cannot be read");
                continue;
            }
        };
        let own = format!("pkg.{}.", package.name);
        for when in read.topics.iter().filter_map(|topic| topic.hidden_when.as_deref()) {
            let key = when.strip_prefix('!').unwrap_or(when);
            if key.starts_with(&own) {
                keys.insert(key.to_string());
            }
        }
    }
    keys
}

/// The help values of `app` with the settings `config`, on this thread: it reads the help files, so an async caller uses
/// [`help_values_for`].
#[must_use]
pub fn help_values_now(app: &App, config: &PackageConfig) -> HelpValues {
    let packages = app.client_packages();
    let conditions = help_conditions_of(&app.dir, &packages);
    help_values_of(&packages, &conditions, config)
}

/// The help values of `app` with the settings `config`. The lookup of the companions and the help files are read on a
/// blocking thread.
pub async fn help_values_for(app: &App, config: &Arc<PackageConfig>) -> HelpValues {
    let (app, config) = (app.clone(), config.clone());
    let joined = ferrobase_log::spawn_blocking(move || help_values_now(&app, &config)).await;
    joined.unwrap_or_else(|error| {
        tracing::warn!(code = "help_values_unavailable", %error, "help_values_unavailable: the help values could not be read");
        HelpValues::default()
    })
}

/// The help values that the routes answer now: the value of the live generation of `serve`, or the value of the backend
/// that runs in `dev`.
pub type HelpSource = Arc<dyn Fn() -> Arc<HelpValues> + Send + Sync>;

/// What the route needs: the values, the caller source and the rule of plain HTTP.
pub struct HelpRoutes {
    /// The values that the answer holds.
    pub values: HelpSource,
    /// Who the bearer of a request is.
    pub caller: Arc<dyn RouteCaller>,
    /// The rule of plain HTTP.
    pub plain_http: PlainHttpPeers,
}

/// `GET /api/packages/help-values` (ruling 28): a core route, so it answers before the dispatch of a package.
pub fn router(routes: Arc<HelpRoutes>) -> Router {
    Router::new()
        .route(HELP_VALUES_PATH, get(answer).fallback(other_method))
        .with_state(routes)
        .layer(axum::middleware::map_response(finish))
}

/// Another verb than `GET` (and `HEAD`): the JSON 405 of the core routes, with `Allow` (final review of 4e, M2).
async fn other_method() -> Response {
    let mut response = refuse(405, "method_not_allowed", "this path has no route for this method");
    response.headers_mut().insert(axum::http::header::ALLOW, HeaderValue::from_static("GET, HEAD"));
    response
}

async fn answer(State(routes): State<Arc<HelpRoutes>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let (parts, _body) = request.into_parts();
    match admit(&routes, &parts, peer.ip()).await {
        Ok(()) => json_answer(&(routes.values)()),
        Err(refusal) => *refusal,
    }
}

/// The checks of a request, in the order of the other core routes: the caller source, the plain HTTP rule, the bearer and
/// the scope `read` (the answer carries data). Only a signed-in user passes.
async fn admit(routes: &HelpRoutes, parts: &axum::http::request::Parts, peer: IpAddr) -> Result<(), Box<Response>> {
    let headers = &parts.headers;
    if let Err(refusal) = routes.caller.admit(request_client(routes.caller.as_ref(), headers, peer)) {
        return Err(Box::new(refused(&refusal)));
    }
    if insecure_bearer(&routes.plain_http, parts, peer) {
        return Err(Box::new(refuse(403, "insecure_transport", INSECURE_TRANSPORT)));
    }
    let Some(token) = bearer(headers)? else {
        return Err(Box::new(refuse(401, "invalid_token", "sign in to read the help values")));
    };
    caller_with(routes.caller.as_ref(), &token, ScopeNeed::Read).await?;
    Ok(())
}

fn json_answer(values: &HelpValues) -> Response {
    let text = serde_json::to_string(values).unwrap_or_else(|_| r#"{"tokens":{},"conditions":{}}"#.to_string());
    let mut response = Response::new(Body::from(text));
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}
