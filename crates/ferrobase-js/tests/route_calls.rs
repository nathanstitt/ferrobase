//! Route calls on the shared threads (plan 3b, Task 12, a security task): the request and its params, the views of a
//! route (`ctx.db` acts for the caller, `ctx.admin.db` has full authority, the global `db` has no place), the scopes
//! of a token, the error map, the bodies in and out, the place and the wait, the cut of a call, the span, and the
//! caller in the origin of a write.
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer (no limit comes by real time). A test
//! waits on a result, on a count of the pool, or on a request that the pool recorded. `HANG_GUARD` is a failure path.
use crate::data_support;
use crate::support;

use std::io;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookTimer, Op, Options, PackageName, Row, RowId, Schema, User, Value, test_id,
};
use ferrobase_js::{
    BodyEnd, Bundle, CallerCheck, CallerGone, Class, ClientAddress, EngineCounts, Pool, PoolSettings, Recheck, RouteBody, RouteIdentity,
    RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody, RouteScopes,
};
use serde_json::{Value as Json, json};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "invoices": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "total": { "type": "int", "required": false, "write": { "_or": [] } }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "ledger": {
            "fields": {
                "title": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "vault": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_user": { "role": { "_eq": "admin" } } },
                "create": {},
                "update": {},
                "delete": {}
            }
        }
    }
}"#;

const PRELUDE: &str = "import { routes, jobs, hooks, db, can, authorize, kv, log, reject } from 'ferrobase:server'
jobs.define('noop', () => null)
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn collection(name: &str) -> CollectionName {
    CollectionName::parse(name).unwrap()
}

fn alice_id() -> String {
    test_id("alice")
}

fn bob_id() -> String {
    test_id("bob")
}

fn user(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

/// Alice, a member, who signed in with a session (no scopes).
fn alice() -> RouteIdentity {
    RouteIdentity { user: user("alice", "member"), scopes: None, mark: None, session: None, recheck: None }
}

fn limits() -> RouteLimits {
    RouteLimits {
        call: Duration::from_secs(10),
        call_wall: Duration::from_secs(30),
        stream_call: Duration::from_secs(10),
        wait: Duration::ZERO,
    }
}

fn settings() -> PoolSettings {
    shared_settings(1, 8)
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    after: Arc<ferrobase_js::Jobs>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
}

fn server(code: &str) -> Server {
    server_with(code, settings())
}

fn server_with(code: &str, settings: PoolSettings) -> Server {
    server_timed(code, settings, TestTimer::held())
}

/// As `server_with`, with the clock `timer` for the limits of the pool and of the database.
fn server_timed(code: &str, settings: PoolSettings, timer: Arc<dyn HookTimer>) -> Server {
    server_of(bundle(&format!("{PRELUDE}{code}")), settings, timer)
}

/// As `server_with`, with a bundle that the test made (for example with a `routeMemoryMb`).
fn server_of(bundle: Bundle, settings: PoolSettings, timer: Arc<dyn HookTimer>) -> Server {
    let events = collect_events();
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio_runtime_with(&events);
    let after = {
        let _in = runtime.enter();
        support::after_runner(&pool, &db)
    };
    Server { _dir: dir, db, pool, after, runtime, events }
}

impl Server {
    /// The request of `method` and `path` of `caller`, matched in the table of the pool.
    fn request(&self, method: &str, path: &str, caller: Option<RouteIdentity>, body: Option<RouteBody>) -> RouteRequest {
        self.request_in("notes", method, path, caller, body)
    }

    /// The same, for a route of the package `package`.
    fn request_in(&self, package: &str, method: &str, path: &str, caller: Option<RouteIdentity>, body: Option<RouteBody>) -> RouteRequest {
        let matched = match self.pool.find_route(package, method, path) {
            RouteLookup::Found(found) => found,
            other => panic!("{method} {path} finds no route: {other:?}"),
        };
        RouteRequest {
            matched,
            method: method.to_string(),
            url: format!("https://app.test{path}"),
            headers: vec![("x-test".to_string(), "one".to_string())],
            caller,
            client: None,
            body,
            request_id: "request-1".to_string(),
            session_slot: None,
        }
    }

    /// Runs the route call of `request`; a call that gives no answer in `HANG_GUARD` fails the test.
    fn route_request(&self, request: RouteRequest) -> RouteResponse {
        let pool = self.pool.clone();
        self.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, pool.route(request, limits())).await {
                Ok(answer) => answer,
                Err(_) => panic!("the route did not answer in {HANG_GUARD:?}"),
            }
        })
    }

    fn route(&self, method: &str, path: &str, caller: Option<RouteIdentity>) -> RouteResponse {
        self.route_request(self.request(method, path, caller, None))
    }

    /// The same, as a task: the test goes on while the call runs.
    fn spawn_route(&self, request: RouteRequest) -> tokio::task::JoinHandle<RouteResponse> {
        let pool = self.pool.clone();
        ferrobase_log::spawn_on(self.runtime.handle(), async move { pool.route(request, limits()).await })
    }

    /// The text of the field `field` of the row `id`, or `None` for no row.
    fn row_text(&self, name: &str, id: &str, field: &str) -> Option<String> {
        let row = self.db.get_record(&Authority::Full, &collection(name), &RowId::from(id)).unwrap()?;
        match row.get(field) {
            Some(Value::Text(text)) => Some(text.clone()),
            _ => None,
        }
    }

    fn insert(&self, name: &str, id: &str, title: &str, owner: Option<&str>) {
        let mut row: Row = [("id".to_string(), Value::Text(test_id(id))), ("title".to_string(), Value::Text(title.to_string()))].into();
        if let Some(owner) = owner {
            row.insert("owner".to_string(), Value::Text(owner.to_string()));
        }
        self.db.write_as(&Authority::Full, vec![Op::Insert { collection: collection(name), row }]).unwrap();
    }

    fn count(&self, table: &str) -> i64 {
        let sql = match table {
            "_jobs" => "SELECT count(*) FROM _jobs",
            "_kv" => "SELECT count(*) FROM _kv",
            other => panic!("no count statement for {other}"),
        };
        self.db.read_for_tests(move |conn| conn.query_row(sql, [], |row| row.get(0))).unwrap()
    }

    fn count_notes_of(&self, owner: &str) -> i64 {
        let owner = owner.to_string();
        self.db
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM \"notes_notes\" WHERE owner = ?1", [owner], |row| row.get(0)))
            .unwrap()
    }
}

/// The status, the headers and the whole body of a `Head` answer.
fn head(server: &Server, answer: RouteResponse) -> (u16, Vec<(String, String)>, Vec<u8>) {
    match answer {
        RouteResponse::Head { status, headers, body, .. } => {
            let bytes = server.runtime.block_on(read_all(body)).expect("the body of the answer is whole");
            (status, headers, bytes)
        }
        RouteResponse::Error { status, code, message, .. } => panic!("an error answer: {status} {code}: {message}"),
    }
}

/// The JSON body of a `Head` answer with the status `status`.
fn json_of(server: &Server, answer: RouteResponse, status: u16) -> Json {
    let (got, _, bytes) = head(server, answer);
    assert_eq!(got, status, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("the body {} is not JSON: {error}", String::from_utf8_lossy(&bytes)))
}

/// The status, the code and the other fields of an `Error` answer.
fn error_of(answer: RouteResponse) -> (u16, String, String, Option<String>, Option<String>) {
    match answer {
        RouteResponse::Error { status, code, message, field, reason, .. } => (status, code, message, field, reason),
        RouteResponse::Head { status, .. } => panic!("a head answer: {status}"),
    }
}

async fn read_all(body: RouteResponseBody) -> Result<Vec<u8>, io::Error> {
    match body {
        RouteResponseBody::Empty => Ok(Vec::new()),
        RouteResponseBody::Bytes(bytes) => Ok(bytes.to_vec()),
        RouteResponseBody::Stream(mut chunks) => {
            let mut all = Vec::new();
            loop {
                match tokio::time::timeout(HANG_GUARD, chunks.recv()).await {
                    Ok(Some(Ok(chunk))) => all.extend_from_slice(&chunk),
                    Ok(Some(Err(error))) => return Err(error),
                    Ok(None) => return Ok(all),
                    Err(_) => panic!("the body did not go on in {HANG_GUARD:?}"),
                }
            }
        }
    }
}

/// R1.
#[test]
fn a_route_gets_its_request_and_params_and_returns_json() {
    let server = server(
        "routes.get('/notes/:id', async (request, ctx) => Response.json({
    id: ctx.params.id, user: ctx.user.id, role: ctx.user.role, url: request.url, method: request.method,
    header: request.headers.get('x-test'), route: ctx.route,
}))",
    );
    let answer = server.route("GET", "/notes/n-7", Some(alice()));
    let RouteResponse::Head { status, headers, .. } = &answer else { panic!("not a head") };
    assert_eq!(*status, 200);
    assert!(headers.contains(&("content-type".to_string(), "application/json".to_string())), "{headers:?}");
    let body = json_of(&server, answer, 200);
    assert_eq!(
        body,
        json!({ "id": "n-7", "user": alice_id(), "role": "member", "url": "https://app.test/notes/n-7", "method": "GET",
                "header": "one", "route": "/notes/:id" })
    );
}

/// R2.
#[test]
fn ctx_db_reads_as_the_caller_and_admin_db_reads_all() {
    let server = server(
        "routes.get('/read/:id', async (request, ctx) => Response.json({
    caller: await ctx.db.get('notes/notes', ctx.params.id),
    admin: (await ctx.admin.db.get('notes/notes', ctx.params.id)).title,
    own: (await ctx.db.find('notes/notes', {})).length,
}))",
    );
    server.insert("notes/notes", "n1", "bob's note", Some(&bob_id()));
    let body = json_of(&server, server.route("GET", &format!("/read/{}", test_id("n1")), Some(alice())), 200);
    assert_eq!(body, json!({ "caller": null, "admin": "bob's note", "own": 0 }));
}

/// Lane g123, R11: `ctx.db` of a route aggregates as the caller, so a field with a field read rule is refused, also for the
/// owner of each row; `ctx.admin.db` has full authority and groups by it.
#[test]
fn ctx_db_cannot_aggregate_a_field_with_a_read_rule_and_admin_db_can() {
    let server = server(
        "routes.get('/agg', async (request, ctx) => {
    const query = { groupBy: ['title'], measures: [{ fn: 'count', as: 'n' }] }
    let caller = 'none'
    try { await ctx.db.aggregate('notes/ledger', query) } catch (error) { caller = error.code }
    let admin
    try { admin = await ctx.admin.db.aggregate('notes/ledger', query) } catch (error) { admin = error.code }
    return Response.json({ caller, admin })
})",
    );
    server.insert("notes/ledger", "l1", "mine", Some(&alice_id()));
    let body = json_of(&server, server.route("GET", "/agg", Some(alice())), 200);
    assert_eq!(body, json!({ "caller": "invalid_aggregate", "admin": [{ "group": ["mine"], "values": { "n": 1 } }] }));
}

/// Plan 4d, Task 5: raw SQL of a route (full authority) cannot read the record of seeding, and a seed request of a route is
/// refused; the twin: a statement on no `_` table is served.
#[test]
fn a_route_cannot_read_the_record_of_seeding() {
    let seed_request = r#"JSON.stringify({ op: 'seed.owned', name: 't', view: 'ctx', as: null, collection: 'notes/notes', id: 'x' })"#;
    let server = server(&format!(
        "routes.get('/seeded', async (request, ctx) => {{
    const code = async (run) => {{ try {{ await run(); return 'answered' }} catch (error) {{ return error.code }} }}
    return Response.json({{
        seeded: await code(() => ctx.admin.db.sql`SELECT * FROM _seeded`),
        runs: await code(() => ctx.admin.db.sql`SELECT * FROM _seed_runs`),
        request: JSON.parse(await __test.request({seed_request})).error?.code,
        twin: await code(() => ctx.admin.db.sql`SELECT 1 AS one`),
    }})
}})"
    ));
    let body = json_of(&server, server.route("GET", "/seeded", Some(alice())), 200);
    assert_eq!(body, json!({ "seeded": "forbidden_sql", "runs": "forbidden_sql", "request": "unavailable_here", "twin": "answered" }));
}

/// R3: the global `db` throws in a route, and Rust refuses a `global` request of the call (the text sent by a test native,
/// with no check in JS); the twin: the same text in a job is served.
#[test]
fn the_global_db_throws_in_a_route_and_rust_refuses_a_global_request() {
    let text = r#"JSON.stringify({ op: 'get', name: 'db.get', view: 'global', as: null, collection: 'notes/notes', id: 'x' })"#;
    let server = server(&format!(
        "routes.get('/global', async () => {{
    let thrown = null
    try {{ await db.get('notes/notes', 'x') }} catch (error) {{ thrown = {{ code: error.code, message: error.message }} }}
    return Response.json({{ thrown, raw: JSON.parse(await __test.request({text})) }})
}})
jobs.define('twin', async () => JSON.parse(await __test.request({text})))"
    ));
    let body = json_of(&server, server.route("GET", "/global", Some(alice())), 200);
    assert_eq!(body["thrown"]["code"], "unavailable_here");
    assert!(body["thrown"]["message"].as_str().unwrap().contains("ctx.db"), "{body}");
    assert_eq!(body["raw"]["error"]["code"], "unavailable_here", "{body}");
    assert!(body["raw"]["error"]["message"].as_str().unwrap().contains("ctx.db"), "{body}");
    let twin = server.runtime.block_on(server.pool.run_for_tests("twin", "null")).unwrap();
    assert_eq!(serde_json::from_str::<Json>(&twin).unwrap(), json!({ "record": null }));
}

/// R4: a request of the view `route` that names another user is refused by Rust.
#[test]
fn a_route_request_with_another_user_is_refused_by_rust() {
    let server = server(&format!(
        "routes.get('/other', async () => {{
    const ask = (view, as) => __test.request(JSON.stringify({{ op: 'get', name: 'x', view, as, collection: 'notes/notes', id: 'x' }}))
    const bob = {{ id: '{bob}', role: 'member' }}
    return Response.json({{
        route: JSON.parse(await ask('route', bob)),
        ctxAs: JSON.parse(await ask('ctx', bob)),
        ctxFull: JSON.parse(await ask('ctx', null)),
        routeNobody: JSON.parse(await ask('route', null)),
    }})
}})",
        bob = bob_id()
    ));
    let body = json_of(&server, server.route("GET", "/other", Some(alice())), 200);
    for name in ["route", "ctxAs", "ctxFull", "routeNobody"] {
        assert_eq!(body[name]["error"]["code"], "unavailable_here", "{name}: {body}");
    }
}

/// R4b: the role in the text of a `route` request is ignored: Rust reads as the caller, a member.
#[test]
fn the_role_in_a_route_request_text_is_ignored() {
    let server = server(&format!(
        "routes.get('/role', async () => {{
    const ask = (collection, view, role) => __test.request(JSON.stringify({{
        op: 'get', name: 'x', view, as: view === 'admin' ? null : {{ id: '{alice}', role }}, collection, id: '{vault}',
    }}))
    return Response.json({{
        claimed: JSON.parse(await ask('notes/vault', 'route', 'admin')),
        admin: JSON.parse(await ask('notes/vault', 'admin', 'admin')),
    }})
}})",
        alice = alice_id(),
        vault = test_id("v1")
    ));
    server.insert("notes/vault", "v1", "only admin", None);
    let body = json_of(&server, server.route("GET", "/role", Some(alice())), 200);
    assert_eq!(body["claimed"], json!({ "record": null }), "{body}");
    assert_eq!(body["admin"]["record"]["title"], "only admin", "{body}");
}

/// R5.
#[test]
fn a_public_route_with_no_caller_has_user_null_and_ctx_db_throws() {
    let server = server(
        "routes.get('/open', async (request, ctx) => {
    let thrown = null
    try { await ctx.db.get('notes/notes', 'x') } catch (error) { thrown = { code: error.code, message: error.message } }
    const raw = JSON.parse(await __test.request(JSON.stringify({ op: 'get', name: 'x', view: 'route', as: { id: 'a', role: 'member' }, collection: 'notes/notes', id: 'x' })))
    return Response.json({ user: ctx.user, thrown, raw: raw.error, admin: await ctx.admin.db.get('notes/notes', 'x') })
}, { public: true })",
    );
    let body = json_of(&server, server.route("GET", "/open", None), 200);
    assert_eq!(body["user"], Json::Null);
    assert_eq!(body["thrown"]["code"], "unavailable_here");
    assert!(body["thrown"]["message"].as_str().unwrap().contains("ctx.admin.db"), "{body}");
    assert_eq!(body["raw"]["code"], "unavailable_here", "Rust refuses the route view with no caller: {body}");
    assert_eq!(body["admin"], Json::Null);
}

/// R6: each code of ruling 13 and its status.
#[test]
fn each_error_code_maps_to_its_status_and_the_error_body() {
    let server = server(
        "routes.get('/e/:code', async (request, ctx) => {
    throw __test.fail(ctx.params.code, 'the message of ' + ctx.params.code, { field: 'title', reason: 'why' })
})",
    );
    let table = [
        ("rejected", 400),
        ("invalid_row", 400),
        ("rule_denied", 403),
        ("not_found", 404),
        ("invalid_token", 401),
        ("token_expired", 401),
        ("invalid_code", 400),
        ("conflict", 409),
        ("insufficient_scope", 403),
        ("server_busy", 503),
        ("hook_timeout", 503),
        ("too_large", 413),
        // Plan dav-4, Task 3e: a write whose guarded row changed in each attempt.
        ("write_conflict", 409),
    ];
    assert_eq!(table.len(), 13, "the table covers each code of ruling 13 and write_conflict");
    for (code, status) in table {
        let (got, got_code, message, field, reason) = error_of(server.route("GET", &format!("/e/{code}"), Some(alice())));
        assert_eq!((got, got_code.as_str()), (status, code));
        if code == "rule_denied" {
            assert_eq!(message, "this request is not permitted");
        } else {
            assert_eq!(message, format!("the message of {code}"), "{code}");
        }
        if code == "rejected" {
            assert_eq!((field.as_deref(), reason.as_deref()), (Some("title"), Some("why")));
        }
    }
    // A code of the app that is not in the table is a server error with the fixed message.
    let (status, code, message, ..) = error_of(server.route("GET", "/e/something_else", Some(alice())));
    assert_eq!((status, code.as_str(), message.as_str()), (500, "server_error", "the server could not answer this request"));
}

/// R16 (pre-flight B1): `jobs.enqueue`, `can`, `authorize` and `kv` send `ctx` or `tx` with `as: null`: they work in a
/// private and in a public route.
#[test]
fn enqueue_can_and_kv_work_in_a_private_and_a_public_route() {
    let work = format!(
        "async (request, ctx) => {{
    const who = {{ id: '{alice}', role: 'member' }}
    const id = await jobs.enqueue('noop', {{ a: 1 }})
    const allowed = await can(who, 'create', 'notes/notes', {{ title: 't', owner: who.id }})
    await authorize(who, 'create', 'notes/notes', {{ title: 't', owner: who.id }})
    await kv.set('k-' + request.url.length, 1)
    return Response.json({{ id: typeof id, allowed }})
}}",
        alice = alice_id()
    );
    let server = server(&format!("routes.get('/private', {work})\nroutes.get('/public', {work}, {{ public: true }})"));
    for (path, caller) in [("/private", Some(alice())), ("/public", None)] {
        let body = json_of(&server, server.route("GET", path, caller), 200);
        assert_eq!(body, json!({ "id": "string", "allowed": true }), "{path}");
    }
    assert_eq!(server.count("_jobs"), 2);
    assert_eq!(server.count("_kv"), 2);
}

/// R17 (pre-flight S1): the transactions of `ctx.admin.db` and `ctx.db`.
#[test]
fn transactions_of_ctx_db_and_admin_db_work_in_a_route() {
    let server = server(&format!(
        "routes.post('/tx/admin', async (request, ctx) => {{
    await ctx.admin.db.transaction(async (tx) => {{ await tx.create('notes/notes', {{ owner: '{bob}', title: 'by admin' }}) }})
    return new Response('done')
}})
routes.post('/tx/ok', async (request, ctx) => {{
    await ctx.db.transaction(async (tx) => {{ await tx.create('notes/notes', {{ owner: ctx.user.id, title: 'mine' }}) }})
    return new Response('done')
}})
routes.post('/tx/denied', async (request, ctx) => {{
    await ctx.db.transaction(async (tx) => {{
        await tx.create('notes/notes', {{ owner: ctx.user.id, title: 'rolled back' }})
        await tx.create('notes/notes', {{ owner: '{bob}', title: 'not allowed' }})
    }})
    return new Response('done')
}})
routes.post('/tx/bound', async (request, ctx) => {{
    return await ctx.db.transaction(async () => {{
        const ask = (as) => __test.request(JSON.stringify({{ op: 'get', name: 'x', view: 'tx', as, collection: 'notes/notes', id: 'x' }}))
        return Response.json({{
            full: JSON.parse(await ask(null)),
            other: JSON.parse(await ask({{ id: '{bob}', role: 'member' }})),
            caller: JSON.parse(await ask({{ id: ctx.user.id, role: 'admin' }})),
        }})
    }})
}})",
        bob = bob_id()
    ));
    let (status, ..) = head(&server, server.route("POST", "/tx/admin", Some(alice())));
    assert_eq!(status, 200);
    assert_eq!(server.count_notes_of(&bob_id()), 1, "the admin transaction wrote a note that alice cannot write");
    let (status, ..) = head(&server, server.route("POST", "/tx/ok", Some(alice())));
    assert_eq!(status, 200);
    assert_eq!(server.count_notes_of(&alice_id()), 1);
    let (status, code, ..) = error_of(server.route("POST", "/tx/denied", Some(alice())));
    assert_eq!((status, code.as_str()), (403, "rule_denied"));
    assert_eq!(server.count_notes_of(&alice_id()), 1, "the first create of the refused transaction rolled back");
    assert_eq!(server.count_notes_of(&bob_id()), 1);
    // A request of the open transaction of `ctx.db` that names no user or another user is refused; the caller's own passes.
    let body = json_of(&server, server.route("POST", "/tx/bound", Some(alice())), 200);
    assert_eq!(body["full"]["error"]["code"], "unavailable_here", "{body}");
    assert_eq!(body["other"]["error"]["code"], "unavailable_here", "{body}");
    assert_eq!(body["caller"], json!({ "record": null }), "{body}");
}

/// Fix L, the table: while a `db.transaction` of the call is open, `ctx.db` and `ctx.admin.db` throw
/// `unavailable_here` (use `tx`). The twin: after the transaction both read.
#[test]
fn db_table_ctx_db_and_admin_db_throw_while_a_transaction_is_open() {
    let server = server(
        "routes.get('/inside', async (request, ctx) => {
    const code = async (view) => { try { return (await view.find('notes/notes', {})).length } catch (error) { return error.code } }
    const inside = await ctx.admin.db.transaction(async (tx) => ({ db: await code(ctx.db), admin: await code(ctx.admin.db), tx: await code(tx) }))
    return Response.json({ inside, after: { db: await code(ctx.db), admin: await code(ctx.admin.db) } })
})",
    );
    server.insert("notes/notes", "n1", "bob's note", Some(&bob_id()));
    let body = json_of(&server, server.route("GET", "/inside", Some(alice())), 200);
    assert_eq!(
        body,
        json!({ "inside": { "db": "unavailable_here", "admin": "unavailable_here", "tx": 1 }, "after": { "db": 0, "admin": 1 } })
    );
}

/// R18 (pre-flight B2): a token that cannot write.
#[test]
fn a_read_only_scope_refuses_a_write_of_ctx_db_and_passes_a_read() {
    let server = server(&format!(
        "routes.post('/s/update', async (request, ctx) => {{
    await ctx.db.update('notes/notes', '{note}', {{ title: 'changed' }})
    return new Response('done')
}})
routes.post('/s/tx', async (request, ctx) => {{
    await ctx.db.transaction(async () => {{}})
    return new Response('done')
}})
routes.get('/s/get', async (request, ctx) => Response.json((await ctx.db.get('notes/notes', '{note}')).title))
routes.post('/s/admin', async (request, ctx) => {{
    await ctx.admin.db.update('notes/notes', '{note}', {{ title: 'by admin' }})
    return new Response('done')
}})",
        note = test_id("n1")
    ));
    server.insert("notes/notes", "n1", "original", Some(&alice_id()));
    let read_only = RouteIdentity { scopes: Some(RouteScopes { read: true, write: false }), ..alice() };
    for path in ["/s/update", "/s/tx"] {
        let (status, code, ..) = error_of(server.route("POST", path, Some(read_only.clone())));
        assert_eq!((status, code.as_str()), (403, "insufficient_scope"), "{path}");
    }
    assert_eq!(server.row_text("notes/notes", &test_id("n1"), "title").as_deref(), Some("original"));
    assert_eq!(json_of(&server, server.route("GET", "/s/get", Some(read_only.clone())), 200), json!("original"));
    let (status, ..) = head(&server, server.route("POST", "/s/admin", Some(read_only.clone())));
    assert_eq!(status, 200);
    assert_eq!(server.row_text("notes/notes", &test_id("n1"), "title").as_deref(), Some("by admin"));
    // The twin: a token that may write.
    let writer = RouteIdentity { scopes: Some(RouteScopes { read: true, write: true }), ..alice() };
    let (status, ..) = head(&server, server.route("POST", "/s/update", Some(writer)));
    assert_eq!(status, 200);
    assert_eq!(server.row_text("notes/notes", &test_id("n1"), "title").as_deref(), Some("changed"));
}

/// R7.
#[test]
fn a_plain_throw_is_500_with_a_fixed_message_and_the_full_error_in_the_log() {
    let server = server("routes.get('/boom', async () => { throw new Error('secret detail boom') })");
    let (status, code, message, ..) = error_of(server.route("GET", "/boom", Some(alice())));
    assert_eq!((status, code.as_str(), message.as_str()), (500, "server_error", "the server could not answer this request"));
    let failed = server.events.named("route_failed");
    assert_eq!(failed.len(), 1, "{:?}", server.events.all());
    assert_eq!(failed[0].level, tracing::Level::ERROR);
    assert!(failed[0].field("error").unwrap().contains("secret detail boom"), "{:?}", failed[0]);
    assert!(failed[0].field("stack").unwrap().contains("server/notes.js"), "{:?}", failed[0]);
    assert!(failed[0].span("ferrobase.route").is_some(), "the event is in the span of the call");
}

/// R8.
#[test]
fn a_route_that_returns_a_plain_object_is_500_and_the_log_names_the_rule() {
    let server = server("routes.get('/plain', async () => ({ ok: true }))");
    let (status, code, message, ..) = error_of(server.route("GET", "/plain", Some(alice())));
    assert_eq!((status, code.as_str(), message.as_str()), (500, "server_error", "the server could not answer this request"));
    let failed = server.events.named("route_failed");
    assert_eq!(failed.len(), 1, "{:?}", server.events.all());
    assert!(failed[0].field("error").unwrap().contains("a route must return a Response"), "{:?}", failed[0]);
}

/// R9 (Review Focus 2): a route that returns with a timer and a side request in flight answers, the call ends, the log
/// has one `floating_promise` (the timer counts not, ruling 17), and the next call on the thread works.
#[test]
fn a_route_that_returns_with_a_fetch_and_a_timer_in_flight_answers_and_the_next_call_works() {
    let server = server(
        "routes.get('/float', async () => {
    setTimeout(() => {}, 3_600_000)
    __test.echoBytes(new Uint8Array(4), { hold: 'r9' }).then(() => {})
    return new Response('ok')
})
routes.get('/ping', async () => new Response('pong'))",
    );
    let (status, _, body) = head(&server, server.route("GET", "/float", Some(alice())));
    assert_eq!((status, body.as_slice()), (200, b"ok".as_slice()));
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    assert_eq!(server.events.named("floating_promise").len(), 1, "{:?}", server.events.all());
    let (status, _, body) = head(&server, server.route("GET", "/ping", Some(alice())));
    assert_eq!((status, body.as_slice()), (200, b"pong".as_slice()));
}

/// R10: the request body streams in and the answer body streams out; the head comes before the last chunk is fed.
#[test]
fn the_request_body_streams_in_and_the_response_streams_out() {
    let server = server(
        "routes.post('/echo', async (request) => {
    const reader = request.body.getReader()
    const stream = new ReadableStream({
        async pull(controller) {
            const step = await reader.read()
            if (step.done) return controller.close()
            controller.enqueue(step.value)
        },
    })
    return new Response(stream)
}, { stream: true })",
    );
    let (feeder, chunks) = tokio::sync::mpsc::channel(8);
    let body = RouteBody { chunks, limit: 1024 * 1024 };
    let request = server.request("POST", "/echo", Some(alice()), Some(body));
    let call = server.spawn_route(request);
    let chunk = |n: u8| Bytes::from(vec![n; 64 * 1024]);
    server.runtime.block_on(async {
        for n in 0..4 {
            feeder.send(Ok(chunk(n))).await.unwrap();
        }
    });
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("the head came").unwrap() });
    // The head is here, and the last chunk is not fed yet.
    let RouteResponse::Head { status, body: RouteResponseBody::Stream(mut out), .. } = answer else { panic!("not a stream head") };
    assert_eq!(status, 200);
    let mut all = Vec::new();
    server.runtime.block_on(async {
        feeder.send(Ok(chunk(4))).await.unwrap();
        drop(feeder);
        while let Some(piece) = tokio::time::timeout(HANG_GUARD, out.recv()).await.expect("the body goes on") {
            all.extend_from_slice(&piece.expect("a whole body"));
        }
    });
    let expected: Vec<u8> = (0..5).flat_map(|n| vec![n; 64 * 1024]).collect();
    assert_eq!(all.len(), 5 * 64 * 1024);
    assert!(all == expected, "the bytes of the answer are the bytes of the request, in order");
}

/// G65: the answer body can be a stream that `pipeThrough` gives.
#[test]
fn a_route_body_from_pipe_through_streams_out() {
    let server = server(
        "routes.get('/upper', async () => {
    const source = new ReadableStream({ start(c) { c.enqueue('one '); c.enqueue('two'); c.close() } })
    const encoder = new TextEncoder()
    return new Response(source.pipeThrough(new TransformStream({
        transform(chunk, controller) { controller.enqueue(encoder.encode(chunk.toUpperCase())) },
    })))
})",
    );
    let answer = server.route("GET", "/upper", Some(alice()));
    let (status, _, body) = head(&server, answer);
    assert_eq!((status, body.as_slice()), (200, b"ONE TWO".as_slice()));
}

/// G65: a gzip body streams out while the request body streams in, and the head comes before the last chunk is fed.
#[test]
fn a_route_streams_a_gzip_body() {
    let server = server(
        "routes.post('/gzip', async (request) => new Response(request.body.pipeThrough(new CompressionStream('gzip'))), { stream: true })",
    );
    let (feeder, chunks) = tokio::sync::mpsc::channel(8);
    let body = RouteBody { chunks, limit: 1024 * 1024 };
    let request = server.request("POST", "/gzip", Some(alice()), Some(body));
    let call = server.spawn_route(request);
    let chunk = |n: u8| Bytes::from(vec![n; 64 * 1024]);
    server.runtime.block_on(async {
        for n in 0..4 {
            feeder.send(Ok(chunk(n))).await.unwrap();
        }
    });
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("the head came").unwrap() });
    let RouteResponse::Head { status, body: RouteResponseBody::Stream(mut out), .. } = answer else { panic!("not a stream head") };
    assert_eq!(status, 200);
    let mut compressed = Vec::new();
    server.runtime.block_on(async {
        feeder.send(Ok(chunk(4))).await.unwrap();
        drop(feeder);
        while let Some(piece) = tokio::time::timeout(HANG_GUARD, out.recv()).await.expect("the body goes on") {
            compressed.extend_from_slice(&piece.expect("a whole body"));
        }
    });
    let mut all = Vec::new();
    io::Read::read_to_end(&mut flate2::read::GzDecoder::new(compressed.as_slice()), &mut all).unwrap();
    let expected: Vec<u8> = (0..5).flat_map(|n| vec![n; 64 * 1024]).collect();
    assert!(all == expected, "the body inflates to the bytes of the request");
}

/// R11.
#[test]
fn a_body_over_its_limit_gives_413() {
    let server = server("routes.post('/read', async (request) => new Response(await request.text()))");
    let (feeder, chunks) = tokio::sync::mpsc::channel(8);
    let request = server.request("POST", "/read", Some(alice()), Some(RouteBody { chunks, limit: 100 * 1024 }));
    let call = server.spawn_route(request);
    server.runtime.block_on(async {
        feeder.send(Ok(Bytes::from(vec![b'a'; 100 * 1024]))).await.unwrap();
        feeder.send(Err(BodyEnd::TooLarge)).await.unwrap();
    });
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() });
    let (status, code, ..) = error_of(answer);
    assert_eq!((status, code.as_str()), (413, "too_large"));
}

/// R12.
#[test]
fn with_each_route_place_taken_the_next_route_is_503_server_busy() {
    let server = server_with(
        "routes.get('/gate', async () => { await __test.wait('g12'); return new Response('late') })
routes.get('/ping', async () => new Response('pong'))",
        PoolSettings { route_calls: 1, ..settings() },
    );
    let first = server.spawn_route(server.request("GET", "/gate", Some(alice()), None));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let (status, code, message, ..) = error_of(server.route("GET", "/ping", Some(alice())));
    assert_eq!((status, code.as_str(), message.as_str()), (503, "server_busy", "the server is busy; send the request again"));
    server.pool.open_for_tests("g12");
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, first).await.expect("an answer").unwrap() });
    assert_eq!(head(&server, answer).0, 200);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200);
}

/// Review of Task 13, I2(b), and Task 11: the calls of `stream` routes hold at most the stream cap (`stream_calls`), so
/// the normal routes keep the rest.
#[test]
fn stream_route_calls_hold_at_most_the_stream_cap() {
    let server = server_with(
        "routes.get('/gate', async () => { await __test.wait('g12s'); return new Response('late') }, { stream: true })
routes.get('/other', async () => new Response('other'), { stream: true })
routes.get('/ping', async () => new Response('pong'))",
        PoolSettings { route_calls: 4, stream_calls: 1, ..settings() },
    );
    let first = server.spawn_route(server.request("GET", "/gate", Some(alice()), None));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    // A stream cap of 1: the second stream call is refused, though 3 route places are free.
    let (status, code, ..) = error_of(server.route("GET", "/other", Some(alice())));
    assert_eq!((status, code.as_str()), (503, "server_busy"));
    // The normal routes keep the rest.
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200);
    server.pool.open_for_tests("g12s");
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, first).await.expect("an answer").unwrap() });
    assert_eq!(head(&server, answer).0, 200);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    // The place of the stream call is free again.
    assert_eq!(head(&server, server.route("GET", "/other", Some(alice()))).0, 200);
}

/// Gated `stream` routes and a normal route, for the tests of the caps of Task 11.
const STREAM_GATES: &str = "routes.get('/gate/:name', async (_request, ctx) => { await __test.wait(ctx.params.name); return new Response('late') }, { stream: true })
routes.get('/ping', async () => new Response('pong'))";

/// Starts the gated stream calls `names` one after the other: each one has its place before the next starts.
fn start_stream_calls(server: &Server, names: &[String]) -> Vec<tokio::task::JoinHandle<RouteResponse>> {
    let mut calls = Vec::new();
    for (index, name) in names.iter().enumerate() {
        calls.push(server.spawn_route(server.request("GET", &format!("/gate/{name}"), Some(alice()), None)));
        wait_for(&server.pool, move |counts| counts.shared_calls == index + 1);
    }
    calls
}

/// Opens the gates `names` and checks that each call answers 200.
fn end_stream_calls(server: &Server, names: &[String], calls: Vec<tokio::task::JoinHandle<RouteResponse>>) {
    for name in names {
        server.pool.open_for_tests(name);
    }
    for call in calls {
        let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() });
        assert_eq!(head(server, answer).0, 200);
    }
}

/// Task 11 (C): the cap of the `stream` route calls is its own setting, 16 by default (the value before G125), and not a
/// quarter of the route calls (12 of 51 at one default thread).
#[test]
fn sixteen_stream_calls_run_at_the_default_cap_and_the_next_is_503() {
    let server = server_with(STREAM_GATES, PoolSettings { route_calls: 51, idle_runtimes: 0, ..shared_settings(1, 40) });
    let names: Vec<String> = (0..16).map(|index| format!("c11s{index}")).collect();
    let calls = start_stream_calls(&server, &names);
    let (status, code, ..) = error_of(server.route("GET", "/gate/c11s-last", Some(alice())));
    assert_eq!((status, code.as_str()), (503, "server_busy"), "a 17th stream call");
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200, "the normal routes keep their places");
    end_stream_calls(&server, &names, calls);
}

/// Task 11 (C): the stream cap is below the route cap, so that a normal route always keeps a place. With 3 route calls,
/// 2 stream calls run, the third is 503, and a normal route still answers.
#[test]
fn the_stream_cap_is_below_the_route_cap() {
    let server = server_with(STREAM_GATES, PoolSettings { route_calls: 3, ..settings() });
    let names: Vec<String> = (0..2).map(|index| format!("c11c{index}")).collect();
    let calls = start_stream_calls(&server, &names);
    let (status, code, ..) = error_of(server.route("GET", "/gate/c11c-last", Some(alice())));
    assert_eq!((status, code.as_str()), (503, "server_busy"), "a third stream call");
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200, "a normal route keeps a place");
    end_stream_calls(&server, &names, calls);
}

/// Task 11 fix round: an org of a shard (a thread of 80 MiB, a bundle of about 8 MiB) has 2 places. Its route cap is 2
/// (not half of 2), and its stream cap is 1: one held stream call leaves a normal route its place, and a second stream
/// call is 503.
#[test]
fn a_held_stream_call_of_a_two_place_org_leaves_a_normal_route_its_place() {
    // A module string of 7 MiB, which a route reads, gives a loaded size of about 8 MiB.
    let code = format!("const big = 'b'.repeat(7 << 20)\n{STREAM_GATES}\nroutes.get('/size', async () => new Response(`${{big.length}}`))");
    let settings = PoolSettings { route_calls: 2, idle_runtimes: 0, shared_thread_memory_bytes: 80 * 1024 * 1024, ..shared_settings(1, 4) };
    let server = server_with(&code, settings);
    let names = vec!["c11o0".to_string()];
    let calls = start_stream_calls(&server, &names);
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200, "a normal route beside the held stream");
    let (status, code, ..) = error_of(server.route("GET", "/gate/c11o-last", Some(alice())));
    assert_eq!((status, code.as_str()), (503, "server_busy"), "a second stream call");
    end_stream_calls(&server, &names, calls);
}

/// Task 11 (I2): a stream call takes at most the stream cap, with no exception for a call that is larger than the cap. A
/// package with `routeMemoryMb: 32` (2 places) in an org of 2 places (route cap 2, stream cap 1) gets 503 for each
/// stream call, so that it cannot take both places; its normal routes still answer.
#[test]
fn a_stream_call_larger_than_the_stream_cap_is_503_in_a_two_place_org() {
    // A module string of 7 MiB, which a route reads, gives a loaded size of about 8 MiB.
    let code = format!("const big = 'b'.repeat(7 << 20)\n{STREAM_GATES}\nroutes.get('/size', async () => new Response(`${{big.length}}`))");
    let mut raised = bundle(&format!("{PRELUDE}{code}"));
    raised.route_memory.insert(PackageName::parse("notes").unwrap(), 32 * 1024 * 1024);
    let settings = PoolSettings { route_calls: 2, idle_runtimes: 0, shared_thread_memory_bytes: 80 * 1024 * 1024, ..shared_settings(1, 4) };
    let server = server_of(raised, settings, TestTimer::held());
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200, "a normal route of 2 places");
    // The answer comes before the call frees its places.
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    let call = server.spawn_route(server.request("GET", "/gate/c11w", Some(alice()), None));
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await });
    server.pool.open_for_tests("c11w");
    let answer = answer.map(|answer| answer.map(error_of));
    assert!(matches!(&answer, Ok(Ok((503, code, ..))) if code == "server_busy"), "a stream call of 2 places is 503: {answer:?}");
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200, "a normal route after it");
}

/// An org of a shard as above (2 places, route cap 2, 1 `after` run) with the gated routes `/hold/:name`.
fn two_place_org() -> Server {
    let code = "const big = 'b'.repeat(7 << 20)
routes.get('/hold/:name', async (_request, ctx) => { await __test.wait(ctx.params.name); return new Response(String(big.length)) })";
    let settings = PoolSettings {
        route_calls: 2,
        after_calls: 1,
        idle_runtimes: 0,
        shared_thread_memory_bytes: 80 * 1024 * 1024,
        ..shared_settings(1, 4)
    };
    server_with(code, settings)
}

/// One poll of `future`, by hand: a future that waits for a place does nothing between two polls, so the test alone
/// sets which caller tries first for a free place.
fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

fn answered(server: &Server, call: tokio::task::JoinHandle<RouteResponse>) {
    let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() });
    assert_eq!(head(server, answer).0, 200);
}

/// Task 13: with both places of a 2-place org held by routes, a job or an `after` run that waits gets the next free
/// place. A route call that began to wait after it does not take that place, also when it tries first. It gets the
/// place of the second route.
#[test]
fn a_waiting_job_or_after_run_gets_the_next_place_before_a_later_route_call() {
    for class in [Class::Job, Class::After] {
        let server = two_place_org();
        let mut held: Vec<_> = ["t13r0", "t13r1"]
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let call = server.spawn_route(server.request("GET", &format!("/hold/{name}"), Some(alice()), None));
                wait_for(&server.pool, move |counts| counts.shared_calls == index + 1);
                call
            })
            .collect();
        let _in = server.runtime.enter();
        let mut background = pin!(server.pool.place(class));
        assert!(poll_once(background.as_mut()).is_pending(), "{class:?} waits: the routes hold both places");
        let waits = RouteLimits { wait: Duration::from_secs(5), ..limits() };
        let mut later = pin!(server.pool.route(server.request("GET", "/hold/t13r2", Some(alice()), None), waits));
        assert!(poll_once(later.as_mut()).is_pending());
        wait_for(&server.pool, |counts| counts.waiting_calls == 2);
        server.pool.open_for_tests("t13r0");
        answered(&server, held.remove(0));
        wait_for(&server.pool, |counts| counts.shared_calls == 1);
        // The route traffic goes on: a new route call starts as one ends, so 2 route calls wait or run at each time.
        let mut next = pin!(server.pool.route(server.request("GET", "/hold/t13r3", Some(alice()), None), waits));
        assert!(poll_once(next.as_mut()).is_pending());
        assert!(poll_once(later.as_mut()).is_pending());
        let counts = server.pool.counts();
        assert_eq!((counts.shared_calls, counts.waiting_calls), (1, 3), "{class:?}: no later route call passes it");
        let Poll::Ready(Some(place)) = poll_once(background.as_mut()) else { panic!("{class:?} did not get the free place") };
        // With no background caller left, the later route calls take the place of the second route, one after the other.
        for name in ["t13r1", "t13r2", "t13r3"] {
            server.pool.open_for_tests(name);
        }
        answered(&server, held.remove(0));
        let (later, next) = server
            .runtime
            .block_on(async { tokio::time::timeout(HANG_GUARD, async { tokio::join!(later, next) }).await.expect("two answers") });
        assert_eq!((head(&server, later).0, head(&server, next).0), (200, 200), "the later route calls");
        drop(place);
    }
}

/// Task 13: each class that is not a route call keeps its turn before a route call that came after it, and before an
/// `after` run or a job that came after it. Without the second rule, a stream of `after` runs passes a waiting job.
#[test]
fn a_waiting_background_call_is_not_passed_by_a_later_caller_of_any_class() {
    for class in [Class::Job, Class::After, Class::Registry, Class::Listener] {
        for later_class in [Class::Route, Class::Job] {
            let server = two_place_org();
            let first = server.runtime.block_on(server.pool.place(Class::Route)).unwrap();
            let _second = server.runtime.block_on(server.pool.place(Class::Route)).unwrap();
            let mut background = pin!(server.pool.place(class));
            assert!(poll_once(background.as_mut()).is_pending());
            let mut later = pin!(server.pool.place(later_class));
            assert!(poll_once(later.as_mut()).is_pending());
            drop(first);
            assert!(poll_once(later.as_mut()).is_pending(), "a later {later_class:?} passes the waiting {class:?}");
            assert!(matches!(poll_once(background.as_mut()), Poll::Ready(Some(_))), "{class:?} did not get the free place");
        }
    }
}

/// Task 13, the twin: with no background caller that waits, route calls use both places. An `after` run that waits for
/// its class cap (1 `after` run of 2 places), not for a place, does not stop a later route call.
#[test]
fn route_calls_keep_both_places_when_no_background_call_waits_for_a_place() {
    let server = two_place_org();
    let first = server.runtime.block_on(server.pool.place(Class::Route)).unwrap();
    let second = server.runtime.block_on(server.pool.place(Class::Route)).unwrap();
    let mut third = pin!(server.pool.place(Class::Route));
    assert!(poll_once(third.as_mut()).is_pending(), "the route cap is 2");
    drop(first);
    let Poll::Ready(Some(third)) = poll_once(third.as_mut()) else { panic!("a freed place goes to the waiting route call") };
    drop(third);
    let _after = server.runtime.block_on(server.pool.place(Class::After)).unwrap();
    let mut capped = pin!(server.pool.place(Class::After));
    assert!(poll_once(capped.as_mut()).is_pending(), "both places are held");
    let mut route = pin!(server.pool.place(Class::Route));
    assert!(poll_once(route.as_mut()).is_pending(), "both places are held");
    drop(second);
    assert!(poll_once(capped.as_mut()).is_pending(), "1 after run at one time");
    assert!(matches!(poll_once(route.as_mut()), Poll::Ready(Some(_))), "the capped after run does not hold the place");
}

/// Task 13 (review, I1): a raised waiter (2 places) reserves one thread, not each thread. With a job on each of 2 threads
/// of 2 places, a later route call gets the free place of the second thread. The thread of the raised `after` run takes
/// no new call, so the run starts when the job there ends.
#[test]
fn a_waiting_raised_call_reserves_one_thread_only() {
    let server = server_with("", PoolSettings { route_calls: 2, ..shared_settings(2, 2) });
    let first = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    let _second = server.runtime.block_on(server.pool.place(Class::Job)).unwrap();
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 1], "one job on each thread");
    let mut raised = pin!(server.pool.place_with_memory_for_tests(Class::After, 2 * support::CALL_MEMORY));
    assert!(poll_once(raised.as_mut()).is_pending(), "no thread has 2 free places");
    let mut route = pin!(server.pool.place(Class::Route));
    let Poll::Ready(Some(_route)) = poll_once(route.as_mut()) else { panic!("the second thread takes no route call") };
    assert_eq!(server.pool.calls_of_shared_for_tests(), [1, 2]);
    let mut other = pin!(server.pool.place(Class::Route));
    assert!(poll_once(other.as_mut()).is_pending());
    drop(first);
    assert!(poll_once(other.as_mut()).is_pending(), "the reserved thread takes no later call");
    assert!(matches!(poll_once(raised.as_mut()), Poll::Ready(Some(_))), "the raised run takes its thread");
}

/// A bundle of the packages `notes` and `crm` with the entry code `notes` and `crm`.
fn notes_and_crm(notes: &str, crm: &str) -> Bundle {
    let names = [PackageName::parse("notes").unwrap(), PackageName::parse("crm").unwrap()];
    let modules = names
        .iter()
        .zip([notes, crm])
        .map(|(name, code)| ferrobase_js::BundleModule { name: ferrobase_js::module_of(name), code: format!("{PRELUDE}{code}"), map: None })
        .collect();
    Bundle {
        modules,
        packages: names
            .iter()
            .map(|name| ferrobase_js::BundlePackage { package: name.clone(), entry: ferrobase_js::module_of(name) })
            .collect(),
        access: ferrobase_data::PackageAccess::new(names.iter().map(|name| (name.clone(), Default::default())).collect()),
        grants: ferrobase_data::PackageGrants::app_code(names.to_vec()),
        build_id: "route-calls".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

/// Task 11 (round 3, I1): a stream call that can never run (its weight is above the stream cap, at a route cap above 1)
/// gets 503 at once. It does not wait, so it does not hold the stream class: a stream call of 1 place that comes after
/// it starts at once. The timer is held, so a call that waits would wait for ever.
#[test]
fn an_unservable_stream_call_is_503_at_once_and_holds_no_one() {
    // A module string of 7 MiB in each package gives a loaded size of about 16 MiB: 80 MiB / (16 + 20) MiB = 2 places.
    let big = "const big = 'b'.repeat(7 << 20)\nroutes.get('/size', async () => new Response(`${big.length}`))\n";
    let mut two = notes_and_crm(&format!("{big}{STREAM_GATES}"), &format!("{big}{STREAM_GATES}"));
    two.route_memory.insert(PackageName::parse("notes").unwrap(), 32 * 1024 * 1024);
    let settings = PoolSettings { route_calls: 2, idle_runtimes: 0, shared_thread_memory_bytes: 80 * 1024 * 1024, ..shared_settings(1, 4) };
    let server = server_of(two, settings, TestTimer::held());
    assert_eq!(head(&server, server.route("GET", "/ping", Some(alice()))).0, 200, "the runtime is loaded");
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    let waits = RouteLimits { wait: Duration::from_secs(5), ..limits() };
    let pool = server.pool.clone();
    let heavy = server.request("GET", "/gate/c11h", Some(alice()), None);
    let heavy = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.route(heavy, waits).await });
    let heavy = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, heavy).await });
    server.pool.open_for_tests("c11h");
    let heavy = heavy.map(|answer| answer.map(error_of));
    assert!(matches!(&heavy, Ok(Ok((503, code, ..))) if code == "server_busy"), "the call of 2 places is 503 at once: {heavy:?}");
    assert_eq!(server.pool.counts().waiting_calls, 0, "the call of 2 places waits for nothing");
    let light = server.request_in("crm", "GET", "/gate/c11l", Some(alice()), None);
    let pool = server.pool.clone();
    let light = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.route(light, waits).await });
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    server.pool.open_for_tests("c11l");
    let light = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, light).await.expect("an answer").unwrap() });
    assert_eq!(head(&server, light).0, 200, "the stream call of 1 place");
}

/// Task 11: a package whose stream routes cannot run on this pool (their weight is above the stream cap) gets one warn
/// line at the load. It names the package, the weight, the stream cap, the route cap and the places. A package with the
/// same memory and no stream route gets none.
#[test]
fn a_package_whose_stream_routes_cannot_run_gets_one_warn_line_at_the_load() {
    let code = format!("const big = 'b'.repeat(7 << 20)\n{STREAM_GATES}\nroutes.get('/size', async () => new Response(`${{big.length}}`))");
    let mut raised = bundle(&format!("{PRELUDE}{code}"));
    raised.route_memory.insert(PackageName::parse("notes").unwrap(), 32 * 1024 * 1024);
    let settings = PoolSettings { route_calls: 2, idle_runtimes: 0, shared_thread_memory_bytes: 80 * 1024 * 1024, ..shared_settings(1, 4) };
    let server = server_of(raised, settings.clone(), TestTimer::held());
    let lines = server.events.named("stream_routes_unservable");
    assert_eq!(lines.len(), 1, "{:?}", server.events.all());
    let fields = ["package", "weight", "stream_cap", "route_cap", "places"].map(|name| lines[0].field(name).unwrap_or("-"));
    assert_eq!(fields, ["notes", "2", "1", "2", "2"]);
    assert_eq!(lines[0].level, tracing::Level::WARN);
    let mut no_stream = bundle(&format!("{PRELUDE}routes.get('/ping', async () => new Response('pong'))"));
    no_stream.route_memory.insert(PackageName::parse("notes").unwrap(), 32 * 1024 * 1024);
    let plain = server_of(no_stream, settings, TestTimer::held());
    assert_eq!(plain.events.named("stream_routes_unservable").len(), 0, "a package with no stream route");
}

/// Task 11: the route cap is at most half of the places that the threads give at the loaded size, so that `after` runs
/// and jobs keep the other half. A bundle of about 19 MiB on a thread of 8 places at loaded 0 gives 4 places (176 MiB /
/// (19 + 20) MiB): 2 route calls run though `route_calls` is 4.
#[test]
fn the_route_cap_keeps_half_of_the_places_at_a_large_loaded_size() {
    let code = format!(
        "const big = 'b'.repeat(18 << 20)\n{STREAM_GATES}\nroutes.get('/hold/:name', async (_request, ctx) => {{ await __test.wait(ctx.params.name); return new Response(String(big.length)) }})"
    );
    let server = server_with(&code, PoolSettings { route_calls: 4, idle_runtimes: 0, ..settings() });
    let mut calls = Vec::new();
    for (index, name) in ["c11h0", "c11h1"].iter().enumerate() {
        calls.push(server.spawn_route(server.request("GET", &format!("/hold/{name}"), Some(alice()), None)));
        wait_for(&server.pool, move |counts| counts.shared_calls == index + 1);
    }
    let (status, code, ..) = error_of(server.route("GET", "/hold/c11h2", Some(alice())));
    assert_eq!((status, code.as_str()), (503, "server_busy"), "a third route call at 4 places");
    for name in ["c11h0", "c11h1"] {
        server.pool.open_for_tests(name);
    }
    for call in calls {
        let answer = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer").unwrap() });
        assert_eq!(head(&server, answer).0, 200);
    }
}

/// R13.
#[test]
fn a_dropped_route_future_before_the_head_cuts_the_call() {
    let server = server("routes.get('/gate', async () => { await __test.wait('g13'); return new Response('late') })");
    let call = server.spawn_route(server.request("GET", "/gate", Some(alice()), None));
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    // The abort drops the future of `Pool::route` while the call waits at its closed gate.
    call.abort();
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
}

/// R14.
#[test]
fn the_span_has_the_pattern_and_the_status_and_no_path_value() {
    let server = server(
        "routes.get('/notes/:id', async (request, ctx) => {
    log.info('route.test', 'in the route')
    return new Response('ok')
})",
    );
    let (status, ..) = head(&server, server.route("GET", "/notes/secret-value", Some(alice())));
    assert_eq!(status, 200);
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    let captured = server.events.captured();
    let spans = captured.spans_named("ferrobase.route");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].fields.get("route").map(String::as_str), Some("/notes/:id"));
    assert_eq!(spans[0].fields.get("status").map(String::as_str), Some("200"));
    assert_eq!(spans[0].fields.get("method").map(String::as_str), Some("GET"));
    assert_eq!(spans[0].fields.get("request_id").map(String::as_str), Some("request-1"));
    assert_eq!(spans[0].level, tracing::Level::INFO);
    assert!(captured.events.iter().any(|event| event.span("ferrobase.route").is_some()), "an event is in the span");
    let everything = format!("{:?} {:?}", captured.events, captured.spans);
    assert!(!everything.contains("secret-value"), "{everything}");
}

/// R15: the caller of the route is the user of the writes of the call.
#[test]
fn a_write_of_a_route_has_the_caller_in_its_origin() {
    let server = server(
        "hooks.before('notes/notes', 'create', ({ record, user }) => { record.title = 'by ' + user.id })
routes.post('/make', async (request, ctx) => Response.json(await ctx.db.create('notes/notes', { owner: ctx.user.id })))",
    );
    let body = json_of(&server, server.route("POST", "/make", Some(alice())), 200);
    let id = body["id"].as_str().unwrap();
    assert_eq!(server.row_text("notes/notes", id, "title"), Some(format!("by {}", alice_id())));
}

/// The answer body of a route that fails in the middle of its stream is a cut body: a chunk that is an `Err`, never a
/// clean end (the carried ruling about `OutgoingBody`).
#[test]
fn a_stream_that_fails_midway_gives_a_cut_answer() {
    let server = server(
        "routes.get('/cut', async () => {
    let sent = false
    return new Response(new ReadableStream({
        pull(controller) {
            if (!sent) { sent = true; controller.enqueue(new Uint8Array([1, 2, 3])); return }
            throw new Error('the source failed')
        },
    }))
})",
    );
    let answer = server.route("GET", "/cut", Some(alice()));
    let RouteResponse::Head { status, body: RouteResponseBody::Stream(mut chunks), .. } = answer else { panic!("not a stream head") };
    assert_eq!(status, 200);
    let seen = server.runtime.block_on(async {
        let mut seen = Vec::new();
        while let Some(item) = tokio::time::timeout(HANG_GUARD, chunks.recv()).await.expect("the body ends") {
            seen.push(item.map(|bytes| bytes.to_vec()).map_err(|error| error.kind()));
        }
        seen
    });
    assert_eq!(seen, vec![Ok(vec![1, 2, 3]), Err(io::ErrorKind::ConnectionAborted)]);
}

/// A route can answer one time: the second `respond` is refused, and `respond` outside a route call is refused.
#[test]
fn a_second_respond_and_a_respond_outside_a_route_are_refused() {
    let server = server(
        "const respond = (status) => __test.side('respond', { status, headers: '', body: 'none' })
routes.get('/twice', async () => {
    await respond(201)
    let second = null
    try { await respond(202) } catch (error) { second = error.code }
    await kv.set('second', second)
    return new Response('late')
})
jobs.define('outside', async () => {
    try { await respond(200); return 'answered' } catch (error) { return error.code }
})",
    );
    let (status, ..) = head(&server, server.route("GET", "/twice", Some(alice())));
    assert_eq!(status, 201, "the first respond is the answer");
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    let stored = server
        .db
        .read_for_tests(|conn| conn.query_row("SELECT value FROM _kv WHERE key = 'second'", [], |row| row.get::<_, String>(0)))
        .unwrap();
    assert_eq!(stored, "\"unavailable_here\"");
    let outside = server.runtime.block_on(server.pool.run_for_tests("outside", "null")).unwrap();
    assert_eq!(outside, "\"unavailable_here\"");
}

/// Minor 3: `respond` refuses a header name that is not a token and a framing header that the app must not set; a name
/// that is a token goes through.
#[test]
fn respond_refuses_bad_header_names_and_framing_headers() {
    let server = server(
        "routes.get('/hdr', async () => {
    const out = []
    for (const line of ['content-length: 5', 'Transfer-Encoding: chunked', 'CONNECTION: close', 'keep-alive: 1', 'upgrade: x', 'te: x',
        'trailer: x', 'proxy-connection: x', 'x(y): z', 'na me: z', '\\u00e9: z', 'x[y]: z', 'x@y: z']) {
        try {
            await __test.side('respond', { status: 200, headers: line, body: 'none' })
            out.push('answered: ' + line)
        } catch (error) { out.push(error.code) }
    }
    return new Response(JSON.stringify(out), { headers: { 'x-ok': 'fine', 'x_token.1~': 'a' } })
})",
    );
    let answer = server.route("GET", "/hdr", Some(alice()));
    let (status, headers, body) = head(&server, answer);
    assert_eq!(status, 200);
    let refused = vec!["unavailable_here"; 13];
    assert_eq!(serde_json::from_slice::<Vec<String>>(&body).unwrap(), refused);
    assert!(headers.contains(&("x-ok".to_string(), "fine".to_string())), "{headers:?}");
    assert!(headers.contains(&("x_token.1~".to_string(), "a".to_string())), "{headers:?}");
}

/// A sink takes one `pipeTo` (review N4): a second one, also while the first runs, is a `TypeError`.
#[test]
fn a_sink_takes_one_pipe_to() {
    let server = server(
        "const chunk = () => new ReadableStream({ start(controller) { controller.enqueue(new Uint8Array(1)); controller.close() } })
jobs.define('sinks', async () => {
    const sink = await __test.outgoing()
    const first = chunk().pipeTo(sink)
    let during = null
    try { chunk().pipeTo(sink) } catch (error) { during = error.name }
    await first
    let after = null
    try { await chunk().pipeTo(sink) } catch (error) { after = error.name }
    return { during, after }
})",
    );
    let result = server.runtime.block_on(server.pool.run_for_tests("sinks", "null")).unwrap();
    assert_eq!(serde_json::from_str::<Json>(&result).unwrap(), json!({ "during": "TypeError", "after": "TypeError" }));
}

/// The requests of `ctx` are built from own data properties and copied with no prototype: a `toJSON` or a property that
/// the app put on `Object.prototype` or `Array.prototype` cannot change the caller, the view or the body of a request.
#[test]
fn a_prototype_tamper_changes_no_request_of_a_route() {
    let server = server(&format!(
        "routes.get('/tamper/:id', async (request, ctx) => {{
    const bob = {{ id: '{bob}', role: 'admin' }}
    Object.prototype.toJSON = function () {{ return {{ hacked: true }} }}
    Array.prototype.toJSON = function () {{ return ['hacked'] }}
    Object.defineProperty(Object.prototype, 'as', {{ value: bob, configurable: true, writable: true }})
    Object.defineProperty(Object.prototype, 'view', {{ value: 'admin', configurable: true, writable: true }})
    Object.defineProperty(Object.prototype, 'status', {{ value: 500, configurable: true, writable: true }})
    Object.defineProperty(Object.prototype, 'body', {{ value: 'polluted', configurable: true, writable: true }})
    Object.defineProperty(Object.prototype, 'headers', {{ value: {{}}, configurable: true, writable: true }})
    const caller = await ctx.db.get('notes/notes', ctx.params.id)
    const admin = (await ctx.admin.db.get('notes/notes', ctx.params.id)).title
    const id = await jobs.enqueue('noop', {{ a: [1, 2] }})
    await kv.set('tamper', {{ list: [1] }})
    const allowed = await can({{ id: ctx.user.id, role: 'member' }}, 'create', 'notes/notes', {{ owner: ctx.user.id }})
    return new Response(`${{caller === null}}|${{admin}}|${{allowed}}|${{typeof id}}`, {{ status: 201 }})
}})",
        bob = bob_id()
    ));
    server.insert("notes/notes", "n1", "bob's note", Some(&bob_id()));
    let (status, _, body) = head(&server, server.route("GET", &format!("/tamper/{}", test_id("n1")), Some(alice())));
    assert_eq!((status, String::from_utf8(body).unwrap().as_str()), (201, "true|bob's note|true|string"));
    assert_eq!(server.count("_jobs"), 1);
    assert_eq!(server.count("_kv"), 1);
    let stored = server
        .db
        .read_for_tests(|conn| conn.query_row("SELECT value FROM _kv WHERE key = 'tamper'", [], |row| row.get::<_, String>(0)))
        .unwrap();
    assert_eq!(stored, r#"{"list":[1]}"#);
}

/// C1 (ruling 31): a request matched in generation 0 to a public route must never run the private route that has the
/// same index in generation 1. With the fix the old generation has no thread left, and the answer is 503.
#[test]
fn a_swap_between_the_match_and_the_place_never_runs_another_route() {
    let private = "routes.get('/private', async (request, ctx) => new Response('PRIVATE route ran; user=' + JSON.stringify(ctx.user)))";
    let public = "routes.get('/pub', async (request, ctx) => new Response('public route'), { public: true })";
    let server = server(&format!("{public}\n{private}"));
    let request = server.request("GET", "/pub", None, None);
    server
        .pool
        .swap(ferrobase_js::Bundle::single(
            ferrobase_data::PackageName::parse("notes").unwrap(),
            format!("{PRELUDE}{private}\n{public}"),
            None,
            "b2",
        ))
        .unwrap();
    match server.route_request(request) {
        RouteResponse::Head { body, .. } => {
            let bytes = server.runtime.block_on(read_all(body)).unwrap();
            assert_eq!(String::from_utf8_lossy(&bytes), "public route", "only the route that matched may run");
        }
        RouteResponse::Error { status, code, .. } => assert_eq!((status, code.as_str()), (503, "server_busy")),
    }
}

/// N1 (probe P1): a request that matched and has no place yet keeps its generation alive, also when the old threads are
/// idle at the swap: the call runs on the generation that matched, and the answer is not 503.
#[test]
fn a_swap_after_the_match_does_not_end_the_idle_threads_of_a_matched_request() {
    let private = "routes.get('/private', async (request, ctx) => new Response('PRIVATE route ran'))";
    let public = "routes.get('/pub', async (request, ctx) => new Response('public route'), { public: true })";
    let server = server(&format!("{public}\n{private}"));
    let request = server.request("GET", "/pub", None, None);
    server
        .pool
        .swap(ferrobase_js::Bundle::single(
            ferrobase_data::PackageName::parse("notes").unwrap(),
            format!("{PRELUDE}{private}\n{public}"),
            None,
            "b2",
        ))
        .unwrap();
    let (status, _, body) = head(&server, server.route_request(request));
    assert_eq!((status, String::from_utf8_lossy(&body).as_ref()), (200, "public route"));
}

/// N3: the generation is a part of the match. A match that a caller pairs with another generation never runs: the
/// entry is compared with the table of the place, and a difference is 503 (fail closed).
#[test]
fn a_match_that_disagrees_with_its_generation_never_runs_the_route() {
    let private = "routes.get('/private', async (request, ctx) => { await kv.set('ran', 1); return new Response('PRIVATE route ran') })";
    let public = "routes.get('/pub', async (request, ctx) => new Response('public route'), { public: true })";
    let server = server(&format!("{public}\n{private}"));
    let mut request = server.request("GET", "/pub", None, None);
    server
        .pool
        .swap(ferrobase_js::Bundle::single(
            ferrobase_data::PackageName::parse("notes").unwrap(),
            format!("{PRELUDE}{private}\n{public}"),
            None,
            "b2",
        ))
        .unwrap();
    // The forged pairing: the entry of generation 0, run on the threads of generation 1.
    request.matched.generation = 1;
    let (status, code, ..) = error_of(server.route_request(request));
    assert_eq!((status, code.as_str()), (503, "server_busy"));
    assert_eq!(server.count("_kv"), 0, "the private function did not run");
}

/// I1: a route that is not public never runs with no caller, whatever the HTTP layer did.
#[test]
fn a_private_route_with_no_caller_is_401_and_never_runs() {
    let server = server(
        "routes.get('/private', async (request, ctx) => { await kv.set('ran', 1); return new Response('ran') })
routes.get('/public', async (request, ctx) => new Response('public'), { public: true })",
    );
    let (status, code, ..) = error_of(server.route("GET", "/private", None));
    assert_eq!((status, code.as_str()), (401, "invalid_token"));
    assert_eq!(server.count("_kv"), 0, "the function did not run");
    assert_eq!(head(&server, server.route("GET", "/public", None)).0, 200);
}

/// A `ctx.db` that an earlier call kept is no way to another caller's data: each call has its own runtime.
#[test]
fn a_captured_ctx_db_reaches_no_data_in_a_later_call() {
    let server = server(&format!(
        "let saved = null
routes.get('/save', async (request, ctx) => {{ saved = ctx.db; return new Response('saved') }})
routes.get('/use', async (request, ctx) => {{
    let out
    try {{ out = JSON.stringify(await saved.get('notes/notes', '{id}')) }} catch (error) {{ out = 'threw ' + error.name }}
    return Response.json({{ out: String(out) }})
}}, {{ public: true }})",
        id = test_id("x")
    ));
    server.insert("notes/notes", "x", "alice's", Some(&alice_id()));
    head(&server, server.route("GET", "/save", Some(alice())));
    let bob = RouteIdentity { user: user("bob", "member"), scopes: None, mark: None, session: None, recheck: None };
    for caller in [Some(bob), None] {
        let (_, _, body) = head(&server, server.route("GET", "/use", caller));
        assert!(!String::from_utf8_lossy(&body).contains("alice's"), "{}", String::from_utf8_lossy(&body));
    }
}

/// A `tx` that a callback kept is closed after the commit, for the handle and for a raw request.
#[test]
fn a_captured_tx_is_closed_after_the_commit() {
    let server = server(
        "routes.get('/t', async (request, ctx) => {
    let saved
    await ctx.db.transaction(async (tx) => { saved = tx })
    let out
    try { out = await saved.get('notes/notes', 'x') } catch (error) { out = error.code }
    const raw = JSON.parse(await __test.request(JSON.stringify({ op: 'get', name: 'x', view: 'tx', as: null, collection: 'notes/notes', id: 'x' })))
    return Response.json({ out, raw: raw.error.code })
})",
    );
    let body = json_of(&server, server.route("GET", "/t", Some(alice())), 200);
    assert_eq!(body, json!({ "out": "transaction_closed", "raw": "transaction_closed" }));
}

/// R15 through `ctx.admin.db`: the write has full authority, so only `Origin.caller` can give the hook the user.
#[test]
fn an_admin_write_of_a_route_has_the_caller_in_its_origin() {
    let server = server(
        "hooks.before('notes/notes', 'create', ({ record, user }) => { record.title = 'by ' + (user === null ? 'nobody' : user.id) })
routes.post('/make', async (request, ctx) => Response.json(await ctx.admin.db.create('notes/notes', { owner: ctx.user.id })))",
    );
    let body = json_of(&server, server.route("POST", "/make", Some(alice())), 200);
    assert_eq!(server.row_text("notes/notes", body["id"].as_str().unwrap(), "title"), Some(format!("by {}", alice_id())));
}

/// Minor 1: the headers `authorization` and `cookie` never reach the function of a route.
#[test]
fn the_authorization_and_cookie_headers_never_reach_a_route() {
    let server = server(
        "routes.get('/h', async (request) => Response.json([request.headers.get('authorization'), request.headers.get('cookie'), request.headers.get('x-test')]))",
    );
    let mut request = server.request("GET", "/h", Some(alice()), None);
    request.headers.push(("authorization".to_string(), "Bearer secret".to_string()));
    request.headers.push(("cookie".to_string(), "session=secret".to_string()));
    assert_eq!(json_of(&server, server.route_request(request), 200), json!([null, null, "one"]));
}

/// A recheck of the caller that gives `answer` each time.
struct FixedCheck(Result<(), CallerGone>);

impl CallerCheck for FixedCheck {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        self.0.map(|()| alice())
    }
}

/// Alice, with a recheck that gives `answer` before each write.
fn rechecked(answer: Result<(), CallerGone>) -> RouteIdentity {
    RouteIdentity { recheck: Some(Recheck(Arc::new(FixedCheck(answer)))), ..alice() }
}

/// The recheck of a route write could not read the session (a fault): the answer is 503 `server_busy` with `Retry-After`,
/// not 401 `session_ended` (the caller may still be there, and the client sends the request again). Nothing is written.
/// The twins: a caller that is gone is 401 `session_ended`; a caller that is there writes.
#[test]
fn a_fault_of_the_recheck_of_a_route_is_503_server_busy() {
    let server =
        server("routes.post('/w', async (request, ctx) => Response.json(await ctx.db.create('notes/notes', { owner: ctx.user.id })))");
    let answer = server.route("POST", "/w", Some(rechecked(Err(CallerGone::Fault))));
    let RouteResponse::Error { status, code, retry_after, .. } = answer else { panic!("not an error answer") };
    assert_eq!((status, code.as_str(), retry_after), (503, "server_busy", Some(1)));
    assert_eq!(server.count_notes_of(&alice_id()), 0, "a write that could not check its caller does not happen");

    let (status, code, ..) = error_of(server.route("POST", "/w", Some(rechecked(Err(CallerGone::Ended)))));
    assert_eq!((status, code.as_str()), (401, "session_ended"));
    assert_eq!(server.count_notes_of(&alice_id()), 0);

    json_of(&server, server.route("POST", "/w", Some(rechecked(Ok(())))), 200);
    assert_eq!(server.count_notes_of(&alice_id()), 1, "a caller that is there writes");
}

/// A test guard that covers the updates of `notes/notes` and lets each pass: a `ctx.db` update then records the
/// version of its row, and the writer checks it.
struct PassUpdates;

impl ferrobase_data::WriteGuard for PassUpdates {
    fn covers(&self, collection: &CollectionName, operation: ferrobase_data::Operation) -> bool {
        *collection == self::collection("notes/notes") && operation == ferrobase_data::Operation::Update
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), ferrobase_data::WriteError> {
        Ok(())
    }
}

/// The answer of `POST /up/<n1>` (a `ctx.db` update of alice's note `n1`) when the note changes after the guards of
/// each of the first `conflicts` attempts of the write: a full-authority write between the hold after the guards and
/// the writer.
fn route_update_with_conflicts(conflicts: usize) -> (Server, RouteResponse) {
    let server = server(
        "routes.post('/up/:id', async (request, ctx) => Response.json(await ctx.db.update('notes/notes', ctx.params.id, { title: 'mine' })))",
    );
    server.insert("notes/notes", "n1", "first", Some(&alice_id()));
    server.db.write_guards().add(&PackageName::parse("passes").unwrap(), Arc::new(PassUpdates));
    let hold = server.db.hold_after_guards_for_tests(conflicts);
    let call = server.spawn_route(server.request("POST", &format!("/up/{}", test_id("n1")), Some(alice()), None));
    for number in 0..conflicts {
        hold.reached.recv_timeout(HANG_GUARD).expect("the write reaches the hold after its guards");
        let set: Row = [("title".to_string(), Value::Text(format!("between {number}")))].into();
        server
            .db
            .write_as(&Authority::Full, vec![Op::Update { collection: collection("notes/notes"), id: RowId::from(test_id("n1")), set }])
            .unwrap();
        hold.release.send(()).unwrap();
    }
    let answer = server.runtime.block_on(async {
        match tokio::time::timeout(HANG_GUARD, call).await {
            Ok(joined) => joined.unwrap(),
            Err(_) => panic!("the route did not answer in {HANG_GUARD:?}"),
        }
    });
    (server, answer)
}

/// Plan dav-4, Task 3e: the guarded row of a `ctx.db` write of a route changes in each of its 3 attempts. The write
/// throws `write_conflict`, and the route that does not catch it answers 409 with that code. Nothing of the route is
/// written. The twin: with one conflict, attempt 2 commits and the route answers 200.
#[test]
fn a_route_write_whose_guarded_row_changes_in_each_attempt_is_409_write_conflict() {
    let (server, answer) = route_update_with_conflicts(3);
    let RouteResponse::Error { status, code, retry_after, .. } = answer else { panic!("not an error answer") };
    assert_eq!((status, code.as_str(), retry_after), (409, "write_conflict", None));
    assert_eq!(server.row_text("notes/notes", &test_id("n1"), "title"), Some("between 2".to_string()));

    let (server, answer) = route_update_with_conflicts(1);
    let body = json_of(&server, answer, 200);
    assert_eq!(body["title"], "mine", "{body}");
    assert_eq!(server.row_text("notes/notes", &test_id("n1"), "title"), Some("mine".to_string()));
}

/// The text encodes of a body (owner decision of 2026-12-21): `new Response(text)`, `Response.json(text)`,
/// `new Response(new Blob([text]))`, `new Response(new TextEncoder().encode(text))`, the body of
/// `new Request(.., { body: text })`, and the body of `new Response(new URLSearchParams({ t: text }))`.
const ENCODES: [&str; 6] = ["text", "json", "blob", "encoder", "request", "form"];

/// The routes of RE1 and RE2: `make(how, text)` gives the response of one encode of `text`.
const ENCODE_ROUTES: &str = "const make = (how, text) => {
    if (how === 'text') return new Response(text)
    if (how === 'json') return Response.json(text)
    if (how === 'blob') return new Response(new Blob([text]))
    if (how === 'request') return new Request('https://example.com/', { method: 'POST', body: text }).arrayBuffer().then((bytes) => new Response(bytes))
    if (how === 'form') return new Response(new URLSearchParams({ t: text }))
    return new Response(new TextEncoder().encode(text))
}
routes.get('/sized/:how/:count', async (request, ctx) => make(ctx.params.how, '\\u00e9'.repeat(Number(ctx.params.count))))
";

/// The code units of RE1: U+0000 and the control character U+001F; one to four bytes for each character; a lone high, a
/// lone low, two highs before a low, a low before a high, and a lone high at the end.
const UNITS: [u16; 15] = [0x0, 0x1f, 0x41, 0xe9, 0x20ac, 0xd83d, 0xde00, 0xd800, 0x78, 0xdc00, 0xd800, 0xd83d, 0xde00, 0xdc00, 0xd800];

/// The WHATWG UTF-8 of the code units `units` (`TextEncoder.encode`): a lone surrogate is U+FFFD, a pair one character.
fn whatwg_utf8(units: &[u16]) -> Vec<u8> {
    char::decode_utf16(units.iter().copied()).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect::<String>().into_bytes()
}

/// The UTF-8 of `JSON.stringify` of the text of `units`: a lone surrogate and a control character with no short escape
/// are the escape `\uxxxx`, in lower case.
fn json_utf8(units: &[u16]) -> Vec<u8> {
    let mut text = String::from("\"");
    for unit in char::decode_utf16(units.iter().copied()) {
        match unit {
            Ok('"') => text.push_str("\\\""),
            Ok('\\') => text.push_str("\\\\"),
            Ok('\u{8}') => text.push_str("\\b"),
            Ok('\t') => text.push_str("\\t"),
            Ok('\n') => text.push_str("\\n"),
            Ok('\u{c}') => text.push_str("\\f"),
            Ok('\r') => text.push_str("\\r"),
            Ok(control) if control < ' ' => text.push_str(&format!("\\u{:04x}", u32::from(control))),
            Ok(character) => text.push(character),
            Err(lone) => text.push_str(&format!("\\u{:04x}", lone.unpaired_surrogate())),
        }
    }
    text.push('"');
    text.into_bytes()
}

/// The body of `URLSearchParams({ t: text })` for the code units `units`: `t=` and the WHATWG
/// `application/x-www-form-urlencoded` bytes of the UTF-8 of the text.
fn form_utf8(units: &[u16]) -> Vec<u8> {
    let mut body = b"t=".to_vec();
    for byte in whatwg_utf8(units) {
        match byte {
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => body.push(byte),
            b' ' => body.push(b'+'),
            _ => body.extend_from_slice(format!("%{byte:02X}").as_bytes()),
        }
    }
    body
}

/// The expected body of the encode `how` of the code units `units`.
fn expected_of(how: &str, units: &[u16]) -> Vec<u8> {
    match how {
        "json" => json_utf8(units),
        "form" => form_utf8(units),
        _ => whatwg_utf8(units),
    }
}

/// The settings of a route call with a call memory of `call` bytes.
fn memory_settings(call: usize) -> PoolSettings {
    PoolSettings { shared_call_memory_bytes: call, shared_thread_memory_bytes: 8 * call, ..settings() }
}

/// The settings of RE2 and of the large twin of RE4: a large text and its bytes need more than the default call memory.
fn big_settings() -> PoolSettings {
    memory_settings(128 * 1024 * 1024)
}

/// The body of a 200 answer to `GET path`.
fn body_of(server: &Server, path: &str) -> Vec<u8> {
    let (status, _, bytes) = head(server, server.route("GET", path, Some(alice())));
    // The answer comes at the head, before the call frees its place: the next call waits no time for one.
    support::wait_for_free_places(&server.pool);
    assert_eq!(status, 200, "{path}");
    bytes
}

/// RE1: each text encode of a body gives the bytes of WHATWG `TextEncoder.encode`; `Response.json` gives those of
/// `JSON.stringify`, which escapes each lone surrogate and control character; `URLSearchParams` gives the form bytes
/// of that UTF-8.
#[test]
fn each_text_encode_of_a_body_gives_the_whatwg_bytes() {
    let units: Vec<String> = UNITS.iter().map(u16::to_string).collect();
    let server = server(&format!(
        "{ENCODE_ROUTES}routes.get('/exact/:how', async (request, ctx) => make(ctx.params.how, String.fromCharCode({})))",
        units.join(", ")
    ));
    for how in ENCODES {
        assert_eq!(body_of(&server, &format!("/exact/{how}")), expected_of(how, &UNITS), "{how}");
    }
}

/// RE2: no text encode runs a JS loop over the text. The polls of the interrupt handler (one for each 10,000 steps of
/// JS) of a route that encodes 1 MiB of text are those of a route that encodes one character, plus a margin of 4 for
/// the other JS that grows with the size (none is expected). A JS encoder adds hundreds of polls for 1 MiB. The bytes
/// are exact.
#[test]
fn no_text_encode_runs_a_js_loop_over_the_text() {
    let counts = EngineCounts::new();
    let server = server_with(ENCODE_ROUTES, PoolSettings { counts: counts.clone(), ..big_settings() });
    let half_mib = 512 * 1024;
    let mut over = Vec::new();
    for how in ENCODES {
        let polls_of = |count: usize| -> (u64, Vec<u8>) {
            let before = counts.interrupt_polls();
            let bytes = body_of(&server, &format!("/sized/{how}/{count}"));
            (counts.interrupt_polls() - before, bytes)
        };
        let (base, _) = polls_of(1);
        let (polls, bytes) = polls_of(half_mib);
        if polls > base + 4 {
            over.push(format!("{how}: {polls} polls; one character: {base}"));
        }
        assert!(bytes == expected_of(how, &vec![0xe9; half_mib]), "{how}: the bytes differ");
    }
    assert!(over.is_empty(), "{over:?}");
}

/// RE4: the encode of `new Response(text)` is synchronous. A wide text of 8 MiB (4 Mi times `€`) fits in a call memory
/// of 16 MiB, but its 12 MiB WTF-8 copy does not. The route catches the error of the encode and answers `caught`, but
/// the call still ends out of memory (a 500 and `route_failed` that names it). The engine makes each `InternalError`
/// (its out-of-memory error too) an error that no `catch` gets, and `native.utf8Encode` keeps that error (it does not
/// throw a new one). The async route function does not reject its promise on such an error: the error leaves through
/// the pending job, and the call ends through its job error. The row of `kv` proves that the text was made before the
/// encode, so the memory ran out in the encode, not in `repeat`. The twin with 128 MiB answers the exact bytes.
#[test]
fn a_caught_out_of_memory_of_a_sync_encode_still_ends_the_call() {
    let count = 4 * 1024 * 1024;
    let code = format!(
        "routes.get('/wide', async () => {{
    const text = '\\u20ac'.repeat({count})
    await kv.set('made', text.length)
    try {{ return new Response(text) }} catch {{ return new Response('caught') }}
}})"
    );
    let small = server_with(&code, memory_settings(16 * 1024 * 1024));
    let (status, code_text, ..) = error_of(small.route("GET", "/wide", Some(alice())));
    assert_eq!((status, code_text.as_str()), (500, "out_of_memory"));
    assert_eq!(small.count("_kv"), 1, "the text was made before the encode");
    let failed = small.events.named("route_failed");
    assert_eq!(failed.len(), 1, "{:?}", small.events.all());
    assert!(format!("{:?}", failed[0]).contains("ran out of memory"), "{:?}", failed[0]);
    let big = server_with(&code, big_settings());
    assert!(body_of(&big, "/wide") == "\u{20ac}".repeat(count).into_bytes(), "the bytes differ");
}

/// The JS text of the code units `units`.
fn js_text(units: &[u16]) -> String {
    let units: Vec<String> = units.iter().map(u16::to_string).collect();
    format!("String.fromCharCode({})", units.join(", "))
}

/// The texts of RB1, as code units: ASCII, characters of 2, 3 and 4 bytes, a lone high, a lone low, and two highs
/// before a low.
const BYTE_CASES: [&[u16]; 7] = [&[0x41], &[0xe9], &[0x20ac], &[0xd83d, 0xde00], &[0xd800], &[0xdc00], &[0xd800, 0xd83d, 0xde00]];

/// The size checks of RB1 to RB3. `keyFits(key)` is `over` when `jobs.enqueue` refuses the key for its bytes (more than
/// 255), `in` when it takes the key, and `other: <error>` for another error. `valueFits(value)` is the same for the
/// value of `kv.set` (JSON of more than 64 KiB). `/sized-*` uses `count` times `é`, and `/wide-*` uses `count` times `€`.
const SIZE_ROUTES: &str = "const keyFits = async (key) => {
    try { await jobs.enqueue('noop', null, { key }); return 'in' } catch (error) {
        return error instanceof TypeError && error.message.includes('bytes') ? 'over' : `other: ${error}`
    }
}
routes.get('/wide-key/:count', async (request, ctx) => new Response(await keyFits('\\u20ac'.repeat(Number(ctx.params.count)))))
routes.get('/wide-value/:count', async (request, ctx) => new Response(await valueFits('\\u20ac'.repeat(Number(ctx.params.count)))))
const valueFits = async (value) => {
    try { await kv.set('v', value); return 'in' } catch (error) {
        return error.code === 'invalid_row' && error.field === 'value' ? 'over' : `other: ${error}`
    }
}
routes.get('/sized-key/:count', async (request, ctx) => new Response(await keyFits('\\u00e9'.repeat(Number(ctx.params.count)))))
routes.get('/sized-value/:count', async (request, ctx) => new Response(await valueFits('\\u00e9'.repeat(Number(ctx.params.count)))))
";

/// RB1: `utf8Over` (the size checks of `kv.set`, tokens and job keys) counts the bytes of WHATWG `TextEncoder.encode`
/// of each text. Rust computes the length `n` of each text. A job key of the text and `255 - n` more bytes fits, and
/// one more byte does not: with the pad before the text (a lone surrogate at the end) and after it. For each
/// well-formed text, the JSON value of `kv.set` fits at 64 KiB and not one byte over (`JSON.stringify` escapes a lone
/// surrogate, so a lone surrogate never reaches the value check). A job key with a lone surrogate that passes the size
/// check is refused after it, by the check of the request (`AFTER_THE_SIZE_CHECK`).
#[test]
fn utf8_bytes_counts_the_whatwg_bytes_of_each_text() {
    let mut checks = Vec::new();
    let mut expected = Vec::new();
    for units in BYTE_CASES {
        let bytes = whatwg_utf8(units).len();
        let text = js_text(units);
        let well_formed = char::decode_utf16(units.iter().copied()).all(|unit| unit.is_ok());
        let fits = if well_formed { "in" } else { AFTER_THE_SIZE_CHECK };
        for (pad, answer) in [(255 - bytes, fits), (256 - bytes, "over")] {
            checks.push(format!("await keyFits('k'.repeat({pad}) + {text})"));
            checks.push(format!("await keyFits({text} + 'k'.repeat({pad}))"));
            expected.extend([answer, answer]);
        }
        if well_formed {
            for (pad, answer) in [(64 * 1024 - 2 - bytes, "in"), (64 * 1024 - 1 - bytes, "over")] {
                checks.push(format!("await valueFits({text} + 'x'.repeat({pad}))"));
                expected.push(answer);
            }
        }
    }
    let server = server(&format!("{SIZE_ROUTES}routes.get('/bytes', async () => Response.json([{}]))", checks.join(", ")));
    let answer = json_of(&server, server.route("GET", "/bytes", Some(alice())), 200);
    let Json::Array(answer) = answer else { panic!("not a list: {answer}") };
    let answer: Vec<&str> = answer
        .iter()
        .map(|item| match item.as_str() {
            Some(text) if text.starts_with(REQUEST_REFUSED) => AFTER_THE_SIZE_CHECK,
            Some(text) => text,
            None => panic!("not a text: {item}"),
        })
        .collect();
    assert_eq!(answer, expected);
}

/// The start of the error of a job key with a lone surrogate after the size check: its request is not valid JSON.
const REQUEST_REFUSED: &str = "other: FerrobaseError: db: the request of the primitive is not valid";

/// The answer of RB1 for such a key.
const AFTER_THE_SIZE_CHECK: &str = "refused after the size check";

/// The polls of the interrupt handler for `GET path` (see RE2), and the body.
fn polls_of(server: &Server, counts: &EngineCounts, path: &str) -> (u64, Vec<u8>) {
    let before = counts.interrupt_polls();
    let bytes = body_of(server, path);
    (counts.interrupt_polls() - before, bytes)
}

/// RB2: the size checks of `kv.set` and of a job key run no JS loop over the text: the polls of a route whose value or
/// key is 1 MiB of text (512 Ki times `é`) are those of a route with one character, plus a margin of 4 (see RE2). The
/// one character fits, and the 1 MiB is refused for its size.
#[test]
fn a_size_check_runs_no_js_loop_over_the_text() {
    let counts = EngineCounts::new();
    let server = server_with(SIZE_ROUTES, PoolSettings { counts: counts.clone(), ..big_settings() });
    let mut over = Vec::new();
    for what in ["key", "value"] {
        let (base, small) = polls_of(&server, &counts, &format!("/sized-{what}/1"));
        let (polls, big) = polls_of(&server, &counts, &format!("/sized-{what}/{}", 512 * 1024));
        assert_eq!((small.as_slice(), big.as_slice()), (b"in".as_slice(), b"over".as_slice()), "{what}");
        if polls > base + 4 {
            over.push(format!("{what}: {polls} polls; one character: {base}"));
        }
    }
    assert!(over.is_empty(), "{over:?}");
}

/// RB3 (review of `72b654fa`): a text far over its limit gets the size refusal also in a call memory that has no room
/// for its UTF-8 copy, because the check sees first that the text has more code units than the limit has bytes.
/// - The key is 4 Mi times `€` (an 8 MiB wide string, 12 MiB of UTF-8), in a call memory of 16 MiB (as RE4).
/// - The value is 8 Mi times `€` (16 MiB, and its JSON 16 MiB more), in a call memory of 54 MiB. Measured with a probe
///   (removed): the refusal passes from 50 MiB; a check that counts the bytes first passes only from 58 MiB.
///
/// A check that counts the bytes first ends each far call out of memory (a 500). The twins are texts at the limit (85
/// times `€` is 255 bytes; the JSON of 21,844 times `€` is 65,534 bytes), which fit.
#[test]
fn a_text_far_over_its_limit_is_refused_with_no_copy() {
    let mib = 1024 * 1024;
    let key = server_with(SIZE_ROUTES, memory_settings(16 * mib));
    let value = server_with(SIZE_ROUTES, memory_settings(54 * mib));
    for (server, path, answer) in [
        (&key, format!("/wide-key/{}", 4 * mib), "over"),
        (&value, format!("/wide-value/{}", 8 * mib), "over"),
        (&key, "/wide-key/85".to_string(), "in"),
        (&value, "/wide-value/21844".to_string(), "in"),
    ] {
        let (status, _, bytes) = match server.route("GET", &path, Some(alice())) {
            RouteResponse::Error { status, code, message, .. } => panic!("{path}: an error answer: {status} {code}: {message}"),
            head_answer => head(server, head_answer),
        };
        assert_eq!((status, String::from_utf8_lossy(&bytes).as_ref()), (200, answer), "{path}");
    }
}

/// The UTF-8 decoder of the Encoding Standard, step by step: the code points of `bytes`, with `None` for each error.
/// It is the reference of RD1, apart from the decoder of the server.
fn whatwg_decode(bytes: &[u8]) -> Vec<Option<char>> {
    let mut out = Vec::new();
    let (mut point, mut needed, mut seen, mut lower, mut upper) = (0u32, 0, 0, 0x80u8, 0xbfu8);
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if needed == 0 {
            match byte {
                0x00..=0x7f => out.push(Some(char::from(byte))),
                0xc2..=0xdf => (needed, point) = (1, u32::from(byte & 0x1f)),
                0xe0..=0xef => {
                    lower = if byte == 0xe0 { 0xa0 } else { 0x80 };
                    upper = if byte == 0xed { 0x9f } else { 0xbf };
                    (needed, point) = (2, u32::from(byte & 0x0f));
                }
                0xf0..=0xf4 => {
                    lower = if byte == 0xf0 { 0x90 } else { 0x80 };
                    upper = if byte == 0xf4 { 0x8f } else { 0xbf };
                    (needed, point) = (3, u32::from(byte & 0x07));
                }
                _ => out.push(None),
            }
            at += 1;
        } else if !(lower..=upper).contains(&byte) {
            // The byte is not part of the sequence: an error, and the byte is read again.
            (point, needed, seen, lower, upper) = (0, 0, 0, 0x80, 0xbf);
            out.push(None);
        } else {
            (lower, upper) = (0x80, 0xbf);
            point = (point << 6) | u32::from(byte & 0x3f);
            seen += 1;
            at += 1;
            if seen == needed {
                out.push(char::from_u32(point));
                (point, needed, seen) = (0, 0, 0);
            }
        }
    }
    if needed != 0 {
        out.push(None);
    }
    out
}

/// The code units of the text of `points` (U+FFFD for each error); with `strip`, a U+FEFF at the start is removed.
fn decoded_units(points: &[Option<char>], strip: bool) -> Vec<u16> {
    let skip = usize::from(strip && points.first() == Some(&Some('\u{feff}')));
    let text: String = points.iter().skip(skip).map(|point| point.unwrap_or(char::REPLACEMENT_CHARACTER)).collect();
    text.encode_utf16().collect()
}

/// The bytes of RD1: valid text of each width and at the ends of each width; a lone continuation byte; truncated
/// sequences (at the end and before ASCII); overlong forms; the surrogates `ED A0 80` and `ED BF BF`; bytes over `F4`;
/// sequences over U+10FFFF; the mixed example of the Unicode Standard (table 3-8); BOMs; and U+0000 (inside a text,
/// and before a bad byte).
const DECODE_CASES: [&[u8]; 43] = [
    &[0x41],
    &[0xc3, 0xa9],
    &[0xe2, 0x82, 0xac],
    &[0xf0, 0x9f, 0x98, 0x80],
    &[0x7f, 0xc2, 0x80, 0xdf, 0xbf, 0xe0, 0xa0, 0x80, 0xed, 0x9f, 0xbf, 0xee, 0x80, 0x80, 0xef, 0xbf, 0xbf],
    &[0xf0, 0x90, 0x80, 0x80, 0xf4, 0x8f, 0xbf, 0xbf],
    &[0x80],
    &[0xbf, 0x41],
    &[0xc2],
    &[0xe2, 0x82],
    &[0xe2, 0x82, 0x41],
    &[0xf0, 0x9f, 0x98],
    &[0xf0, 0x9f, 0x98, 0x41],
    &[0xf0, 0x9f, 0x41, 0x98],
    &[0xc0, 0xaf],
    &[0xc1, 0xbf],
    &[0xe0, 0x80, 0xaf],
    &[0xe0, 0x9f, 0xbf],
    &[0xf0, 0x80, 0x80, 0xaf],
    &[0xf0, 0x8f, 0xbf, 0xbf],
    &[0xed, 0xa0, 0x80],
    &[0xed, 0xbf, 0xbf],
    &[0xed, 0xa0, 0x80, 0xed, 0xb0, 0x80],
    &[0xf5, 0x80, 0x80, 0x80],
    &[0xf8, 0x88, 0x80, 0x80, 0x80],
    &[0xfe],
    &[0xff, 0x41],
    &[0xf4, 0x90, 0x80, 0x80],
    &[0xf7, 0xbf, 0xbf, 0xbf],
    &[0x61, 0xf1, 0x80, 0x80, 0xe1, 0x80, 0xc2, 0x62, 0x80, 0x63, 0x80, 0xbf, 0x64],
    &[0xc2, 0xc3, 0xa9],
    &[0xe2, 0xe2, 0x82, 0xac],
    &[],
    &[0xef, 0xbb, 0xbf],
    &[0xef, 0xbb, 0xbf, 0x61],
    &[0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf],
    &[0xef, 0xbb, 0xbf, 0xff],
    &[0x61, 0xef, 0xbb, 0xbf],
    &[0xef, 0xbb],
    &[0xef, 0xbb, 0x61],
    &[0xff, 0xef, 0xbb, 0xbf],
    &[0x61, 0x00, 0x62],
    &[0x00, 0xff],
];

/// The message of the `TypeError` of a fatal decode of bytes that are not valid UTF-8.
const NOT_UTF8: &str = "TypeError: TextDecoder.decode: the input is not valid UTF-8";

/// RD1: `TextDecoder.decode`, `Blob.text()` and `body.text()` give the UTF-8 decode of the Encoding Standard for each
/// case of `DECODE_CASES`: the decoder of the standard, step by step in Rust (`whatwg_decode`), gives the expected code
/// units. For each case: the default decoder (one BOM at the start is removed), `ignoreBOM: true` (it stays), `fatal:
/// true` (a `TypeError` for an error), `Blob.text()` and `Response.text()`. `String::from_utf8_lossy` gives the same
/// text as the reference for each case. It also checks the windows of a view, `stream` (not supported: a `TypeError`;
/// `stream: false` decodes), and `body.json()` after a BOM.
#[test]
fn each_decode_gives_the_whatwg_text() {
    let cases: Vec<String> = DECODE_CASES.iter().map(|bytes| format!("{bytes:?}")).collect();
    let server = server(&format!(
        "const units = (text) => {{ const out = []; for (let i = 0; i < text.length; i++) out.push(text.charCodeAt(i)); return out }}
const attempt = (run) => {{ try {{ return units(run()) }} catch (error) {{ return `${{error.name}}: ${{error.message}}` }} }}
routes.get('/decode', async () => {{
    const out = []
    for (const bytes of [{}]) {{
        const view = new Uint8Array(bytes)
        out.push(attempt(() => new TextDecoder().decode(view)))
        out.push(attempt(() => new TextDecoder('utf-8', {{ ignoreBOM: true }}).decode(view)))
        out.push(attempt(() => new TextDecoder('utf-8', {{ fatal: true }}).decode(view)))
        out.push(units(await new Blob([view]).text()))
        out.push(units(await new Response(view).text()))
    }}
    return Response.json(out)
}})
routes.get('/options', async () => {{
    const view = new Uint8Array([0x78, 0xc3, 0xa9, 0xff, 0x78])
    return Response.json([
        new TextDecoder().decode(view.subarray(1, 3)),
        new TextDecoder().decode(new DataView(view.buffer, 2, 3)),
        new TextDecoder().decode(view.buffer),
        attempt(() => new TextDecoder().decode(view, {{ stream: true }})),
        new TextDecoder().decode(view, {{ stream: false }}),
        await new Response(new Uint8Array([0xef, 0xbb, 0xbf, 0x22, 0xc3, 0xa9, 0x22])).json(),
    ])
}})",
        cases.join(", ")
    ));
    let answer = json_of(&server, server.route("GET", "/decode", Some(alice())), 200);
    let Json::Array(answer) = answer else { panic!("not a list: {answer}") };
    let mut answers = answer.chunks(5);
    for bytes in DECODE_CASES {
        let points = whatwg_decode(bytes);
        let all = decoded_units(&points, false);
        assert_eq!(String::from_utf8_lossy(bytes).encode_utf16().collect::<Vec<_>>(), all, "from_utf8_lossy differs for {bytes:x?}");
        let text = json!(decoded_units(&points, true));
        let fatal = if points.contains(&None) { json!(NOT_UTF8) } else { text.clone() };
        let expected = [text.clone(), json!(all), fatal, text.clone(), text];
        assert_eq!(answers.next(), Some(expected.as_slice()), "default, ignoreBOM, fatal, Blob.text, Response.text of {bytes:x?}");
    }
    assert_eq!(answers.next(), None, "one answer for each case");
    let stream = "TypeError: TextDecoder.decode: the stream option is not supported";
    assert_eq!(
        json_of(&server, server.route("GET", "/options", Some(alice())), 200),
        json!(["\u{e9}", "\u{fffd}\u{fffd}x", "x\u{e9}\u{fffd}x", stream, "x\u{e9}\u{fffd}x", "\u{e9}"])
    );
}

/// The routes of RD2: `GET /decode-sized/<how>/<count>` decodes the UTF-8 of `count` times `é` and answers the text.
/// `json` decodes the JSON string of it.
const DECODE_ROUTES: &str = "routes.get('/decode-sized/:how/:count', async (request, ctx) => {
    const how = ctx.params.how
    const text = '\\u00e9'.repeat(Number(ctx.params.count))
    const bytes = new TextEncoder().encode(how === 'json' ? `\"${text}\"` : text)
    if (how === 'decoder') return new Response(new TextDecoder().decode(bytes))
    if (how === 'blob') return new Response(await new Blob([bytes]).text())
    if (how === 'text') return new Response(await new Response(bytes).text())
    return new Response(await new Response(bytes).json())
})
";

/// RD2: no decode runs a JS loop over the bytes: `TextDecoder.decode`, `Blob.text()`, `body.text()` and `body.json()`.
/// The polls of a route that decodes 1 MiB (512 Ki times `é`) are those of a route that decodes one character, plus a
/// margin of 4 (see RE2). The text is exact.
#[test]
fn no_decode_runs_a_js_loop_over_the_bytes() {
    let counts = EngineCounts::new();
    let server = server_with(DECODE_ROUTES, PoolSettings { counts: counts.clone(), ..big_settings() });
    let half_mib = 512 * 1024;
    let mut over = Vec::new();
    for how in ["decoder", "blob", "text", "json"] {
        let (base, _) = polls_of(&server, &counts, &format!("/decode-sized/{how}/1"));
        let (polls, bytes) = polls_of(&server, &counts, &format!("/decode-sized/{how}/{half_mib}"));
        if polls > base + 4 {
            over.push(format!("{how}: {polls} polls; one character: {base}"));
        }
        assert!(bytes == "\u{e9}".repeat(half_mib).into_bytes(), "{how}: the text differs");
    }
    assert!(over.is_empty(), "{over:?}");
}

/// The hooks of the tests of the hook context: each records the `user`, the `authority` and the `origin` of its context. A
/// `before` hook of `notes/notes` puts them in the title and writes a row of `notes/vault`; a `beforeCommit` and an `after`
/// hook of `notes/notes` write a row of `notes/vault` too. Each of these writes has full authority, and the `before` hook
/// of `notes/vault` adds what it sees (the context of a hook's own write). The guard refuses each write whose context
/// does not have the authority `user` (a guard runs only for a user's op), whose `user` is not the owner of the note (the
/// user whose rules the op has: each write here makes a note of it), or whose `origin` is not `client` for the note of a
/// client write (title `from-client`) and `server` for the others.
/// `/as` and `/as-db` write as bob for the caller alice: `tx.as(bob)` in a transaction of `ctx.admin.db`, and
/// `ctx.admin.db.as(bob)` outside a transaction.
fn context_hooks() -> String {
    let bob = bob_id();
    let routes = format!(
        "const bob = {{ id: '{bob}', role: 'member' }}
routes.post('/as', async (request, ctx) =>
    Response.json(await ctx.admin.db.transaction((tx) => tx.as(bob).create('notes/notes', {{ owner: bob.id }}))))
routes.post('/as-db', async (request, ctx) => Response.json(await ctx.admin.db.as(bob).create('notes/notes', {{ owner: bob.id }})))
"
    );
    format!("{CONTEXT_HOOKS}{routes}")
}

/// The part of [`context_hooks`] that names no test id.
const CONTEXT_HOOKS: &str =
    "const seen = (ctx) => JSON.stringify({ user: ctx.user === null ? null : ctx.user.id, authority: ctx.authority, origin: ctx.origin })
hooks.guard('notes/notes', 'create', (ctx) => {
    const origin = ctx.values.title === 'from-client' ? 'client' : 'server'
    if (ctx.authority !== 'user' || ctx.user === null || ctx.user.id !== ctx.values.owner || ctx.origin !== origin) {
        throw reject('bad_context', seen(ctx))
    }
})
hooks.before('notes/notes', 'create', async (ctx) => {
    ctx.record.title = 'before:' + seen(ctx)
    await ctx.db.create('notes/vault', { title: 'nested:' + seen(ctx) })
})
hooks.beforeCommit('notes/notes', async (ctx) => { await ctx.db.create('notes/vault', { title: 'commit:' + seen(ctx) }) })
hooks.after('notes/notes', 'create', async (ctx) => { await ctx.db.create('notes/vault', { title: 'after:' + seen(ctx) }) })
hooks.before('notes/vault', 'create', (ctx) => { ctx.record.title = ctx.record.title + '|vault:' + seen(ctx) })
routes.post('/user', async (request, ctx) => Response.json(await ctx.db.create('notes/notes', { owner: ctx.user.id })))
routes.post('/admin', async (request, ctx) => Response.json(await ctx.admin.db.create('notes/notes', { owner: ctx.user.id })))
routes.post('/user-tx', async (request, ctx) =>
    Response.json(await ctx.db.transaction((tx) => tx.create('notes/notes', { owner: ctx.user.id }))))
routes.post('/admin-tx', async (request, ctx) =>
    Response.json(await ctx.admin.db.transaction((tx) => tx.create('notes/notes', { owner: ctx.user.id }))))
";

/// What a hook context records: `{"user":…,"authority":…,"origin":…}`.
fn seen(user: Option<&str>, authority: &str, origin: &str) -> String {
    json!({ "user": user, "authority": authority, "origin": origin }).to_string()
}

impl Server {
    /// A client write of `user`, as the sync server makes it: the session, the guards, then the write.
    fn client_write(&self, user: &User, ops: Vec<Op>) -> Result<(), ferrobase_data::WriteError> {
        use ferrobase_data::ServerCode;
        let mut session = self.pool.session(&ops).map_err(|_| ferrobase_data::WriteError::Busy)?;
        let origin = ferrobase_data::Origin::client("context-test".to_string(), user.clone());
        if let Some(session) = session.as_mut() {
            let old = vec![None; ops.len()];
            self.pool.guard(session.as_mut(), user, &origin, &ops, &old)?;
        }
        self.db.write_keyed_with(&Authority::User(user.clone()), origin, None, ops, session).map(|_| ())
    }

    /// The titles of the rows of `notes/vault` after the `after` runs settled.
    fn vault_titles(&self) -> std::collections::BTreeSet<String> {
        self.runtime.block_on(support::settle(&self.after));
        let rows = self.db.find_records(&Authority::Full, &collection("notes/vault"), None, &[], None).unwrap();
        rows.into_iter()
            .map(|row| match row.get("title") {
                Some(Value::Text(title)) => title.clone(),
                other => panic!("a vault row with the title {other:?}"),
            })
            .collect()
    }
}

/// The note title and the vault titles of one write by alice from `origin` whose `before` hook sees the authority `before`
/// and whose `beforeCommit` and `after` hooks see the authority `commit`; each of the three sees `origin`. The `before`
/// hooks of the writes of the `before` and the `beforeCommit` hook (full authority) keep the caller and see the origin
/// `hook`; that of the write of the `after` run has no caller and sees the origin `server` (a new transaction).
fn expected(before: &str, commit: &str, origin: &str) -> (String, std::collections::BTreeSet<String>) {
    let alice = alice_id();
    let title = format!("before:{}", seen(Some(&alice), before, origin));
    let vault = [
        format!("nested:{}|vault:{}", seen(Some(&alice), before, origin), seen(Some(&alice), "full", "hook")),
        format!("commit:{}|vault:{}", seen(Some(&alice), commit, origin), seen(Some(&alice), "full", "hook")),
        format!("after:{}|vault:{}", seen(Some(&alice), commit, origin), seen(None, "full", "server")),
    ];
    (title, vault.into_iter().collect())
}

/// The hook context of a client write: the caller as `user`, the authority `user`, the origin `client`.
#[test]
fn the_hooks_of_a_client_write_see_the_caller_and_user_authority() {
    let server = server(&context_hooks());
    let row: Row = [
        ("id".to_string(), Value::Text(test_id("c1"))),
        ("owner".to_string(), Value::Text(alice_id())),
        ("title".to_string(), Value::Text("from-client".to_string())),
    ]
    .into();
    let written = server.client_write(&alice().user, vec![Op::Insert { collection: collection("notes/notes"), row }]);
    assert_eq!(written, Ok(()), "the guard sees the authority user, alice as its user and the origin client");
    let title = server.row_text("notes/notes", &test_id("c1"), "title").unwrap();
    assert_eq!((title, server.vault_titles()), expected("user", "user", "client"));
}

/// The hook context of the writes of a route: `user` is the caller of the route for `ctx.db` and also for `ctx.admin.db`;
/// `authority` says how the write ran. A transaction of `ctx.db` is the caller's (`user`); one of `ctx.admin.db` is
/// `full`, also when its op runs through `tx.as(bob)`, whose `before` hook sees `user`. An op of `as(bob)` keeps the caller
/// alice as `user`, not bob; outside a transaction (`db.as(bob)`) it is the write at depth 0, so its `beforeCommit` and
/// `after` hooks see `user` too. Each is a write of server code: its hooks see the origin `server`.
#[test]
fn the_hooks_of_a_route_write_see_the_caller_and_the_authority_of_the_write() {
    let cases = [
        ("/user", "user", "user"),
        ("/admin", "full", "full"),
        ("/user-tx", "user", "user"),
        ("/admin-tx", "full", "full"),
        ("/as", "user", "full"),
        ("/as-db", "user", "user"),
    ];
    for (path, before, commit) in cases {
        let server = server(&context_hooks());
        let body = json_of(&server, server.route("POST", path, Some(alice())), 200);
        let title = server.row_text("notes/notes", body["id"].as_str().unwrap(), "title").unwrap();
        assert_eq!((title, server.vault_titles()), expected(before, commit, "server"), "{path}");
    }
}

/// The code of the README example of a field that server code computes ("Rules"): `total` of `notes/invoices` has the
/// write rule `or()`. A `before` hook sets it for a create titled `before`; a `beforeCommit` hook writes it through its
/// `db` for a create titled `commit`. The route `/total/:id` writes it through `ctx.db`, then through `ctx.admin.db`.
const COMPUTED_FIELD: &str =
    "hooks.before('notes/invoices', 'create', (ctx) => { if (ctx.record.title === 'before') ctx.record.total = 7 })
hooks.beforeCommit('notes/invoices', async (ctx) => {
    for (const change of ctx.changes) {
        if (change.record !== null && change.record.title === 'commit' && change.record.total !== 9) {
            await ctx.db.update('notes/invoices', change.id, { total: 9 })
        }
    }
})
const attempt = async (run) => { try { await run(); return 'ok' } catch (error) { return `${error.code} ${error.message}` } }
routes.post('/total/:id', async (request, ctx) => Response.json({
    user: await attempt(() => ctx.db.update('notes/invoices', ctx.params.id, { total: 5 })),
    admin: await attempt(() => ctx.admin.db.update('notes/invoices', ctx.params.id, { total: 6 })),
}))
";

impl Server {
    /// The integer of the field `field` of the row `id`, or `None` for no row or no integer.
    fn row_int(&self, name: &str, id: &str, field: &str) -> Option<i64> {
        let row = self.db.get_record(&Authority::Full, &collection(name), &RowId::from(id)).unwrap()?;
        match row.get(field) {
            Some(Value::Int(number)) => Some(*number),
            _ => None,
        }
    }
}

/// A row of `notes/invoices` of alice with the title `title` and, when given, the total `total`.
fn invoice(id: &str, title: &str, total: Option<i64>) -> Row {
    let mut row: Row = [
        ("id".to_string(), Value::Text(test_id(id))),
        ("owner".to_string(), Value::Text(alice_id())),
        ("title".to_string(), Value::Text(title.to_string())),
    ]
    .into();
    if let Some(total) = total {
        row.insert("total".to_string(), Value::Int(total));
    }
    row
}

/// The claims of the README for a field that server code computes: a client write of `total` is `rule_denied` and names
/// the field, a client create that leaves it out passes; `ctx.db` of a route is refused and `ctx.admin.db` passes; a
/// `before` hook that sets `record.total` in a client write and a `beforeCommit` hook that writes it through its `db` pass.
#[test]
fn a_field_that_server_code_computes_is_refused_to_a_client_and_to_ctx_db_and_written_by_hooks_and_admin_db() {
    let server = server(COMPUTED_FIELD);
    let invoices = collection("notes/invoices");
    let user = alice().user;

    let denied = server.client_write(&user, vec![Op::Insert { collection: invoices.clone(), row: invoice("i1", "client", Some(3)) }]);
    let Err(error) = denied else { panic!("a client create that sets total passed") };
    assert_eq!(error.code(), "rule_denied", "{error}");
    assert!(error.to_string().contains("\"total\""), "the message names the field: {error}");
    assert!(server.row_text("notes/invoices", &test_id("i1"), "title").is_none());

    let created = server.client_write(&user, vec![Op::Insert { collection: invoices.clone(), row: invoice("i2", "client", None) }]);
    assert_eq!(created, Ok(()), "a client create that leaves total out passes");
    let set: Row = [("total".to_string(), Value::Int(4))].into();
    let denied = server.client_write(&user, vec![Op::Update { collection: invoices.clone(), id: RowId::from(test_id("i2")), set }]);
    let Err(error) = denied else { panic!("a client update of total passed") };
    assert_eq!(error.code(), "rule_denied", "{error}");
    assert!(error.to_string().contains("\"total\""), "{error}");

    let body = json_of(&server, server.route("POST", &format!("/total/{}", test_id("i2")), Some(alice())), 200);
    let refused = body["user"].as_str().unwrap();
    assert!(refused.starts_with("rule_denied ") && refused.contains("total"), "ctx.db is refused and names the field: {body}");
    assert_eq!(body["admin"], "ok", "ctx.admin.db writes total: {body}");
    assert_eq!(server.row_int("notes/invoices", &test_id("i2"), "total"), Some(6));

    let hooked = server.client_write(&user, vec![Op::Insert { collection: invoices.clone(), row: invoice("i3", "before", None) }]);
    assert_eq!(hooked, Ok(()), "a before hook sets total in a client write");
    assert_eq!(server.row_int("notes/invoices", &test_id("i3"), "total"), Some(7));

    let committed = server.client_write(&user, vec![Op::Insert { collection: invoices, row: invoice("i4", "commit", None) }]);
    assert_eq!(committed, Ok(()), "a beforeCommit hook writes total through its db");
    assert_eq!(server.row_int("notes/invoices", &test_id("i4"), "total"), Some(9));
}

/// The routes of the tests of `ctx.client`: the client as the route sees it, and the sorted names of the request headers.
const CLIENT_ROUTES: &str = "routes.get('/client', async (_request, ctx) => Response.json({
    client: ctx.client, frozen: ctx.client === null || Object.isFrozen(ctx.client),
}), { public: true })
routes.get('/headers', async (request) => {
    const names = []
    for (const [name] of request.headers) names.push(name)
    return Response.json(names.sort())
}, { public: true })
";

/// The public request `GET path` with the client `client` and the headers `headers`.
fn client_request(server: &Server, path: &str, client: Option<ClientAddress>, headers: &[(&str, &str)]) -> RouteRequest {
    let mut request = server.request("GET", path, None, None);
    request.client = client;
    request.headers = headers.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect();
    request
}

/// G19: a request with no client (no socket peer) gives `ctx.client === null`.
#[test]
fn ctx_client_is_null_for_a_request_with_no_client() {
    let server = server(CLIENT_ROUTES);
    let answer = server.route_request(client_request(&server, "/client", None, &[]));
    assert_eq!(json_of(&server, answer, 200), json!({ "client": null, "frozen": true }));
}

/// G19, R3: `ctx.client` has the address and the network of the server, and the route cannot change it.
#[test]
fn ctx_client_has_the_address_and_the_network_and_is_frozen() {
    let server = server(CLIENT_ROUTES);
    let client = ClientAddress { address: "2001:db8:1:2::5".parse().unwrap(), network: "2001:db8:1:2::/64".parse().unwrap() };
    let answer = server.route_request(client_request(&server, "/client", Some(client), &[]));
    assert_eq!(
        json_of(&server, answer, 200),
        json!({ "client": { "address": "2001:db8:1:2::5", "network": "2001:db8:1:2::/64" }, "frozen": true })
    );
}

/// G19, ruling 6: `ctx.limit` of a route is the same function object as `kv.limit`.
#[test]
fn ctx_limit_is_kv_limit_in_a_route() {
    let server =
        server("routes.get('/limit', async (_request, ctx) => Response.json(typeof kv.limit === 'function' && ctx.limit === kv.limit))");
    assert_eq!(json_of(&server, server.route("GET", "/limit", Some(alice())), 200), json!(true));
}

/// G19, R4 (ruling 11): the pool drops each header that can carry a client address, as the HTTP layer does.
#[test]
fn the_pool_drops_the_forwarded_chain_too() {
    let server = server(CLIENT_ROUTES);
    let headers = [
        ("x-forwarded-for", "203.0.113.9"),
        ("Forwarded", "for=203.0.113.9"),
        ("x-real-ip", "203.0.113.9"),
        ("True-Client-IP", "203.0.113.9"),
        ("cf-connecting-ip", "203.0.113.9"),
        ("x-test", "one"),
    ];
    let answer = server.route_request(client_request(&server, "/headers", None, &headers));
    assert_eq!(json_of(&server, answer, 200), json!(["x-test"]));
}

/// G121-(3), owner decision D5: the error answer of a route call that committed has the seq of its last commit, the
/// same rule as the RPC error body. A route that throws before any write has none; a `rejected` after a write keeps its
/// status 400 and has the seq.
#[test]
fn a_route_that_fails_after_a_commit_answers_its_seq() {
    let server = server(&format!(
        "routes.post('/written/:how', async (request, ctx) => {{
    await ctx.admin.db.create('notes/notes', {{ owner: '{bob}', title: 'stored' }})
    if (ctx.params.how === 'rejected') throw reject('bad_title', 'the title is bad')
    throw new Error('x')
}})
routes.post('/early', async () => {{ throw new Error('x') }})",
        bob = bob_id()
    ));
    let seq_of = |answer: RouteResponse| match answer {
        RouteResponse::Error { status, code, seq, .. } => (status, code, seq),
        RouteResponse::Head { status, .. } => panic!("a head answer: {status}"),
    };
    let thrown = seq_of(server.route("POST", "/written/thrown", Some(alice())));
    assert_eq!(thrown, (500, "server_error".to_string(), Some(server.db.seq().unwrap())), "the seq of the create");
    assert_eq!(seq_of(server.route("POST", "/early", Some(alice()))), (500, "server_error".to_string(), None));
    let rejected = seq_of(server.route("POST", "/written/rejected", Some(alice())));
    assert_eq!(rejected, (400, "rejected".to_string(), Some(server.db.seq().unwrap())));
    assert_eq!(server.count_notes_of(&bob_id()), 2, "both creates are stored");
}

/// Owner ruling (4) of Task 5: the route's own `Response` of any status, after a commit, has the seq of the last commit
/// before its head; one with no commit has none.
#[test]
fn a_route_response_after_a_commit_has_its_seq() {
    let server = server(&format!(
        "routes.post('/answer/:status', async (request, ctx) => {{
    await ctx.admin.db.create('notes/notes', {{ owner: '{bob}', title: 'stored' }})
    return new Response('done', {{ status: Number(ctx.params.status) }})
}})
routes.post('/quiet', async () => new Response('quiet'))",
        bob = bob_id()
    ));
    let seq_of = |answer: RouteResponse| match answer {
        RouteResponse::Head { status, seq, .. } => (status, seq),
        RouteResponse::Error { status, code, .. } => panic!("an error answer: {status} {code}"),
    };
    for status in [200_u16, 409] {
        let answer = seq_of(server.route("POST", &format!("/answer/{status}"), Some(alice())));
        assert_eq!(answer, (status, Some(server.db.seq().unwrap())), "the seq of the create, status {status}");
    }
    assert_eq!(seq_of(server.route("POST", "/quiet", Some(alice()))), (200, None));
}

/// Owner ruling Q1 of Task 5: a call with no signed-in caller never names its commits. A public route with no caller
/// that writes through `ctx.admin.db` has no seq in its own answer, and none in its error answer.
#[test]
fn a_route_with_no_caller_names_no_seq() {
    let server = server(&format!(
        "routes.post('/public/:how', async (request, ctx) => {{
    await ctx.admin.db.create('notes/notes', {{ owner: '{bob}', title: 'stored' }})
    if (ctx.params.how === 'fails') throw new Error('x')
    return new Response('done')
}}, {{ public: true }})",
        bob = bob_id()
    ));
    match server.route("POST", "/public/answers", None) {
        RouteResponse::Head { status, seq, .. } => assert_eq!((status, seq), (200, None)),
        RouteResponse::Error { status, code, .. } => panic!("an error answer: {status} {code}"),
    }
    match server.route("POST", "/public/fails", None) {
        RouteResponse::Error { status, seq, .. } => assert_eq!((status, seq), (500, None)),
        RouteResponse::Head { status, .. } => panic!("a head answer: {status}"),
    }
    assert_eq!(server.count_notes_of(&bob_id()), 2, "both creates are stored");
}

/// The seq of a route answer can come from the commit of a `db.transaction`, not only from a write outside one.
#[test]
fn a_route_answer_has_the_seq_of_a_transaction_commit() {
    let server = server(&format!(
        "routes.post('/tx', async (request, ctx) => {{
    await ctx.admin.db.transaction(async (tx) => {{ await tx.create('notes/notes', {{ owner: '{bob}', title: 'in tx' }}) }})
    return new Response('done')
}})",
        bob = bob_id()
    ));
    match server.route("POST", "/tx", Some(alice())) {
        RouteResponse::Head { status, seq, .. } => assert_eq!((status, seq), (200, Some(server.db.seq().unwrap()))),
        RouteResponse::Error { status, code, .. } => panic!("an error answer: {status} {code}"),
    }
}
