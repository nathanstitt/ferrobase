//! The primitives of server code by package (plan 4a-2, Task 4, a security task): KV, jobs, cron, tokens, codes and log
//! lines belong to the package of the call, and the record API reaches only the collections of the package itself, its
//! peers and core.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only. The database has
//! a `TestClock` that only the test moves, and the pool a held timer.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, Options, PackageAccess, PackageGrants, PackageName, Peers, Schema, TestClock, Value,
};
use ferrobase_js::{
    Bundle, BundleModule, BundlePackage, Cron, JobSettings, Jobs, PackageSecretError, PackageSecrets, Pool, PoolDataSteps, PoolSettings,
    RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody, TokenKey,
};
use ferrobase_migrate::{DataStep, Direction};
use ferrobase_testlog::Capturing;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use support::{CALL_MEMORY, HANG_GUARD, TestTimer};
use zeroize::Zeroizing;

const NOTES_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "items": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The start of the clock of the database: 2026-01-01T00:00:00Z in milliseconds.
const START_MS: i64 = 1_767_225_600_000;
const HOUR: u64 = 3_600;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

const CORE_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "users": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&name("notes"), NOTES_SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&name("crm"), NOTES_SCHEMA).unwrap()).unwrap();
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
        ..PoolSettings::default()
    }
}

const PRELUDE: &str = "import { jobs, cron, db, kv, tokens, codes, log, routes } from 'ferrobase:server'\n";

/// The code of a package: a job `kv`, a job `same` that writes a row of its own collection, a schedule `nightly` that
/// runs `same`, jobs that sign and check a token and that issue and redeem a code, and a job that logs.
fn code_of(package: &str) -> String {
    format!(
        "{PRELUDE}
jobs.define('kv', async () => {{
    await kv.set('shared', '{package}')
    return await kv.get('shared')
}})
jobs.define('same', async () => {{ await db.create('{package}/items', {{ title: '{package}-ran' }}) }})
jobs.define('enqueue', async () => {{ await jobs.enqueue('same', {{}}) }})
jobs.define('enqueue-foreign', async () => {{
    try {{ await jobs.enqueue('only-notes', {{}}) }} catch (error) {{ return error.code }}
    return 'enqueued'
}})
cron.schedule('nightly', '0 3 * * *', 'same')
jobs.define('sign', async () => tokens.sign({{ purpose: 'login', subject: '{package}', ttl: 60000 }}))
jobs.define('verify', async ({{ payload }}) => {{
    try {{ return {{ ok: (await tokens.verify(payload, {{ purpose: 'login' }})).subject }} }} catch (error) {{ return {{ code: error.code }} }}
}})
jobs.define('issue', async () => codes.issue({{ purpose: 'reset', subject: '{package}', ttl: 60000, digits: 6 }}))
jobs.define('redeem', async ({{ payload }}) => {{
    try {{ return {{ ok: await codes.redeem(payload) }} }} catch (error) {{ return {{ code: error.code }} }}
}})
jobs.define('log', async () => {{
    log.info('who', 'line-of-{package}')
    console.log('console-of-{package}')
}})
jobs.define('kvset', async () => {{ await kv.set('private', '{package}') }})
jobs.define('kvget', async () => ({{ value: await kv.get('private'), list: await kv.list({{}}) }}))
routes.get('/{package}-log', async () => {{
    log.info('who', 'route-line-of-{package}')
    console.log('route-console-of-{package}')
    return Response.json({{ ok: true }})
}}, {{ public: true }})
"
    )
}

const NOTES_ONLY: &str = "jobs.define('only-notes', async () => {})\n";

/// A job that tries each address of the record API and gives the code of each answer.
fn reach_of(own: &str, other: &str) -> String {
    format!(
        "jobs.define('reach', async () => {{
    const out = {{}}
    const attempts = {{
        own: () => db.create('{own}/items', {{ title: 'own' }}),
        read: () => db.find('{other}/items', {{}}),
        write: () => db.create('{other}/items', {{ title: 'other' }}),
        update: () => db.update('{other}/items', 'aaaaaaaaaaaaaaa', {{ title: 'other' }}),
        users: () => db.find('users', {{}}),
        ghost: () => db.find('ghost/items', {{}}),
    }}
    for (const [key, call] of Object.entries(attempts)) {{
        try {{ await call(); out[key] = 'worked' }} catch (error) {{ out[key] = error.code }}
    }}
    return out
}})
jobs.define('sqlreach', async () => {{
    try {{ await db.sql`SELECT id FROM {other}_items` }} catch (error) {{ return error.code }}
    return 'worked'
}})
routes.get('/{own}-admin', async (request, ctx) => {{
    const out = {{}}
    const attempts = {{
        own: () => ctx.admin.db.find('{own}/items', {{}}),
        read: () => ctx.admin.db.find('{other}/items', {{}}),
        write: () => ctx.admin.db.create('{other}/items', {{ title: 'admin' }}),
        users: () => ctx.admin.db.find('users', {{}}),
    }}
    for (const [key, call] of Object.entries(attempts)) {{
        try {{ await call(); out[key] = 'worked' }} catch (error) {{ out[key] = error.code }}
    }}
    return Response.json(out)
}}, {{ public: true }})
"
    )
}

fn bundle_of(entries: &[(&str, String)]) -> Bundle {
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule { name: format!("server/{package}.js"), code: code.clone(), map: None })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access: access(),
        grants: Default::default(),
        build_id: "primitives".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

/// A key of fixed bytes: HMAC-SHA-256, with the parts each prefixed by its length.
struct FixedKey;

fn mac_of(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
    for part in parts {
        mac.update(&u64::try_from(part.len()).unwrap().to_be_bytes());
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

impl TokenKey for FixedKey {
    fn token_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok(mac_of(b"test token key", parts))
    }

    fn code_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok(mac_of(b"test code key", parts))
    }
}

struct Stack {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    clock: TestClock,
    logs: Capturing,
}

/// The secret of each package.
struct Secrets;

impl PackageSecrets for Secrets {
    fn get(&self, package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(Some(Zeroizing::new(format!("secret-of-{}", package.as_str()))))
    }
}

/// The server of `notes`, `crm` and `quiet` on one database. The capture of the log starts before the pool.
fn stack(notes: &str, crm: &str) -> Stack {
    // `sqlreach` of both packages proves the peer check, so each has the grant `sql`.
    stack_granted(notes, crm, PackageGrants::app_code([name("notes"), name("crm")]))
}

/// `stack` with the grants `grants`.
fn stack_granted(notes: &str, crm: &str, grants: PackageGrants) -> Stack {
    let logs = Capturing::start();
    let timer = TestTimer::held();
    let mut bundle = bundle_of(&[("notes", notes.to_string()), ("crm", crm.to_string()), ("quiet", String::new())]);
    bundle.grants = grants;
    let pool = Pool::start_with_timer(bundle, Arc::new(schema()), settings(), timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer,
        clock: Arc::new(clock.clone()),
        packages: Some(Arc::new(access())),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    pool.attach_token_key(Arc::new(FixedKey));
    pool.attach_package_secrets(Arc::new(Secrets));
    let jobs = Jobs::start(pool.clone(), db.clone(), JobSettings::for_pool(&settings())).unwrap();
    Stack { _dir: dir, db, pool, jobs, clock, logs }
}

impl Stack {
    /// The result of the job `job` of `package`, as JSON.
    async fn run(&self, package: &str, job: &str, payload: &str) -> serde_json::Value {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_package_for_tests(&name(package), job, payload)).await {
            Ok(Ok(result)) => serde_json::from_str(&result).unwrap_or_else(|error| panic!("{result} is not JSON: {error}")),
            Ok(Err(error)) => panic!("the job {job} of {package} failed: {error:?}"),
            Err(_) => panic!("the job {job} of {package} did not end in {HANG_GUARD:?}"),
        }
    }

    async fn idle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the job runner did not become idle in {HANG_GUARD:?}");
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

    /// The rows of a query of one text column pair of a server table.
    fn pairs(&self, sql: &'static str) -> Vec<(String, String)> {
        self.db
            .read_for_tests(move |conn| {
                let mut statement = conn.prepare(sql)?;
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
            })
            .unwrap()
    }
}

fn pair(package: &str, text: &str) -> (String, String) {
    (package.to_string(), text.to_string())
}

/// K1. Two packages write the key `shared`: each reads its own value, and the rows are of two packages.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_by_package() {
    let server = stack(&code_of("notes"), &code_of("crm"));
    assert_eq!(server.run("notes", "kv", "{}").await, "notes");
    assert_eq!(server.run("crm", "kv", "{}").await, "crm");
    assert_eq!(server.run("notes", "kv", "{}").await, "notes", "the second write of crm did not replace the row of notes");
    assert_eq!(
        server.pairs("SELECT package, value FROM _kv WHERE key = 'shared' ORDER BY package"),
        [pair("crm", "\"crm\""), pair("notes", "\"notes\"")]
    );
    // A key that only `notes` set is no value of `crm`, and `crm` does not list it.
    server.run("notes", "kvset", "{}").await;
    assert_eq!(server.run("crm", "kvget", "{}").await, serde_json::json!({ "value": null, "list": [{ "key": "shared", "value": "crm" }] }));
    assert_eq!(
        server.run("notes", "kvget", "{}").await,
        serde_json::json!({ "value": "notes", "list": [{ "key": "private", "value": "notes" }, { "key": "shared", "value": "notes" }] })
    );
}

/// K2. A job belongs to the package that enqueued it: two packages with a job of one name run each their own, a row of a
/// package for a name that only another package defines fails with `unknown_job`, and `jobs.enqueue` of such a name is
/// refused in the package.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jobs_by_package() {
    let server = stack(&format!("{}{NOTES_ONLY}", code_of("notes")), &code_of("crm"));
    server.run("notes", "enqueue", "{}").await;
    server.run("crm", "enqueue", "{}").await;
    assert_eq!(server.run("crm", "enqueue-foreign", "{}").await, "unknown_job");
    // The raw insert comes after the runner has run both jobs and has nothing to claim: only the wake of the insert
    // can make it claim the row (the order that hung before the closure woke the runner).
    if tokio::time::timeout(HANG_GUARD, server.jobs.ended_for_tests(2)).await.is_err() {
        panic!("the two jobs did not end in {HANG_GUARD:?}");
    }
    server.idle().await;
    server
        .db
        .with_writer(|conn| {
            conn.execute(
                "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
                 VALUES (?1, 'job', 'crm', 'only-notes', '{}', NULL, 'waiting', 0, 0, NULL, 0, 0)",
                [ferrobase_data::test_id("foreign")],
            )
        })
        .unwrap()
        .unwrap();
    server.idle().await;
    assert_eq!(server.titles("notes/items"), ["notes-ran"]);
    assert_eq!(server.titles("crm/items"), ["crm-ran"]);
    assert_eq!(
        server.pairs("SELECT package || '/' || name, state || ':' || ifnull(error, '') FROM _jobs ORDER BY id"),
        [pair("crm/only-notes", "failed:unknown_job")]
    );
}

/// K3. A token and a code of a package are invalid in another package, and a code row is of its package.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokens_and_codes_by_package() {
    let server = stack(&code_of("notes"), &code_of("crm"));
    let token = server.run("notes", "sign", "{}").await;
    let token = token.as_str().unwrap_or_else(|| panic!("a token is text: {token}")).to_string();
    let payload = serde_json::Value::String(token.clone()).to_string();
    assert_eq!(server.run("notes", "verify", &payload).await, serde_json::json!({ "ok": "notes" }));
    assert_eq!(server.run("crm", "verify", &payload).await, serde_json::json!({ "code": "invalid_token" }));

    let issued = server.run("notes", "issue", "{}").await;
    assert_eq!(server.pairs("SELECT package, subject FROM _route_codes"), [pair("notes", "notes")]);
    let redeem = serde_json::json!({ "id": issued["id"], "code": issued["code"], "purpose": "reset" }).to_string();
    assert_eq!(server.run("crm", "redeem", &redeem).await, serde_json::json!({ "code": "invalid_code" }));
    assert_eq!(server.run("notes", "redeem", &redeem).await, serde_json::json!({ "ok": "notes" }));
}

/// K4. A schedule of a package fires its own job, an installed package with no schedule loses its old rows, and the
/// lines of the log (`log` and `console`, and the span of the call) name the package of the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_and_log_by_package() {
    let server = stack(&code_of("notes"), &code_of("crm"));
    server
        .db
        .with_writer(|conn| {
            conn.execute(
                "INSERT INTO _cron (package, name, spec, job, payload, next_at, updated_at) \
                 VALUES ('quiet', 'old', '* * * * *', 'x', 'null', 0, 0)",
                [],
            )
        })
        .unwrap()
        .unwrap();
    let cron = Cron::start(server.pool.clone(), server.db.clone()).unwrap();
    if tokio::time::timeout(HANG_GUARD, cron.idle()).await.is_err() {
        panic!("the scheduler did not become idle in {HANG_GUARD:?}");
    }
    assert_eq!(
        server.pairs("SELECT package, name FROM _cron ORDER BY package, name"),
        [pair("crm", "nightly"), pair("notes", "nightly")],
        "a row of each package that has a schedule, and none of the package that has none"
    );
    server.clock.advance(Duration::from_secs(3 * HOUR));
    if tokio::time::timeout(HANG_GUARD, cron.idle()).await.is_err() {
        panic!("the scheduler did not become idle in {HANG_GUARD:?}");
    }
    server.idle().await;
    assert_eq!(server.titles("notes/items"), ["notes-ran"]);
    assert_eq!(server.titles("crm/items"), ["crm-ran"]);

    server.run("notes", "log", "{}").await;
    server.run("crm", "log", "{}").await;
    let logs = server.logs.captured();
    for package in ["notes", "crm"] {
        let lines: Vec<_> = logs
            .events
            .iter()
            .filter(|event| event.target == "ferrobase::server_code" && event.message.contains(&format!("-of-{package}")))
            .collect();
        assert_eq!(lines.len(), 2, "a line of log and a line of console for {package}: {:?}", logs.events);
        assert!(lines.iter().all(|event| event.field("package") == Some(package)), "{package}: {lines:?}");
    }
    let spans = logs.spans_named("ferrobase.job");
    for package in ["notes", "crm"] {
        let own = spans.iter().filter(|span| span.fields.get("package").is_some_and(|of| of == package)).count();
        assert_eq!(own, 1, "the span of the scheduled run of {package} names it: {spans:?}");
    }

    // A route logs in the package of its registration.
    for package in ["notes", "crm"] {
        server.route_json(package, &format!("/{package}-log")).await;
    }
    let logs = server.logs.captured();
    for package in ["notes", "crm"] {
        let lines: Vec<_> =
            logs.events
                .iter()
                .filter(|event| event.target == "ferrobase::server_code" && event.message.contains(&format!("route-line-of-{package}")))
                .chain(logs.events.iter().filter(|event| {
                    event.target == "ferrobase::server_code" && event.message.contains(&format!("route-console-of-{package}"))
                }))
                .collect();
        assert_eq!(lines.len(), 2, "a line of log and a line of console of the route of {package}: {:?}", logs.events);
        assert!(lines.iter().all(|event| event.field("package") == Some(package)), "{package}: {lines:?}");
        let routes = logs.spans_named("ferrobase.route");
        let own = routes.iter().filter(|span| span.fields.get("package").is_some_and(|of| of == package)).count();
        assert_eq!(own, 1, "the span of the route of {package}: {routes:?}");
    }
}

/// A1. The record API reaches the collections of the package itself, of its peers and of core: `notes` has no peer, so
/// `crm/items` is refused for it, and `crm` requires `notes`, so `notes/items` works for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_record_api_reaches_only_peers() {
    let server = stack(&format!("{PRELUDE}{}", reach_of("notes", "crm")), &format!("{PRELUDE}{}", reach_of("crm", "notes")));
    let refused = serde_json::json!({
        "own": "worked", "read": "collection_not_a_peer", "write": "collection_not_a_peer", "update": "collection_not_a_peer",
        "users": "worked", "ghost": "unknown_collection"
    });
    assert_eq!(server.run("notes", "reach", "{}").await, refused);
    let peer = server.run("crm", "reach", "{}").await;
    assert_eq!((peer["own"].as_str(), peer["read"].as_str(), peer["write"].as_str()), (Some("worked"), Some("worked"), Some("worked")));
    assert_eq!((peer["users"].as_str(), peer["ghost"].as_str()), (Some("worked"), Some("unknown_collection")));
    assert_eq!(server.titles("crm/items"), ["own"], "the refused writes of notes left no row");
    assert_eq!(server.titles("notes/items"), ["other", "own"], "notes wrote its own row, and its peer wrote one");

    // `ctx.admin.db` of a route has full authority over the rows, and the same reach.
    let notes = server.route_json("notes", "/notes-admin").await;
    assert_eq!(
        notes,
        serde_json::json!({ "own": "worked", "read": "collection_not_a_peer", "write": "collection_not_a_peer", "users": "worked" })
    );
    let crm = server.route_json("crm", "/crm-admin").await;
    assert_eq!(crm, serde_json::json!({ "own": "worked", "read": "worked", "write": "worked", "users": "worked" }));
    assert_eq!(server.titles("crm/items"), ["own"]);
}

/// A5. The `sql` of server code carries the package of the call: `notes` has no peer and `crm` requires it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sql_of_server_code_carries_its_package() {
    let server = stack(&format!("{PRELUDE}{}", reach_of("notes", "crm")), &format!("{PRELUDE}{}", reach_of("crm", "notes")));
    assert_eq!(server.run("notes", "sqlreach", "{}").await, "sql_not_a_peer");
    assert_eq!(server.run("crm", "sqlreach", "{}").await, "worked");
}

/// A6. The data step of a package carries its package too.
#[test]
fn the_sql_of_a_data_step_carries_its_package() {
    let notes = "import { __registerMigrationStep } from 'ferrobase:server'
__registerMigrationStep('notes/0002_a', async ({ sql }) => { await sql`SELECT id FROM crm_items` })
__registerMigrationStep('notes/0003_b', async ({ sql }) => { await sql`SELECT id FROM notes_items` })
";
    let bundle = bundle_of(&[("notes", notes.to_string()), ("crm", String::new()), ("quiet", String::new())]);
    let pool = Pool::start_with_timer(bundle, Arc::new(schema()), settings(), TestTimer::held()).unwrap();
    let mut steps = PoolDataSteps { pool, limit: Duration::from_secs(3600) };
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE notes_items (id TEXT PRIMARY KEY) STRICT; CREATE TABLE crm_items (id TEXT PRIMARY KEY) STRICT;")
        .unwrap();
    let error = steps.run(&conn, &name("notes"), "0002_a", Direction::Up).unwrap_err();
    assert!(error.contains("not a peer"), "{error}");
    steps.run(&conn, &name("notes"), "0003_b", Direction::Up).unwrap();
}

/// J1. Rust checks the pair (package, job) at the enqueue: a request that skips the check of the JS half is refused with
/// `unknown_job` and writes no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_refuses_the_enqueue_of_a_job_the_package_does_not_define() {
    let notes = format!(
        "{PRELUDE}jobs.define('only-notes', async () => {{}})
jobs.define('raw', async ({{ payload }}) => {{
    const text = JSON.stringify({{ op: 'enqueue', name: 'jobs.enqueue', view: 'ctx', as: null, job: payload.job, payload: '{{}}', delay: 0, key: null }})
    return JSON.parse(await __test.request(text))
}})
"
    );
    let crm = notes.replace("jobs.define('only-notes', async () => {})\n", "");
    let server = stack(&notes, &crm);
    let answer = server.run("crm", "raw", r#"{"job":"only-notes"}"#).await;
    assert!(answer.to_string().contains("unknown_job"), "{answer}");
    assert_eq!(server.pairs("SELECT package, name FROM _jobs"), Vec::<(String, String)>::new());
    let answer = server.run("notes", "raw", r#"{"job":"only-notes"}"#).await;
    assert!(!answer.to_string().contains("unknown_job"), "{answer}");
}

/// `notes` enqueues the job `work` of `crm` from a route, in `db.transaction` and in a `before` hook. Both packages
/// define `work`.
const CROSS_SENDER: &str = "import { jobs, db, hooks, routes } from 'ferrobase:server'
jobs.define('work', async ({ payload }) => { await db.create('notes/items', { title: 'notes-work-' + payload.n }) })
routes.get('/notes-send', async () => Response.json(await jobs.enqueue('work', { n: 1 }, { package: 'crm' })), { public: true })
routes.get('/notes-send-later', async () => {
    const options = { delay: 60000, key: 'once' }
    return Response.json([
        await jobs.enqueue('work', { n: 0 }, { ...options, package: 'crm' }),
        await jobs.enqueue('work', { n: 0 }, { ...options, package: 'crm' }),
        await jobs.enqueue('work', { n: 0 }, options),
    ])
}, { public: true })
jobs.define('send-in-tx', async () => await db.transaction(async () => await jobs.enqueue('work', { n: 2 }, { package: 'crm' })))
jobs.define('send-from-hook', async () => { await db.create('notes/items', { title: 'hooked' }) })
jobs.define('send-own', async () => await jobs.enqueue('work', { n: 9 }, { package: 'notes' }))
hooks.before('notes/items', 'create', async ({ record }) => {
    if (record.title === 'hooked') await jobs.enqueue('work', { n: 3 }, { package: 'crm' })
})
";

const CROSS_TARGET: &str = "import { jobs, db } from 'ferrobase:server'
jobs.define('work', async ({ payload }) => { await db.create('crm/items', { title: 'crm-work-' + payload.n }) })
";

/// J2. `package` enqueues the job of another package: the row and the run are of that package, from each path, and the
/// key is one of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_package_enqueues_a_job_of_another_package() {
    let server = stack(CROSS_SENDER, CROSS_TARGET);
    server.route_json("notes", "/notes-send").await;
    server.run("notes", "send-in-tx", "{}").await;
    server.run("notes", "send-from-hook", "{}").await;
    server.idle().await;
    assert_eq!(server.titles("crm/items"), ["crm-work-1", "crm-work-2", "crm-work-3"]);
    assert_eq!(server.titles("notes/items"), ["hooked"]);

    let ids = server.route_json("notes", "/notes-send-later").await;
    assert_eq!(ids[0], ids[1], "one waiting job for the target, the name and the key");
    assert_ne!(ids[0], ids[2], "the job of notes has a key of its own");
    assert_eq!(server.pairs("SELECT package, name FROM _jobs ORDER BY package"), [pair("crm", "work"), pair("notes", "work")]);
}

/// J3. The run of a job of another package has the grants and the secrets of its owner, not of the sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_job_of_another_package_runs_with_its_owner_capabilities() {
    let crm = "import { jobs, db, secrets } from 'ferrobase:server'
jobs.define('work', async () => {
    await db.sql`SELECT 1`
    await db.create('crm/items', { title: await secrets.get('key') })
})
";
    let probe = "import { secrets } from 'ferrobase:server'
jobs.define('probe', async () => {
    let sql = 'worked'
    try { await db.sql`SELECT 1` } catch (error) { sql = error.code }
    return [sql, await secrets.get('key')]
})
";
    let server = stack_granted(&format!("{CROSS_SENDER}{probe}"), crm, PackageGrants::app_code([name("crm")]));
    assert_eq!(server.run("notes", "probe", "{}").await, serde_json::json!(["capability_missing", "secret-of-notes"]));
    server.route_json("notes", "/notes-send").await;
    server.idle().await;
    assert_eq!(server.titles("crm/items"), ["secret-of-crm"]);
    assert_eq!(server.pairs("SELECT package, name FROM _jobs"), Vec::<(String, String)>::new());
}

/// J4. A package that is not installed, a package with no code and a name that the target does not define are
/// `unknown_job` from each path, and write no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_package_or_job_is_unknown_job() {
    let notes = "import { jobs, db, hooks } from 'ferrobase:server'
jobs.define('work', async () => {})
jobs.define('only-notes', async () => {})
async function attempts() {
    const out = []
    for (const [job, target] of [['work', 'nope'], ['work', 'quiet'], ['only-notes', 'crm']]) {
        try { await jobs.enqueue(job, {}, { package: target }); out.push('enqueued') } catch (error) { out.push(error.code + ' ' + error.message) }
    }
    return out
}
jobs.define('outside', attempts)
jobs.define('in-tx', async () => await db.transaction(attempts))
jobs.define('from-hook', async () => (await db.create('notes/items', { title: 'hooked' })).title)
hooks.before('notes/items', 'create', async ({ record }) => { record.title = JSON.stringify(await attempts()) })
jobs.define('bad', async () => {
    const out = []
    for (const target of ['Not A Name', '', 'CRM', '@x/crm', '../crm', 'app', 5]) {
        try { await jobs.enqueue('work', {}, { package: target }); out.push('enqueued') } catch (error) { out.push(error.code ?? error.name) }
    }
    return out
})
";
    let server = stack(notes, CROSS_TARGET);
    let expected = serde_json::json!([
        "unknown_job jobs.enqueue: the package nope defines no job named work",
        "unknown_job jobs.enqueue: the package quiet defines no job named work",
        "unknown_job jobs.enqueue: the package crm defines no job named only-notes",
    ]);
    let mut refused = vec!["invalid_request"; 6];
    refused.push("TypeError");
    assert_eq!(server.run("notes", "bad", "{}").await, serde_json::json!(refused));
    assert_eq!(server.run("notes", "outside", "{}").await, expected);
    assert_eq!(server.run("notes", "in-tx", "{}").await, expected);
    let title = server.run("notes", "from-hook", "{}").await;
    let from_hook: serde_json::Value = serde_json::from_str(title.as_str().unwrap()).unwrap();
    assert_eq!(from_hook, expected);
    assert_eq!(server.pairs("SELECT package, name FROM _jobs"), Vec::<(String, String)>::new());
}

/// J4b. A `beforeCommit` hook gets the same `unknown_job`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_job_is_refused_in_a_before_commit_hook() {
    let notes = "import { jobs, db, kv, hooks } from 'ferrobase:server'
hooks.beforeCommit('notes/items', async () => {
    let code = 'enqueued'
    try { await jobs.enqueue('only-notes', {}, { package: 'crm' }) } catch (error) { code = error.code }
    await kv.set('out', code)
})
jobs.define('from-before-commit', async () => {
    await db.create('notes/items', { title: 'x' })
    return await kv.get('out')
})
";
    let server = stack(notes, CROSS_TARGET);
    assert_eq!(server.run("notes", "from-before-commit", "{}").await, "unknown_job");
    assert_eq!(server.pairs("SELECT package, name FROM _jobs"), Vec::<(String, String)>::new());
}

/// J4c. In a guard the refusal of the guard comes before the check of the job.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_refuses_an_enqueue_before_the_job_check() {
    let notes = "import { jobs, db, hooks, reject } from 'ferrobase:server'
hooks.guard('notes/items', 'create', async () => {
    let code = 'enqueued'
    try { await jobs.enqueue('work', {}, { package: 'nope' }) } catch (error) { code = error.code }
    throw reject('seen', code)
})
jobs.define('through-guard', async () => {
    const user = { id: '01JKKEYSTEST00000000000000', role: 'member' }
    try { await db.as(user).create('notes/items', { title: 'g' }) } catch (error) { return error.message }
    return 'created'
})
";
    let server = stack(notes, CROSS_TARGET);
    assert_eq!(server.run("notes", "through-guard", "{}").await, "unavailable_here");
}

/// J4d. The key of an enqueue for another package is one of the sender: it cannot take the key of the owner, and two
/// enqueues of one sender with one key are one job.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cross_package_key_is_of_its_sender() {
    let notes = "import { jobs, db } from 'ferrobase:server'
jobs.define('send', async () => {
    const options = { delay: 60000, key: 'k'.repeat(255), package: 'crm' }
    const first = await jobs.enqueue('work', {}, options)
    const second = await jobs.enqueue('work', {}, options)
    const third = await db.transaction(async () => await jobs.enqueue('work', {}, options))
    return [first, second, third]
})
";
    let crm = "import { jobs } from 'ferrobase:server'
jobs.define('work', async () => {})
jobs.define('send-own', async () => await jobs.enqueue('work', {}, { delay: 60000, key: 'k'.repeat(255) }))
";
    let server = stack(notes, crm);
    let cross = server.run("notes", "send", "{}").await;
    assert_eq!((&cross[1], &cross[2]), (&cross[0], &cross[0]), "one waiting job for one sender and one key");
    let own = server.run("crm", "send-own", "{}").await;
    assert_ne!(own, cross[0], "the sender cannot take the key of the owner");
    let key = "k".repeat(255);
    assert_eq!(server.pairs("SELECT package, key FROM _jobs ORDER BY key"), [pair("crm", &key), pair("crm", &format!("notes\0{key}"))]);
}

/// J4e. A key has no NUL, which separates the sender from the key of a cross enqueue: the JS half and Rust both refuse
/// it, so the owner cannot make the stored key of a sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_with_nul_is_refused() {
    let notes = "import { jobs } from 'ferrobase:server'
jobs.define('work', async () => {})
jobs.define('nul', async () => {
    const out = []
    for (const target of [undefined, 'crm']) {
        try { await jobs.enqueue('work', {}, { package: target, key: 'notes\\0k' }); out.push('enqueued') } catch (error) { out.push(error.name) }
        const text = JSON.stringify({ op: 'enqueue', name: 'jobs.enqueue', view: 'ctx', as: null, job: 'work', payload: '{}', delay: 0, key: 'notes\\0k', package: target })
        out.push(JSON.parse(await __test.request(text)).error?.code ?? 'enqueued')
    }
    return out
})
";
    let server = stack(notes, CROSS_TARGET);
    assert_eq!(server.run("notes", "nul", "{}").await, serde_json::json!(["TypeError", "invalid_request", "TypeError", "invalid_request"]));
    assert_eq!(server.pairs("SELECT package, name FROM _jobs"), Vec::<(String, String)>::new());
}

/// J5. Each enqueue for another package writes one `job_enqueued_cross` line; an enqueue for the own package writes none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cross_package_enqueue_is_logged() {
    let server = stack(CROSS_SENDER, CROSS_TARGET);
    server.run("notes", "send-own", "{}").await;
    assert_eq!(server.logs.named("job_enqueued_cross").len(), 0);
    let id = server.route_json("notes", "/notes-send").await;
    let lines = server.logs.named("job_enqueued_cross");
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line.level, tracing::Level::INFO);
    assert_eq!(
        (line.field("package"), line.field("target"), line.field("job"), line.field("job_id"), line.field("request_id")),
        (Some("notes"), Some("crm"), Some("work"), id.as_str(), Some("request-1"))
    );
    server.run("notes", "send-in-tx", "{}").await;
    server.run("notes", "send-from-hook", "{}").await;
    let lines = server.logs.named("job_enqueued_cross");
    assert_eq!(lines.len(), 3, "the transaction and the hook write a line each: {lines:?}");
    for line in &lines {
        assert_eq!((line.field("package"), line.field("target")), (Some("notes"), Some("crm")), "{line:?}");
        assert!(line.field("request_id").is_some_and(|id| !id.is_empty()), "{line:?}");
    }
}

/// P1. A reload that changes the peers of the packages is refused, so the record layer of the writer and the pool keep one
/// set of peers.
#[test]
fn a_swap_that_changes_the_peers_is_refused() {
    let pool = Pool::start_with_timer(
        bundle_of(&[("notes", String::new()), ("crm", String::new()), ("quiet", String::new())]),
        Arc::new(schema()),
        settings(),
        TestTimer::held(),
    )
    .unwrap();
    let mut changed = bundle_of(&[("notes", String::new()), ("crm", String::new()), ("quiet", String::new())]);
    changed.access =
        PackageAccess::new([(name("notes"), Peers::default()), (name("crm"), Peers::default()), (name("quiet"), Peers::default())].into());
    let error = pool.swap(changed).unwrap_err();
    assert!(matches!(error, ferrobase_js::PoolError::PeersChanged), "{error}");
    assert_eq!(error.code(), "peers_changed");
    assert_eq!(*pool.access(), access(), "the pool keeps its set");
    pool.swap(bundle_of(&[("notes", String::new()), ("crm", String::new()), ("quiet", String::new())])).unwrap();
}
