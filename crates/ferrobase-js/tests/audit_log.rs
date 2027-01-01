//! `db.auditLog(query)` of server code (design `docs/specs/2026-12-22-audit-core-design.md`, section 12): the global `db`
//! and `ctx.admin.db` read each row; `db.as(user)` and `ctx.db` of a route read as the reader of the users row of the
//! user. A route caller with an API token, and a caller of a session kind that is not a sign-in or an impersonation
//! session, are `forbidden`. A transaction, a hook and the view `ctx` have no read of the audit log. The answer is
//! `{ rows, next }`, the JSON of `ferrobase_data::AuditPage`.
//!
//! The check of the reader of a user is the stand-in of `ferrobase-data/tests/audit_log.rs` (the auth crate attaches the
//! real one and tests it): a superuser reads all, the role `admin` reads as a manager, each other user (also a disabled
//! one) reads nothing. `notes/items` is registered with `readers: 'rule'`, `notes/staff` with `readers: 'managers'`.
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    AuditEntry, AuditPage, AuditQuery, AuditReader, AuditReaders, AuditSet, Authority, CollectionName, Database, Durability, Op, Options,
    PackageName, Row, Schema, SessionKindValue, SessionValues, User, Value, test_id,
};
use ferrobase_js::{
    CallerCheck, CallerGone, Pool, Recheck, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody,
    RouteScopes,
};
use rusqlite::OptionalExtension as _;
use serde_json::{Value as Json, json};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with};

/// The core collection `audit`, as `crates/ferrobase/core/schema.compiled.json` has it (with a read rule that no user passes).
const CORE: &str = r#"{"formatVersion":7,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

const NOTES: &str = r#"{"formatVersion":7,"collections":{
    "items":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "staff":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "hooked":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

fn collection(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), NOTES).unwrap()).unwrap();
    let entry = |readers| AuditEntry { fields: vec!["name".into()], redact: Vec::new(), parent: None, readers };
    let set =
        AuditSet::new([(collection("notes/items"), entry(AuditReaders::Rule)), (collection("notes/staff"), entry(AuditReaders::Managers))])
            .with_managers(vec!["admin".into()]);
    schema.set_audit(set);
    schema.validate().unwrap();
    schema
}

/// The code of the tests. `run(work)` answers the value, or `{ code, message }` of the throw.
fn code() -> String {
    let user = |name: &str, role: &str| format!("{{ id: '{}', role: '{role}' }}", test_id(name));
    format!(
        "import {{ routes, jobs, hooks, db, reject }} from 'ferrobase:server'
const run = async (work) => {{ try {{ return await work() }} catch (error) {{ return {{ code: error.code ?? error.name, message: error.message }} }} }}
const raw = async (fields) => JSON.parse(await __test.request(JSON.stringify(fields)))
jobs.define('all', async () => db.auditLog({{ limit: 200 }}))
jobs.define('none', async () => db.auditLog())
jobs.define('paged', async () => {{
    const one = await db.auditLog({{ limit: 2 }})
    const two = await db.auditLog({{ limit: 2, before: one.next }})
    return [one, two]
}})
jobs.define('as-admin', async () => run(() => db.as({admin}).auditLog({{ limit: 200 }})))
jobs.define('as-root', async () => run(() => db.as({root}).auditLog({{ limit: 200 }})))
jobs.define('as-member', async () => run(() => db.as({member}).auditLog()))
jobs.define('as-disabled', async () => run(() => db.as({disabled}).auditLog()))
jobs.define('bad-limit', async () => run(() => db.auditLog({{ limit: 0 }})))
jobs.define('bad-cursor', async () => run(() => db.auditLog({{ before: 'x' }})))
jobs.define('bad-field', async () => run(() => db.auditLog({{ other: 1 }})))
jobs.define('bad-type', async () => run(() => db.auditLog('x')))
jobs.define('in-tx', async () => db.transaction(async (tx) => ({{ tx: typeof tx.auditLog, global: (await run(() => db.auditLog())).code }})))
jobs.define('raw-tx', async () => raw({{ op: 'auditLog', name: 'x', view: 'tx', as: null, query: null }}))
jobs.define('raw-ctx', async () => raw({{ op: 'auditLog', name: 'x', view: 'ctx', as: null, query: null }}))
hooks.before('notes/hooked', 'create', async () => {{
    const answer = await raw({{ op: 'auditLog', name: 'x', view: 'ctx', as: null, query: null }})
    throw reject('seen', answer.error.code)
}})
jobs.define('hook', async () => {{
    try {{ await db.create('notes/hooked', {{}}); return 'created' }} catch (error) {{ return `${{error.code}}:${{error.reason}}:${{error.message}}` }}
}})
routes.get('/log', async (request, ctx) => Response.json(await run(() => ctx.db.auditLog({{ limit: 200 }}))))
routes.get('/admin-log', async (request, ctx) => Response.json(await run(() => ctx.admin.db.auditLog({{ limit: 200 }}))))
routes.get('/global', async (request, ctx) => Response.json(await run(() => db.auditLog())))
routes.get('/admin-as-caller', async (request, ctx) => Response.json(await run(() => ctx.admin.db.as(ctx.user).auditLog({{ limit: 200 }}))))
routes.get('/admin-as-other', async (request, ctx) => Response.json(await run(() => ctx.admin.db.as({admin}).auditLog({{ limit: 200 }}))))
",
        admin = user("admin", "member"),
        root = user("root", "member"),
        member = user("member", "admin"),
        disabled = user("disabled", "admin"),
    )
}

/// The stand-in check of the module doc.
fn check() -> ferrobase_data::AuditReaderCheck {
    Arc::new(|conn, user| {
        let row: Option<(i64, String, i64, i64)> = conn
            .query_row("SELECT superuser, role, disabled, deleted FROM users WHERE id = ?1", [user], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?;
        Ok(match row {
            Some((1, _, 0, 0)) => Some(AuditReader::All),
            Some((0, role, 0, 0)) if role == "admin" => Some(AuditReader::Managers),
            _ => None,
        })
    })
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
    db: Arc<Database>,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
}

fn insert(address: &str, short: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("name".to_string(), Value::Text(short.into()))].into();
    Op::Insert { collection: collection(address), row }
}

/// A server of [`code`], with the users of the module doc, the stand-in check, and the rows of two writes: `i1` and `s1`,
/// then `i2`.
fn server() -> Server {
    let timer = TestTimer::held();
    let pool = Pool::start_with_timer(bundle(&code()), Arc::new(schema()), shared_settings(1, 8), timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    // This test server has no core `users` collection, only the table that the check reads.
    let users = [("admin", "admin", 0, 0), ("root", "member", 1, 0), ("member", "member", 0, 0), ("disabled", "admin", 0, 1)];
    db.with_writer(move |conn| {
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY, role TEXT NOT NULL, superuser INTEGER NOT NULL, disabled INTEGER NOT NULL, \
             deleted INTEGER NOT NULL DEFAULT 0) STRICT",
        )?;
        for (name, role, superuser, disabled) in users {
            conn.execute(
                "INSERT INTO users (id, role, superuser, disabled) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![test_id(name), role, superuser, disabled],
            )?;
        }
        Ok::<(), rusqlite::Error>(())
    })
    .unwrap()
    .unwrap();
    db.attach_audit_reader(check());
    db.write_as(&Authority::Full, vec![insert("notes/items", "i1"), insert("notes/staff", "s1")]).unwrap();
    db.write_as(&Authority::Full, vec![insert("notes/items", "i2")]).unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio_runtime_with(&collect_events());
    Server { _dir: dir, db, pool, runtime }
}

impl Server {
    /// The JSON of the page of `reader` with the limit `limit`, read by Rust.
    fn page(&self, reader: AuditReader, limit: u32) -> Json {
        let page: AuditPage = self.db.audit_log(reader, &AuditQuery { limit, ..AuditQuery::default() }).unwrap();
        serde_json::to_value(page).unwrap()
    }

    fn job(&self, name: &str) -> Json {
        let pool = self.pool.clone();
        let name = name.to_string();
        let result = self
            .runtime
            .block_on(async move { tokio::time::timeout(HANG_GUARD, pool.run_for_tests(&name, "{}")).await.expect("the job ends") });
        serde_json::from_str(&result.unwrap_or_else(|error| panic!("the job failed: {error:?}"))).unwrap()
    }

    fn get(&self, path: &str, caller: Option<RouteIdentity>) -> Json {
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
        let pool = self.pool.clone();
        let answer = self
            .runtime
            .block_on(async move { tokio::time::timeout(HANG_GUARD, pool.route(request, limits())).await.expect("the route answers") });
        // The answer comes at the head, before the call frees its place: the next call waits no time for one.
        support::wait_for_free_places(&self.pool);
        let RouteResponse::Head { status, body, .. } = answer else { panic!("an error answer for {path}") };
        let RouteResponseBody::Bytes(bytes) = body else { panic!("a body in memory for {path}") };
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn of_kind(name: &str, role: &str, kind: SessionKindValue) -> User {
    User { id: test_id(name).into(), role: role.to_string(), session: SessionValues::of(kind, false) }
}

/// A caller of a sign-in session, with no recheck.
fn caller(name: &str, role: &str) -> RouteIdentity {
    RouteIdentity { user: of_kind(name, role, SessionKindValue::User), scopes: None, mark: None, session: None, recheck: None }
}

struct FixedCheck(RouteIdentity);

impl CallerCheck for FixedCheck {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        Ok(self.0.clone())
    }
}

/// The (op, collection) of each row of a page.
fn shape(page: &Json) -> Vec<(String, String)> {
    let rows = page["rows"].as_array().unwrap_or_else(|| panic!("a page: {page}"));
    rows.iter().map(|row| (row["op"].as_str().unwrap().to_string(), row["collection"].as_str().unwrap().to_string())).collect()
}

/// J1: the global `db` reads each row, newest first: the answer is exactly the JSON of the page of the data layer, with
/// the keys `rows` and `next`. No query is the default query.
#[test]
fn the_global_db_reads_each_row() {
    let server = server();
    let all = server.page(AuditReader::All, 200);
    assert_eq!(shape(&all).len(), 3);
    assert_eq!(all["rows"][0]["record"], json!(test_id("i2")), "the later commit first: {all}");
    assert_eq!(server.job("all"), all);
    assert_eq!(server.job("none"), all);
    let keys: std::collections::BTreeSet<String> = server.job("all").as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["next".to_string(), "rows".to_string()].into_iter().collect::<std::collections::BTreeSet<String>>());
}

/// J2: the cursor of a page reads the next page in JS: the two pages hold each row once, in order.
#[test]
fn the_next_of_a_page_reads_the_next_page() {
    let server = server();
    let all = server.page(AuditReader::All, 200);
    let pages = server.job("paged");
    assert!(pages[0]["next"].is_string(), "{pages}");
    assert_eq!(pages[1]["next"], Json::Null, "{pages}");
    let mut rows = pages[0]["rows"].as_array().unwrap().clone();
    rows.extend(pages[1]["rows"].as_array().unwrap().iter().cloned());
    assert_eq!(Json::Array(rows), all["rows"]);
}

/// J3: `db.as(user)` reads as the reader of the users row: a manager reads the `managers` collection, a superuser each
/// row, a member and a disabled manager are `forbidden`. The role that the code gives `db.as` does not count.
#[test]
fn db_as_reads_as_the_users_row() {
    let server = server();
    assert_eq!(server.job("as-admin"), server.page(AuditReader::Managers, 200));
    assert_eq!(shape(&server.job("as-admin")), [("create".to_string(), "notes/staff".to_string())]);
    assert_eq!(server.job("as-root"), server.page(AuditReader::All, 200));
    assert_eq!(server.job("as-member")["code"], "forbidden");
    assert_eq!(server.job("as-disabled")["code"], "forbidden");
}

/// J4: `ctx.db` of a route reads as its caller: a manager with a session reads the manager view, and so does an
/// impersonation session; a member is `forbidden`. An API token (by its scopes, by its kind, and as the recheck gives
/// it) and a session of the kind `server` are `forbidden`. `ctx.admin.db` reads each row; the global `db` has no place
/// in a route.
#[test]
fn a_route_reads_for_its_caller_and_refuses_an_api_token() {
    let server = server();
    let managers = server.page(AuditReader::Managers, 200);
    assert_eq!(server.get("/log", Some(caller("admin", "admin"))), managers);
    let impersonation = RouteIdentity { user: of_kind("admin", "admin", SessionKindValue::Impersonation), ..caller("admin", "admin") };
    assert_eq!(server.get("/log", Some(impersonation)), managers);
    assert_eq!(server.get("/log", Some(caller("member", "member")))["code"], "forbidden");
    let token = of_kind("root", "member", SessionKindValue::ApiToken);
    let scoped = RouteIdentity { scopes: Some(RouteScopes { read: true, write: true }), ..caller("root", "member") };
    let by_kind = RouteIdentity { user: token.clone(), ..caller("root", "member") };
    let fresh = RouteIdentity {
        recheck: Some(Recheck(Arc::new(FixedCheck(RouteIdentity { user: token, ..caller("root", "member") })))),
        ..caller("root", "member")
    };
    for identity in [scoped, by_kind, fresh] {
        let answer = server.get("/log", Some(identity.clone()));
        assert_eq!(answer["code"], "forbidden", "{identity:?}: {answer}");
        assert!(answer["message"].as_str().unwrap().contains("API token"), "{answer}");
    }
    let kind = RouteIdentity { user: of_kind("root", "member", SessionKindValue::Server), ..caller("root", "member") };
    assert_eq!(server.get("/log", Some(kind))["code"], "forbidden");
    assert_eq!(server.get("/log", Some(caller("root", "member"))), server.page(AuditReader::All, 200), "the twin: a session");
    assert_eq!(server.get("/admin-log", Some(caller("member", "member"))), server.page(AuditReader::All, 200));
    assert_eq!(server.get("/global", Some(caller("admin", "admin")))["code"], "unavailable_here");
}

/// J4b: `ctx.admin.db.as(ctx.user)` names the caller of the route: an API token caller and a caller of the kind `server`
/// are `forbidden` there too, as on `ctx.db`. The twins: a caller of a sign-in reads as its users row, and `as` of another
/// user reads as the users row of that user (a manager here), also for a token caller.
#[test]
fn admin_as_the_caller_refuses_an_api_token() {
    let server = server();
    let managers = server.page(AuditReader::Managers, 200);
    let token = RouteIdentity { scopes: Some(RouteScopes { read: true, write: true }), ..caller("admin", "admin") };
    let by_kind = RouteIdentity { user: of_kind("admin", "admin", SessionKindValue::ApiToken), ..caller("admin", "admin") };
    let server_kind = RouteIdentity { user: of_kind("admin", "admin", SessionKindValue::Server), ..caller("admin", "admin") };
    for identity in [token.clone(), by_kind, server_kind] {
        let answer = server.get("/admin-as-caller", Some(identity.clone()));
        assert_eq!(answer["code"], "forbidden", "{identity:?}: {answer}");
    }
    assert_eq!(server.get("/admin-as-caller", Some(caller("admin", "admin"))), managers, "the twin: a sign-in");
    assert_eq!(
        server.get("/admin-as-other", Some(RouteIdentity { user: of_kind("root", "member", SessionKindValue::ApiToken), ..token })),
        managers
    );
}

/// J5: a bad query: a limit out of range and an unknown field are `audit_query`, a bad cursor `audit_cursor`, and a query
/// that is not a plain object a `TypeError` of the JS half.
#[test]
fn a_bad_query_is_refused() {
    let server = server();
    assert_eq!(server.job("bad-limit")["code"], "audit_query");
    assert_eq!(server.job("bad-field")["code"], "audit_query");
    assert_eq!(server.job("bad-cursor")["code"], "audit_cursor");
    assert_eq!(server.job("bad-type")["code"], "TypeError");
}

/// J6: a transaction has no `auditLog`, and the global `db` cannot read while it is open; a request of the views `tx`
/// and `ctx` is refused, also from a hook.
#[test]
fn a_transaction_a_hook_and_the_ctx_view_do_not_read() {
    let server = server();
    assert_eq!(server.job("in-tx"), json!({ "tx": "undefined", "global": "unavailable_here" }));
    assert_eq!(server.job("raw-tx")["error"]["code"], "unavailable_here");
    assert_eq!(server.job("raw-ctx")["error"]["code"], "unavailable_here");
    let hook = server.job("hook");
    assert!(hook.as_str().unwrap().starts_with("rejected:seen:unavailable_here"), "{hook}");
}
