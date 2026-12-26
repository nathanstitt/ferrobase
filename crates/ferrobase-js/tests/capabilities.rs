//! The grants in the bundle and the check of `db.sql` (plan 4f, Task 2, a security task): a package with no grant `sql`
//! gets `capability_missing` from each way to raw SQL of server code (a job, a transaction, `ctx.admin.db` of a route and
//! `ctx.db` of a hook), the record API of the same package still works, and a data step runs `ctx.sql` with no grant.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, Grants, Options, PackageAccess, PackageGrants, PackageName, Peers, Schema, TestClock,
    Value,
};
use ferrobase_js::{
    Bundle, BundleModule, BundlePackage, EgressSettings, Pool, PoolDataSteps, PoolSettings, RouteLimits, RouteLookup, RouteRequest,
    RouteResponse, RouteResponseBody,
};
use ferrobase_migrate::{DataStep, Direction};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer};

const ITEMS_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "items": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const CORE_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "users": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

/// The start of the clock of the database: 2026-01-01T00:00:00Z in milliseconds.
const START_MS: i64 = 1_767_225_600_000;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&name("notes"), ITEMS_SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&name("crm"), ITEMS_SCHEMA).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap()).unwrap();
    schema
}

/// `notes` has no peer, `crm` requires `notes`, and `quiet` has no code at all.
fn access() -> PackageAccess {
    let none = Peers::default();
    let crm = Peers { required: [name("notes")].into(), optional: Default::default() };
    PackageAccess::new([(name("notes"), none.clone()), (name("crm"), crm), (name("quiet"), none)].into())
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 8 * CALL_MEMORY,
        // `inside.example` resolves to a closed range: no name is looked up and no request leaves.
        egress: EgressSettings {
            hosts: vec![("inside.example".to_string(), std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))],
            ..EgressSettings::default()
        },
        ..PoolSettings::default()
    }
}

/// The grants of `notes` (with `sql`) and `crm` (none, or with `sql`): the stack of the tests.
fn grants(crm_sql: bool) -> PackageGrants {
    let sql = Grants { sql: true, ..Grants::default() };
    let mut grants = PackageGrants::default();
    grants.set(name("notes"), sql.clone());
    if crm_sql {
        grants.set(name("crm"), sql);
    }
    grants
}

fn bundle(notes: &str, crm: &str, grants: PackageGrants) -> Bundle {
    let entries = [("notes", notes), ("crm", crm), ("quiet", "")];
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule { name: format!("server/{package}.js"), code: (*code).to_string(), map: None })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access: access(),
        grants,
        build_id: "capabilities".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

struct Stack {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
}

/// The server of `notes`, `crm` and `quiet` on one database.
fn stack(notes: &str, crm: &str, grants: PackageGrants) -> Stack {
    let timer = TestTimer::held();
    let pool = Pool::start_with_timer(bundle(notes, crm, grants), Arc::new(schema()), settings(), timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer,
        clock: Arc::new(TestClock::at(START_MS)),
        packages: Some(Arc::new(access())),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Stack { _dir: dir, db, pool }
}

impl Stack {
    /// The result of the job `job` of `package`, as JSON.
    async fn run(&self, package: &str, job: &str) -> serde_json::Value {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_package_for_tests(&name(package), job, "{}")).await {
            Ok(Ok(result)) => serde_json::from_str(&result).unwrap_or_else(|error| panic!("{result} is not JSON: {error}")),
            Ok(Err(error)) => panic!("the job {job} of {package} failed: {error:?}"),
            Err(_) => panic!("the job {job} of {package} did not end in {HANG_GUARD:?}"),
        }
    }

    /// The titles of the rows of `collection`, sorted.
    fn titles(&self, collection: &str) -> Vec<String> {
        let collection = CollectionName::parse(collection).unwrap();
        let mut titles: Vec<String> = self
            .db
            .find_records(&Authority::Full, &collection, None, &[], None)
            .unwrap()
            .into_iter()
            .map(|row| match row.get("title") {
                Some(Value::Text(title)) => title.clone(),
                other => panic!("a row has no title: {other:?}"),
            })
            .collect();
        titles.sort();
        titles
    }

    /// The JSON answer of the public route `path` of `package` (a GET with no caller).
    async fn route_json(&self, package: &str, path: &str) -> serde_json::Value {
        let matched = match self.pool.find_route(package, "GET", path) {
            RouteLookup::Found(found) => found,
            other => panic!("GET {path} finds no route: {other:?}"),
        };
        let request = RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: None,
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
        match tokio::time::timeout(HANG_GUARD, self.pool.route(request, limits)).await {
            Ok(RouteResponse::Head { status, body: RouteResponseBody::Bytes(bytes), .. }) => {
                assert_eq!(status, 200, "{path}");
                serde_json::from_slice(&bytes).unwrap()
            }
            Ok(RouteResponse::Error { status, code, message, .. }) => panic!("the route {path} gave {status} {code}: {message}"),
            Ok(_) => panic!("the route {path} gave no whole body"),
            Err(_) => panic!("the route {path} did not answer in {HANG_GUARD:?}"),
        }
    }
}

const PRELUDE: &str = "import { jobs, db, hooks, routes, __registerMigrationStep } from 'ferrobase:server'\n";

/// The job `raw` of CS1: the global `db.sql` and the record API. `OWN` is the package of the code.
const RAW: &str = "
jobs.define('raw', async () => {
    const out = {}
    try { out.sql = (await db.sql`SELECT count(*) AS n FROM OWN_items`)[0].n } catch (error) { out.sql = error.code; out.message = error.message }
    try { await db.create('OWN/items', { title: 'record' }); out.record = 'worked' } catch (error) { out.record = error.code }
    return out
})
";

/// The data step of `OWN`: raw SQL in a migration.
const STEP: &str = "
__registerMigrationStep('OWN/0002_step', async ({ sql }) => { await sql`UPDATE OWN_items SET title = 'stepped'` })
jobs.define('update', async () => {
    try { await db.sql`UPDATE OWN_items SET title = 'stepped'`; return 1 } catch (error) { return error.code }
})
";

/// The other ways to raw SQL (CS2): a transaction, `ctx.admin.db` of a route, and `ctx.db` of a `before` hook.
const WAYS: &str = "
jobs.define('tx', async () => {
    try { await db.transaction(async (tx) => { await tx.sql`SELECT 1` }); return 1 } catch (error) { return error.code }
})
jobs.define('make', async () => { await db.create('OWN/items', { title: 'made' }) })
routes.get('/OWN-admin-sql', async (request, ctx) => {
    let code = 1
    try { await ctx.admin.db.sql`SELECT 1` } catch (error) { code = error.code }
    return Response.json({ code })
}, { public: true })
hooks.before('OWN/items', 'create', async ({ record, db }) => {
    let title = 'worked'
    try { await db.sql`SELECT 1` } catch (error) { title = error.code }
    record.title = title
})
";

/// The text of `body` for the package `own`.
fn code_for(own: &str, body: &str) -> String {
    format!("{PRELUDE}{}", body.replace("OWN", own))
}

/// The `RAW` job and the `STEP` of both packages.
fn raw_code(own: &str) -> String {
    code_for(own, &format!("{RAW}{STEP}"))
}

/// Q2 (B2). A `before` hook of `crm/items` that sets `record.title` keeps the value in the stored row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_before_hook_sets_a_field() {
    let hooked = format!(
        "{PRELUDE}hooks.before('crm/items', 'create', async ({{ record }}) => {{ record.title = 'from-hook' }})
jobs.define('make', async () => {{ await db.create('crm/items', {{ title: 'given' }}) }})
"
    );
    let server = stack("", &hooked, grants(false));
    server.run("crm", "make").await;
    assert_eq!(server.titles("crm/items"), ["from-hook"]);
}

/// Q3 (B3). The harness of a data step runs a step of `crm` whose module calls `ctx.sql`.
#[test]
fn a_data_step_of_crm_runs() {
    let conn = items_table();
    let pool =
        Pool::start_with_timer(bundle("", &raw_code("crm"), grants(false)), Arc::new(schema()), settings(), TestTimer::held()).unwrap();
    let mut steps = PoolDataSteps { pool, limit: Duration::from_secs(3600) };
    steps.run(&conn, &name("crm"), "0002_step", Direction::Up).unwrap();
    assert_eq!(item_titles(&conn), ["stepped"]);
}

/// An in-memory database with the table `crm_items` and one row.
fn items_table() -> rusqlite::Connection {
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE crm_items (id TEXT PRIMARY KEY, title TEXT) STRICT; INSERT INTO crm_items VALUES ('r1', 'before');")
        .unwrap();
    conn
}

fn item_titles(conn: &rusqlite::Connection) -> Vec<String> {
    let mut statement = conn.prepare("SELECT title FROM crm_items ORDER BY id").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

/// CS1. `db.sql` needs the grant of the package of the request, and the record API of the package still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_sql_needs_the_grant_of_the_package_of_the_request() {
    let server = stack(&raw_code("notes"), &raw_code("crm"), grants(false));
    assert_eq!(server.run("notes", "raw").await, serde_json::json!({ "sql": 0, "record": "worked" }));
    let crm = server.run("crm", "raw").await;
    assert_eq!(crm["sql"], "capability_missing", "{crm}");
    let message = crm["message"].as_str().unwrap_or_default();
    assert!(message.contains("crm") && message.contains("sql"), "{message}");
    assert_eq!(crm["record"], "worked", "{crm}");
    assert_eq!(server.titles("crm/items"), ["record"]);
}

/// CS2. Each way to raw SQL is checked: `db.transaction`, `ctx.admin.db` of a route and `ctx.db` of a hook.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_way_to_raw_sql_is_checked() {
    let server = stack(&code_for("notes", WAYS), &code_for("crm", WAYS), grants(false));
    // The twin: `notes` has the grant.
    assert_eq!(server.run("notes", "tx").await, 1);
    assert_eq!(server.route_json("notes", "/notes-admin-sql").await, serde_json::json!({ "code": 1 }));
    server.run("notes", "make").await;
    assert_eq!(server.titles("notes/items"), ["worked"]);

    assert_eq!(server.run("crm", "tx").await, "capability_missing");
    assert_eq!(server.route_json("crm", "/crm-admin-sql").await, serde_json::json!({ "code": "capability_missing" }));
    server.run("crm", "make").await;
    assert_eq!(server.titles("crm/items"), ["capability_missing"]);
}

/// CS3. A data step runs `ctx.sql` with no grant (B3); the same SQL from a job is refused (the twin).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_data_step_runs_sql_with_no_grant() {
    let server = stack(&raw_code("notes"), &raw_code("crm"), grants(false));
    // The twin runs the same UPDATE as the step.
    assert_eq!(server.run("crm", "update").await, "capability_missing");
    let conn = items_table();
    let mut steps = PoolDataSteps { pool: server.pool.clone(), limit: Duration::from_secs(3600) };
    let (conn, result) = ferrobase_log::spawn_blocking(move || {
        let result = steps.run(&conn, &name("crm"), "0002_step", Direction::Up);
        (conn, result)
    })
    .await
    .unwrap();
    result.unwrap();
    assert_eq!(item_titles(&conn), ["stepped"]);
}

/// CS4. A swap may change the grants (ruling 9): the next call sees them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_changes_the_grants() {
    let (notes, crm) = (raw_code("notes"), raw_code("crm"));
    let server = stack(&notes, &crm, grants(false));
    assert_eq!(server.run("crm", "raw").await["sql"], "capability_missing");
    let swap = |grants: PackageGrants| {
        let pool = server.pool.clone();
        let next = bundle(&notes, &crm, grants);
        async move { ferrobase_log::spawn_blocking(move || pool.swap(next)).await.unwrap() }
    };
    swap(grants(true)).await.unwrap();
    assert!(server.run("crm", "raw").await["sql"].is_number());
    swap(grants(false)).await.unwrap();
    assert_eq!(server.run("crm", "raw").await["sql"], "capability_missing");
}

/// The job `out` and the public route of `OWN` fetch `inside.example`, whose range the egress rules close (so no request
/// leaves, and a granted fetch ends in `egress_refused`).
const FETCHER: &str = "
const causeOf = async () => {
    try { await fetch('http://inside.example/'); return 'fetched' } catch (error) { return error.cause && error.cause.code }
}
jobs.define('out', causeOf)
routes.get('/OWN-fetch', async () => Response.json({ code: await causeOf() }), { public: true })
";

/// CF1. `fetch` uses the grant of the package of the call: `notes` has `*`, `crm` none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_uses_the_grant_of_the_package_of_the_call() {
    let mut grants = PackageGrants::default();
    grants.set(name("notes"), Grants { fetch: vec!["*".to_string()], ..Grants::default() });
    let server = stack(&code_for("notes", FETCHER), &code_for("crm", FETCHER), grants);
    assert_eq!(server.run("notes", "out").await, "egress_refused");
    assert_eq!(server.run("crm", "out").await, "capability_missing");
    assert_eq!(server.route_json("crm", "/crm-fetch").await, serde_json::json!({ "code": "capability_missing" }));
    assert_eq!(server.route_json("notes", "/notes-fetch").await, serde_json::json!({ "code": "egress_refused" }));
}

/// CS5. `Bundle::single` gives its package the app grant, and `Bundle::empty` gives none.
#[test]
fn a_single_bundle_has_the_app_grant() {
    let single = Bundle::single(name("notes"), "", None, "b");
    assert!(single.grants.allows_sql(&name("notes")));
    assert!(single.grants.of(&name("notes")).is_some_and(|grants| {
        ferrobase_data::grants::UrlHost::parse("api.example.test").is_some_and(|host| grants.allows_host(&host))
    }));
    assert_eq!(Bundle::empty().grants, PackageGrants::default());
}

/// CS6 (ruling 35). The bundle of a stored step has no grant, and its `ctx.sql` still runs (the twin). Plan G85: it has
/// the build identity of the pool's bundle, so its `build` is the one of the server that runs it.
#[test]
fn a_stored_step_bundle_has_no_grant() {
    let mut running = bundle("", "", grants(true));
    running.build.app.commit = Some("4444444444444444444444444444444444444444".to_string());
    let pool = Pool::start_with_timer(running.clone(), Arc::new(schema()), settings(), TestTimer::held()).unwrap();
    let module = "import { __registerMigrationStep } from 'ferrobase:server/crm'
__registerMigrationStep('crm/0002_step', async () => {}, async ({ sql }) => { await sql`UPDATE crm_items SET title = 'down'` })
";
    let stored = pool.stored_step_bundle_for_tests(&name("crm"), module);
    assert_eq!(stored.grants, PackageGrants::default());
    assert_eq!(stored.build, running.build);
    let conn = items_table();
    pool.run_stored_step(&conn, &name("crm"), "crm/0002_step", module, Duration::from_secs(3600)).unwrap();
    assert_eq!(item_titles(&conn), ["down"]);
}
