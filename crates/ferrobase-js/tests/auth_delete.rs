//! `auth.admin.remove` and `auth.removeSelf` of server code (plan offboard, rulings C4 and C6; fix round 1 of Task 5,
//! a security fix): the pool refuses an API token and an impersonation session with `not_allowed` before the service,
//! also when the recheck of the caller gives one; a caller of a sign-in session reaches the service. The service here
//! records each call. The binary's service, which refuses the same callers again in the auth ops, has its own test
//! (`crates/ferrobase/tests/offboard.rs`).
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, SessionKindValue, SessionValues, User, test_id};
use ferrobase_js::auth_delete::{AppAuthDelete, AuthDeleteFuture, AuthDeleteRequest, AuthDeleteTarget};
use ferrobase_js::{
    CallerCheck, CallerGone, Pool, Recheck, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody,
    RouteScopes,
};
use serde_json::{Value as Json, json};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "owner": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// `run(work)` answers the answer of the delete, or `{ code }` of the throw.
const CODE: &str = "import { routes, auth } from 'ferrobase:server'
const run = async (work) => { try { return { answer: await work() } } catch (error) { return { code: error.code ?? error.name } } }
routes.get('/remove', async () => Response.json(await run(() => auth.admin.remove('target'))))
routes.get('/leave', async () => Response.json(await run(() => auth.removeSelf())))
";

/// The recording service: each call gives an empty answer.
#[derive(Default)]
struct RecordingDelete {
    calls: Mutex<Vec<(RouteIdentity, AuthDeleteTarget)>>,
}

impl RecordingDelete {
    fn calls(&self) -> Vec<(RouteIdentity, AuthDeleteTarget)> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl AppAuthDelete for RecordingDelete {
    fn delete(&self, caller: RouteIdentity, _package: PackageName, request: AuthDeleteRequest) -> AuthDeleteFuture {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push((caller, request.target));
        Box::pin(async { Ok(json!({ "reassigned": {}, "packages": {}, "dryRun": false })) })
    }
}

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn user(kind: SessionKindValue) -> User {
    User { session: SessionValues::of(kind, false), ..ferrobase_data::test_user(test_id("manager"), "admin") }
}

/// The manager, signed in with a session, with no recheck.
fn caller() -> RouteIdentity {
    RouteIdentity { user: user(SessionKindValue::User), scopes: None, mark: None, session: Some("s1".to_string()), recheck: None }
}

/// A recheck that gives `answer`.
struct FixedCheck(RouteIdentity);

impl CallerCheck for FixedCheck {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        Ok(self.0.clone())
    }
}

struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    deletes: Arc<RecordingDelete>,
}

fn server() -> Server {
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(CODE), Arc::new(schema()), shared_settings(1, 8), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    let deletes = Arc::new(RecordingDelete::default());
    pool.attach_auth_delete(deletes.clone());
    Server { _dir: dir, pool, runtime: tokio_runtime_with(&collect_events()), deletes }
}

impl Server {
    /// The JSON body of the `GET` route `path` of `caller`; the answer must be 200.
    fn get(&self, path: &str, caller: RouteIdentity) -> Json {
        let matched = match self.pool.find_route("notes", "GET", path) {
            RouteLookup::Found(found) => found,
            other => panic!("GET {path} finds no route: {other:?}"),
        };
        let request = RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: Some(caller),
            client: None,
            body: None,
            request_id: "request-1".to_string(),
            session_slot: None,
        };
        let limits = RouteLimits {
            call: Duration::from_secs(10),
            call_wall: Duration::from_secs(30),
            stream_call: Duration::from_secs(10),
            wait: Duration::ZERO,
        };
        let answer = self
            .runtime
            .block_on(async { tokio::time::timeout(HANG_GUARD, self.pool.route(request, limits)).await.expect("the route answers") });
        // The answer comes at the head, before the call frees its place: the next call waits no time for one.
        support::wait_for_free_places(&self.pool);
        let RouteResponse::Head { status, body, .. } = answer else { panic!("an error answer for {path}") };
        let RouteResponseBody::Bytes(bytes) = body else { panic!("a body in memory for {path}") };
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
        serde_json::from_slice(&bytes).unwrap()
    }
}

/// An API token (by its scopes or by its session kind) and an impersonation session are `not_allowed` for both deletes,
/// also when the recheck gives such a caller, and never reach the service. The twin: a sign-in caller reaches it.
#[test]
fn an_api_token_and_an_impersonation_session_cannot_delete() {
    let server = server();
    let scoped = RouteIdentity { scopes: Some(RouteScopes { read: true, write: true }), ..caller() };
    let token_kind = RouteIdentity { user: user(SessionKindValue::ApiToken), ..caller() };
    let impersonation = RouteIdentity { user: user(SessionKindValue::Impersonation), ..caller() };
    let fresh_impersonation = RouteIdentity { recheck: Some(Recheck(Arc::new(FixedCheck(impersonation.clone())))), ..caller() };
    for path in ["/remove", "/leave"] {
        for identity in [scoped.clone(), token_kind.clone(), impersonation.clone(), fresh_impersonation.clone()] {
            let answer = server.get(path, identity.clone());
            assert_eq!(answer, json!({ "code": "not_allowed" }), "{path} {identity:?}");
        }
    }
    assert!(server.deletes.calls().is_empty(), "no refused caller reached the service");
    assert_eq!(server.get("/remove", caller())["answer"]["dryRun"], false, "the twin");
    assert_eq!(server.get("/leave", caller())["answer"]["dryRun"], false, "the twin");
    let targets: Vec<AuthDeleteTarget> = server.deletes.calls().into_iter().map(|(_, target)| target).collect();
    assert_eq!(targets, [AuthDeleteTarget::User("target".to_string()), AuthDeleteTarget::OwnAccount]);
}
