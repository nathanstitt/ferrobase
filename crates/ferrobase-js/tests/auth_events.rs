//! `ctx.auth.events` of server code (the read of the auth event log by managers, Task 4, a security task; ruling 7): the side
//! request `auth.events` is served only in a route call with a caller and in a call of `rpc.define`, for the caller of
//! the call, read again first; an API token is `forbidden`; each other call is `unavailable_here`; `ctx.admin` has no
//! read of the auth event log; the filter is checked in the JS half and again in Rust.
//!
//! The service is the recording one of `support` (an `admin` caller gets a page, each other caller `forbidden`). The
//! binary's service, with the real reader and class G, has its own test (`crates/ferrobase/tests/auth_events_call.rs`).
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, SessionKindValue, SessionValues, User, test_id};
use ferrobase_js::auth_events::AuthEventsFilter;
use ferrobase_js::rpc::{RpcAnswer, RpcFailure, RpcRequest};
use ferrobase_js::{
    CallerCheck, CallerGone, Pool, Recheck, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody,
    RouteScopes,
};
use serde_json::{Value as Json, json};
use support::{HANG_GUARD, RecordingEvents, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with};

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

/// The code of each test: `run(label, work)` answers the page, or `{ code, message }` of the throw.
const CODE: &str = "import { routes, rpc, jobs, hooks, db, reject } from 'ferrobase:server'
const run = async (work) => { try { return await work() } catch (error) { return { code: error.code ?? error.name, message: error.message } } }
const raw = async (fields) => JSON.parse(await __test.request(JSON.stringify({ op: 'auth.events', h: 1, ...fields })))
routes.get('/events', async (request, ctx) => Response.json(await run(() => ctx.auth.events({ user: 'u1', limit: 5 }))))
routes.get('/events-none', async (request, ctx) => Response.json(await run(() => ctx.auth.events())))
routes.get('/events-public', async (request, ctx) => Response.json(await run(() => ctx.auth.events({}))), { public: true })
routes.get('/admin-auth', async (request, ctx) => Response.json({ admin: Object.keys(ctx.admin), auth: Object.keys(ctx.auth) }))
routes.get('/bad/:case', async (request, ctx) => {
    const filters = {
        array: [1],
        text: 'x',
        extra: { since: 1, other: 2 },
        float: { since: 1.5 },
        user: { user: 5 },
        getter: Object.defineProperty({}, 'user', { get: () => 'x', enumerable: true }),
    }
    return Response.json(await run(() => ctx.auth.events(filters[ctx.params.case])))
})
routes.get('/raw/:case', async (request, ctx) => {
    const cases = { extra: { other: 1 }, float: { since: 1.5 }, text: { limit: '5' }, user: { user: 5 } }
    return Response.json(await raw(cases[ctx.params.case]))
})
routes.get('/cap', async (request, ctx) => {
    const held = []
    for (let i = 0; i < 8; i++) held.push(ctx.auth.events({}))
    const ninth = await run(() => ctx.auth.events({}))
    // The call stays open until the held reads end: the end of a call drops the reads that did not start.
    await Promise.all(held)
    return Response.json(ninth)
})
rpc.define('notes.events', async (args, ctx) => run(() => ctx.auth.events({ event: 'sign_in' })))
jobs.define('raw', async () => raw({}))
jobs.define('has', async (ctx) => ctx.auth === undefined)
hooks.before('notes/notes', 'create', async () => {
    const answer = await raw({})
    throw reject('seen', answer.error.code)
})
jobs.define('hook', async () => {
    try { await db.create('notes/notes', {}); return 'created' } catch (error) { return `${error.code}:${error.reason}:${error.message}` }
})
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn user(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

/// A caller with the role `role`, signed in with a session, with no recheck.
fn caller(name: &str, role: &str) -> RouteIdentity {
    RouteIdentity { user: user(name, role), scopes: None, mark: None, session: None, recheck: None }
}

fn limits() -> RouteLimits {
    RouteLimits {
        call: Duration::from_secs(10),
        call_wall: Duration::from_secs(30),
        stream_call: Duration::from_secs(10),
        wait: Duration::ZERO,
    }
}

struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    events: Arc<RecordingEvents>,
}

/// A server of `CODE`; with `attach`, the pool has the recording read of the auth event log.
fn server_with(attach: bool) -> Server {
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(CODE), Arc::new(schema()), shared_settings(1, 8), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    let events = Arc::new(RecordingEvents::default());
    if attach {
        pool.attach_auth_events(events.clone());
    }
    let runtime = tokio_runtime_with(&collect_events());
    Server { _dir: dir, pool, runtime, events }
}

fn server() -> Server {
    server_with(true)
}

impl Server {
    /// The JSON body of the `GET` route `path` of `caller`; the answer must be 200.
    fn get(&self, path: &str, caller: Option<RouteIdentity>) -> Json {
        self.runtime.block_on(self.get_async(path, caller))
    }

    /// `get` as a future, for a test that does more while the call runs.
    async fn get_async(&self, path: &str, caller: Option<RouteIdentity>) -> Json {
        let matched = match self.pool.find_route("notes", "GET", path) {
            RouteLookup::Found(found) => found,
            other => panic!("GET {path} finds no route: {other:?}"),
        };
        let request = RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller,
            client: None,
            body: None,
            request_id: "request-1".to_string(),
            session_slot: None,
        };
        let answer = tokio::time::timeout(HANG_GUARD, self.pool.route(request, limits())).await.expect("the route answers");
        // The answer comes at the head, before the call frees its place: the next call waits no time for one.
        support::free_places(&self.pool).await;
        let RouteResponse::Head { status, body, .. } = answer else { panic!("an error answer for {path}") };
        let RouteResponseBody::Bytes(bytes) = body else { panic!("a body in memory for {path}") };
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
        serde_json::from_slice(&bytes).unwrap()
    }

    /// The call of `notes.events` as `identity`.
    fn rpc(&self, identity: RouteIdentity) -> Result<RpcAnswer, RpcFailure> {
        let found = self.pool.find_function("notes.events").expect("the function");
        let pool = self.pool.clone();
        let request =
            RpcRequest { args: json!({}), call_id: "call-1".to_string(), request_id: "request-1".to_string(), identity, client: None };
        self.runtime
            .block_on(async move { tokio::time::timeout(HANG_GUARD, pool.rpc(found, request, limits())).await.expect("the call answers") })
    }

    /// The JSON result of the job `name`.
    fn job(&self, name: &str) -> Json {
        let pool = self.pool.clone();
        let name = name.to_string();
        let result = self
            .runtime
            .block_on(async move { tokio::time::timeout(HANG_GUARD, pool.run_for_tests(&name, "{}")).await.expect("the job ends") });
        serde_json::from_str(&result.unwrap_or_else(|error| panic!("the job failed: {error:?}"))).unwrap()
    }
}

/// A recheck that gives `answer`, with the user `user` when the caller is there.
struct FixedCheck(Result<RouteIdentity, CallerGone>);

impl CallerCheck for FixedCheck {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        self.0.clone()
    }
}

fn rechecked(base: RouteIdentity, answer: Result<RouteIdentity, CallerGone>) -> RouteIdentity {
    RouteIdentity { recheck: Some(Recheck(Arc::new(FixedCheck(answer)))), ..base }
}

/// T1: a manager's route call gets the page of the service, for the caller of the call, with the filter that the route
/// gave; a member gets `forbidden`. No filter at all is an empty filter.
#[test]
fn a_route_call_reads_for_its_caller() {
    let server = server();
    let page = server.get("/events", Some(caller("manager", "admin")));
    assert_eq!(page, json!({ "events": [{ "id": 7, "event": "sign_in", "user": test_id("manager") }], "next": null }));
    let member = server.get("/events", Some(caller("member", "member")));
    assert_eq!(member["code"], "forbidden", "{member}");
    let calls = server.events.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0.user.id.to_string(), test_id("manager"));
    assert_eq!(calls[0].1, AuthEventsFilter { user: Some("u1".to_string()), limit: Some(5), ..AuthEventsFilter::default() });
    assert_eq!(calls[1].0.user.id.to_string(), test_id("member"));
    assert_eq!(server.get("/events-none", Some(caller("manager", "admin")))["next"], Json::Null);
    assert_eq!(server.events.calls()[2].1, AuthEventsFilter::default());
}

/// T2: a call of `rpc.define` reads for its caller too.
#[test]
fn an_rpc_call_reads_for_its_caller() {
    let server = server();
    let answer = server.rpc(caller("manager", "admin")).unwrap_or_else(|failure| panic!("{failure:?}"));
    let page = answer.value;
    assert_eq!(page["events"][0]["user"], test_id("manager"), "{page}");
    assert_eq!(server.events.calls()[0].1, AuthEventsFilter { event: Some("sign_in".to_string()), ..AuthEventsFilter::default() });
}

/// T3: a public route with no caller, a job and a hook get `unavailable_here`, and the service is never called. A job and
/// a hook have no `ctx.auth`; the raw request of each is refused by Rust. The twin: the same raw request in a route with a
/// caller reaches the service.
#[test]
fn a_call_with_no_caller_is_unavailable_here() {
    let server = server();
    let public = server.get("/events-public", None);
    assert_eq!(public["code"], "unavailable_here", "{public}");
    assert_eq!(server.job("raw")["error"]["code"], "unavailable_here");
    assert_eq!(server.job("has"), json!(true), "a job has no ctx.auth");
    let hook = server.job("hook");
    assert!(hook.as_str().unwrap().starts_with("rejected:seen:unavailable_here"), "{hook}");
    assert!(server.events.calls().is_empty(), "no call reached the service");
    assert_eq!(server.get("/events", Some(caller("manager", "admin")))["next"], Json::Null, "the twin");
    assert_eq!(server.events.calls().len(), 1);
}

/// T4: an API token gets `forbidden`, also a token of a superuser's user and a token that the recheck gives; the service
/// is never called. The twin: the same user with a session reads.
#[test]
fn an_api_token_is_forbidden() {
    let server = server();
    let scoped = RouteIdentity { scopes: Some(RouteScopes { read: true, write: true }), ..caller("manager", "admin") };
    let kind = User { session: SessionValues::of(SessionKindValue::ApiToken, false), ..user("manager", "admin") };
    let by_kind = RouteIdentity { user: kind.clone(), ..caller("manager", "admin") };
    let fresh_token = rechecked(caller("manager", "admin"), Ok(RouteIdentity { user: kind, ..caller("manager", "admin") }));
    for identity in [scoped, by_kind, fresh_token] {
        let answer = server.get("/events", Some(identity.clone()));
        assert_eq!(answer["code"], "forbidden", "{identity:?}: {answer}");
        assert!(answer["message"].as_str().unwrap().contains("API token"), "{answer}");
    }
    assert!(server.events.calls().is_empty(), "no token reached the service");
    assert_eq!(server.get("/events", Some(caller("manager", "admin")))["next"], Json::Null, "the twin");
}

/// T4b: only the caller of a sign-in session or of an impersonation session reads; each other kind of session (here the
/// kinds `server` and `package`, also when the recheck gives it) is `forbidden` and never reaches the service. The twin: an
/// impersonation caller reaches the service.
#[test]
fn only_a_sign_in_or_an_impersonation_session_reads() {
    let server = server();
    let of_kind = |kind| User { session: SessionValues::of(kind, false), ..user("manager", "admin") };
    let by_kind = RouteIdentity { user: of_kind(SessionKindValue::Server), ..caller("manager", "admin") };
    let fresh_server =
        rechecked(caller("manager", "admin"), Ok(RouteIdentity { user: of_kind(SessionKindValue::Server), ..caller("manager", "admin") }));
    // A package session, also of a role that reads with a session of its own: it reads no event, so no operator event.
    let by_package = RouteIdentity { user: of_kind(SessionKindValue::Package), ..caller("manager", "admin") };
    for identity in [by_kind, fresh_server, by_package] {
        let answer = server.get("/events", Some(identity.clone()));
        assert_eq!(answer["code"], "forbidden", "{identity:?}: {answer}");
    }
    assert!(server.events.calls().is_empty(), "no server or package kind reached the service");
    let impersonation = RouteIdentity { user: of_kind(SessionKindValue::Impersonation), ..caller("manager", "admin") };
    assert_eq!(server.get("/events", Some(impersonation))["next"], Json::Null, "the twin");
    assert_eq!(server.events.calls().len(), 1);
}

/// T5: the caller is read again first: a caller whose session ended gets `session_ended`, a fault `server_busy`; the
/// service gets the fresh caller (here a role that changed), not the caller at the start of the call.
#[test]
fn the_caller_is_read_again_first() {
    let server = server();
    let ended = server.get("/events", Some(rechecked(caller("manager", "admin"), Err(CallerGone::Ended))));
    assert_eq!(ended["code"], "session_ended", "{ended}");
    let fault = server.get("/events", Some(rechecked(caller("manager", "admin"), Err(CallerGone::Fault))));
    assert_eq!(fault["code"], "server_busy", "{fault}");
    assert!(server.events.calls().is_empty(), "a caller that is gone never reaches the service");
    let demoted = server.get("/events", Some(rechecked(caller("manager", "admin"), Ok(caller("manager", "member")))));
    assert_eq!(demoted["code"], "forbidden", "the role of now: {demoted}");
    assert_eq!(server.events.calls()[0].0.user.role, "member");
}

/// T6: `ctx.admin` has no read of the auth event log: its only member is `db`; `ctx.auth` has `events`, and `users` and
/// `sessions` of the package-sessions design.
#[test]
fn ctx_admin_has_no_read_of_the_auth_event_log() {
    let server = server();
    assert_eq!(
        server.get("/admin-auth", Some(caller("manager", "admin"))),
        json!({ "admin": ["db"], "auth": ["events", "users", "sessions"] })
    );
}

/// T7: the JS half refuses a filter that is not a plain object of the six names with primitives; Rust refuses the same
/// raw requests again. Nothing reaches the service.
#[test]
fn a_bad_filter_is_refused_in_js_and_in_rust() {
    let server = server();
    let manager = || Some(caller("manager", "admin"));
    for case in ["array", "text", "float", "user", "getter"] {
        let answer = server.get(&format!("/bad/{case}"), manager());
        assert_eq!(answer["code"], "TypeError", "{case}: {answer}");
    }
    let extra = server.get("/bad/extra", manager());
    assert_eq!(
        (extra["code"].as_str(), extra["message"].as_str()),
        (Some("invalid_request"), Some("other is not a filter of ctx.auth.events"))
    );
    for (case, message) in [
        ("extra", "other is not a filter of ctx.auth.events"),
        ("float", "since must be a whole number from 1 to 9223372036854775807"),
        ("text", "limit must be a whole number from 1 to 100"),
        ("user", "user must be a string"),
    ] {
        let answer = server.get(&format!("/raw/{case}"), manager());
        assert_eq!(answer["error"]["code"], "invalid_request", "{case}: {answer}");
        assert!(answer["error"]["message"].as_str().unwrap().contains(message), "{case}: {answer}");
    }
    assert!(server.events.calls().is_empty(), "no bad filter reached the service");
}

/// T8: with no service attached, `ctx.auth.events` throws `unavailable_here`.
#[test]
fn no_service_is_unavailable_here() {
    let server = server_with(false);
    let answer = server.get("/events", Some(caller("manager", "admin")));
    assert_eq!(answer["code"], "unavailable_here", "{answer}");
    assert!(answer["message"].as_str().unwrap().contains("needs a server"), "{answer}");
}

/// T9: a call has as many reads in flight as it has fetches (8), as `mail.send` does; the one past is `limit_exceeded`
/// and never reaches the service.
#[test]
fn reads_in_flight_are_capped_in_one_call() {
    let server = server();
    server.events.hold();
    let released = async {
        server.events.arrived(8).await;
        assert_eq!(server.events.calls().len(), 8, "the eight held reads reached the service");
        server.events.release();
    };
    let (answer, ()) =
        server.runtime.block_on(async { tokio::join!(server.get_async("/cap", Some(caller("manager", "admin"))), released) });
    assert_eq!(answer["code"], "limit_exceeded", "{answer}");
    assert_eq!(server.events.calls().len(), 8, "the ninth never reached the service");
    // The twin: with nothing held, the permits of the ended call are free and a read works.
    assert_eq!(server.get("/events", Some(caller("manager", "admin")))["next"], Json::Null);
}
