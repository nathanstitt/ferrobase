//! The routes of each package below `/api/<package>/` (plan 4a-2, Task 5): an app with the packages `notes` and `crm`,
//! each with `GET /hello` that answers its own name. Each package answers its own route; a first segment that is no
//! package of the generation (the reserved `app`, a name with an upper-case letter or an underscore, a valid name that
//! no package has) is the 404 JSON of `/api/{*rest}`; a core route keeps its path.
//!
//! The server is the route router of `ferrobase::routes_http`, with the router of auth beside it for the core route.
//! A request goes to the router with `oneshot`.
//!
//! Test rules: no sleep, no bound on elapsed time. `HANG_GUARD` is a failure path only.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use ferrobase::routes_http::{NoCallers, RouteService, RouteSettings, router};
use ferrobase_auth::http::{HttpState, api_without_rest};
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_js::{JobSettings, PoolSettings};
use ferrobase_sync::server::Hub;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::Value;

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

/// The text of the server code of a package whose `GET /hello` answers `name`.
fn hello_of(name: &str) -> String {
    format!("import {{ routes }} from 'ferrobase:server'\nroutes.get('/hello', async () => new Response('{name}'), {{ public: true }})\n")
}

/// The pool of an app with `notes` and `crm`, and the route router over it.
struct Scene {
    router: Router,
    /// The pool, the database and the copy of the fixture stay as long as the scene.
    _built: server_code::Built,
}

impl Scene {
    async fn start() -> Scene {
        let app = server_code::fixture_copy("routes");
        for name in ["notes", "crm"] {
            server_code::package_server::write_server(app.path(), name, "index.ts", &hello_of(name));
        }
        let bundle = server_code::built_bundle(app.path()).await;
        let schema_json = server_code::compiled_schema(app.path()).await;
        let pool = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 2,
            route_calls: 4,
            after_calls: 4,
            ..PoolSettings::default()
        };
        let jobs = JobSettings::for_pool(&pool);
        let built = server_code::start_built_with(app, &schema_json, bundle, pool, jobs).await;
        let current = built.pool.clone();
        let service = Arc::new(RouteService::new(
            Box::new(move || Some(current.clone())),
            Arc::new(NoCallers),
            RouteSettings::standard(Duration::from_secs(10)),
            "http://127.0.0.1".to_string(),
            built.clock.clone(),
        ));
        Scene { router: router(service), _built: built }
    }

    /// The router beside the router of auth, as the server serves them.
    async fn with_auth(self, auth: &TestAuth) -> Scene {
        let state = HttpState::new(auth.auth().clone(), Hub::new());
        Scene { router: self.router.merge(api_without_rest(state)), _built: self._built }
    }

    /// One `GET` of `path` from a loopback peer: the status and the text of the body.
    async fn get(&self, path: &str) -> (u16, String) {
        let mut request = axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:5000".parse::<SocketAddr>().unwrap()));
        let response = guard("a request", tower::ServiceExt::oneshot(self.router.clone(), request)).await.unwrap();
        let status = response.status().as_u16();
        let bytes = guard("a body", axum::body::to_bytes(response.into_body(), usize::MAX)).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }
}

/// The code and the message of the error body `text`.
fn error_of(text: &str) -> (String, String) {
    let body: Value = serde_json::from_str(text).unwrap_or_else(|error| panic!("{text:?} is not JSON: {error}"));
    let field = |name: &str| body["error"][name].as_str().unwrap_or_else(|| panic!("no {name} in {text}")).to_string();
    (field("code"), field("message"))
}

/// W1: each package answers its own route, though the two have one pattern.
#[tokio::test]
async fn each_package_answers_its_own() {
    let scene = Scene::start().await;
    assert_eq!(scene.get("/api/notes/hello").await, (200, "notes".to_string()));
    assert_eq!(scene.get("/api/crm/hello").await, (200, "crm".to_string()));
}

/// W2: a first segment that is no package of the generation is the 404 JSON of `/api/{*rest}`. The twin: the root of a
/// package with no route there is the 404 of the route service, with its own message.
#[tokio::test]
async fn other_first_segments_are_not_found() {
    let scene = Scene::start().await;
    let (status, text) = scene.get("/api/crm/hello").await;
    assert_eq!((status, text.as_str()), (200, "crm"), "the positive control");
    let mut rest = None;
    for path in ["/api/app/hello", "/api/Notes/hello", "/api/nothing/hello", "/api/no_te/hello"] {
        let (status, text) = scene.get(path).await;
        assert_eq!(status, 404, "{path}");
        let error = error_of(&text);
        assert_eq!(error.0, "not_found", "{path}");
        assert_eq!(*rest.get_or_insert(error.clone()), error, "{path} has the answer of the other paths");
    }
    let (status, text) = scene.get("/api/notes").await;
    assert_eq!(status, 404);
    let service = error_of(&text);
    assert_eq!(service, ("not_found".to_string(), "no such route".to_string()));
    assert_ne!(Some(service), rest, "the root of a package is not the answer of `/api/{{*rest}}`");
}

/// W3: a core route keeps its path, beside the one route of the packages.
#[tokio::test]
async fn core_routes_keep_their_paths() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let scene = Scene::start().await.with_auth(&auth).await;
    let (status, text) = scene.get("/api/auth/config").await;
    assert_eq!(status, 200, "{text}");
    let (status, text) = scene.get("/api/auth/nothing").await;
    assert_eq!((status, error_of(&text).0.as_str()), (404, "not_found"), "{text}");
    assert_eq!(scene.get("/api/notes/hello").await, (200, "notes".to_string()));
}
