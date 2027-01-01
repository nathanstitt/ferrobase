//! `config.get` and `secrets.get` of `ferrobase:server` (plan 4b, Task 6, a security task): each package reads its own
//! settings and secrets, a key of another package is refused, no secret is in a log line, and a web global cannot ask.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageAccess, PackageName, Peers, Schema, TestClock};
use ferrobase_js::{
    Bundle, BundleModule, BundlePackage, PackageConfig, PackageSecretError, PackageSecrets, Pool, PoolSettings, RouteLimits, RouteLookup,
    RouteRequest, RouteResponse, RouteResponseBody,
};
use ferrobase_testlog::Capturing;
use serde_json::{Value, json};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer};
use zeroize::Zeroizing;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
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

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&name("notes"), SCHEMA).unwrap();
    schema.merge(Schema::from_compiled(&name("crm"), SCHEMA).unwrap()).unwrap();
    schema
}

fn access() -> PackageAccess {
    PackageAccess::new([(name("notes"), Peers::default()), (name("crm"), Peers::default())].into())
}

/// `notes: {color: "blue", size: none}` and `crm: {limit: 5}`.
fn config() -> Arc<PackageConfig> {
    let notes = BTreeMap::from([("color".to_string(), Some(json!("blue"))), ("size".to_string(), None)]);
    let crm = BTreeMap::from([("limit".to_string(), Some(json!(5)))]);
    Arc::new(PackageConfig::new(BTreeMap::from([(name("notes"), notes), (name("crm"), crm)])))
}

/// A secret value that needs each kind of JSON escape: a quote, a backslash, a newline, a control byte, and non-ASCII text.
const TRICKY: &str = "a\"b\\c\nd\u{1}e\u{7f}\u{e9}\u{1F600}</script>";

/// `(notes, key) -> n-secret` and `(crm, key) -> c-secret`; only `key` is declared for each.
struct Secrets;

impl PackageSecrets for Secrets {
    fn get(&self, package: &PackageName, key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        if key == "tricky" {
            return Ok(Some(Zeroizing::new(TRICKY.to_string())));
        }
        if key != "key" {
            return Err(PackageSecretError::Unknown { package: package.as_str().to_string(), key: key.to_string() });
        }
        let value = if package.as_str() == "notes" { "n-secret" } else { "c-secret" };
        Ok(Some(Zeroizing::new(value.to_string())))
    }
}

fn bundle_of(entries: &[(&str, &str)]) -> Bundle {
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule { name: format!("server/{package}.js"), code: code.to_string(), map: None })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access: access(),
        grants: Default::default(),
        build_id: "package-config".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

const PRELUDE: &str = "import { jobs, routes, log, config, secrets, db } from 'ferrobase:server'\n";

const NOTES: &str = "
routes.get('/pair', async () => Response.json([config.get('color'), config.get('size')]), { public: true })
routes.get('/size-type', async () => Response.json({ type: typeof config.get('size') }), { public: true })
routes.get('/secret', async () => Response.json(await secrets.get('key')), { public: true })
routes.get('/tricky', async () => Response.json(await secrets.get('tricky')), { public: true })
jobs.define('read-in-tx', async () => await db.transaction(async () => await secrets.get('key')))
routes.get('/other-secret', async () => {
    try { await secrets.get('other') } catch (error) { return Response.json({ code: error.code }) }
    return Response.json({ code: 'none' })
}, { public: true })
routes.get('/log-length', async () => {
    log.info('x', 'read', { len: (await secrets.get('key')).length })
    return Response.json({ ok: true })
}, { public: true })
routes.get('/fail', async () => Response.json(await secrets.get('other')), { public: true })
routes.get('/log-failure', async () => {
    try { await secrets.get('other') } catch (error) { log.info('failed', 'read', { code: error.code }) }
    return Response.json({ ok: true })
}, { public: true })
jobs.define('read', async () => ({ length: (await secrets.get('key')).length }))
";

const CRM: &str = "
routes.get('/limit', async () => Response.json(config.get('limit')), { public: true })
routes.get('/color', async () => {
    try { config.get('color') } catch (error) { return Response.json({ code: error.code }) }
    return Response.json({ code: 'none' })
}, { public: true })
routes.get('/secret', async () => Response.json(await secrets.get('key')), { public: true })
routes.get('/probe', async () => {
    const seen = []
    for (const text of ['{\"op\":\"secret.get\",\"name\":\"secrets.get\",\"view\":\"global\",\"as\":null,\"key\":\"key\"}']) {
        try { await __test.sharedRequest(text); seen.push('answered') } catch (error) { seen.push(String(error.message)) }
        try { await __test.sharedRequestBytes(text); seen.push('answered') } catch (error) { seen.push(String(error.message)) }
    }
    return Response.json(seen)
}, { public: true })
";

struct Stack {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    _db: Arc<Database>,
    logs: Capturing,
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 8 * CALL_MEMORY,
        package_config: config(),
        ..PoolSettings::default()
    }
}

fn stack() -> Stack {
    let logs = Capturing::start();
    let timer = TestTimer::held();
    let bundle = bundle_of(&[("notes", &format!("{PRELUDE}{NOTES}")), ("crm", &format!("{PRELUDE}{CRM}"))]);
    let pool = Pool::start_with_timer(bundle, Arc::new(schema()), settings(), timer.clone())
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
    pool.attach_package_secrets(Arc::new(Secrets));
    Stack { _dir: dir, pool, logs, _db: db }
}

impl Stack {
    /// The JSON answer of the public route `path` of `package`.
    async fn route(&self, package: &str, path: &str) -> Value {
        match self.response(package, path).await {
            RouteResponse::Head { status, body: RouteResponseBody::Bytes(bytes), .. } => {
                assert_eq!(status, 200, "{path}");
                serde_json::from_slice(&bytes).unwrap()
            }
            RouteResponse::Error { status, code, message, .. } => panic!("the route {path} gave {status} {code}: {message}"),
            _ => panic!("the route {path} gave no whole body"),
        }
    }

    /// The status of the public route `path` of `package`, which must fail.
    async fn failure(&self, package: &str, path: &str) -> u16 {
        match self.response(package, path).await {
            RouteResponse::Error { status, .. } => status,
            _ => panic!("the route {path} must fail"),
        }
    }

    async fn response(&self, package: &str, path: &str) -> RouteResponse {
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
        let Ok(response) = tokio::time::timeout(HANG_GUARD, self.pool.route(request, limits)).await else {
            panic!("the route {path} did not answer in {HANG_GUARD:?}")
        };
        // The answer comes at the head, before the call frees its place: the next call waits no time for one.
        support::free_places(&self.pool).await;
        response
    }

    async fn job(&self, package: &str, job: &str) -> Value {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_package_for_tests(&name(package), job, "{}")).await {
            Ok(Ok(result)) => serde_json::from_str(&result).unwrap(),
            Ok(Err(error)) => panic!("the job {job} of {package} failed: {error:?}"),
            Err(_) => panic!("the job {job} of {package} did not end in {HANG_GUARD:?}"),
        }
    }
}

/// S1. A route reads the settings of its own package: a value, and `undefined` for a key with no value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_by_package() {
    let server = stack();
    assert_eq!(server.route("notes", "/pair").await, json!(["blue", null]));
    assert_eq!(server.route("notes", "/size-type").await, json!({ "type": "undefined" }));
    assert_eq!(server.route("crm", "/limit").await, json!(5));
}

/// S2. A package that reads a key of another package gets `config_unknown_key`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_packages_key_throws() {
    let server = stack();
    assert_eq!(server.route("crm", "/color").await, json!({ "code": "config_unknown_key" }));
}

/// S3. Each package reads its own secret; a key that the package does not declare rejects.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_by_package() {
    let server = stack();
    assert_eq!(server.route("notes", "/secret").await, json!("n-secret"));
    assert_eq!(server.route("crm", "/secret").await, json!("c-secret"));
    assert_eq!(server.route("notes", "/other-secret").await, json!({ "code": "secret_unknown_key" }));
}

/// The answer to `secrets.get` is JSON text that the server builds by hand (one zeroized buffer): a value with each kind
/// of escape comes back as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_with_escapes_arrives_whole() {
    let server = stack();
    assert_eq!(server.route("notes", "/tricky").await, json!(TRICKY));
}

/// `secrets.get` works inside `db.transaction` of a job run, which holds the single writer (the read has its own
/// connection, so it does not wait on the writer). A public route has no `ctx.db`, so the job is the transaction here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_get_works_in_a_transaction() {
    let server = stack();
    assert_eq!(server.job("notes", "read-in-tx").await, json!("n-secret"));
}

/// S4. No log line holds a secret: a route that logs the length, a route that fails, and a job that reads the secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_secret_in_the_log() {
    let server = stack();
    server.route("notes", "/log-length").await;
    server.route("notes", "/log-failure").await;
    assert_eq!(server.failure("notes", "/fail").await, 500);
    assert_eq!(server.job("notes", "read").await, json!({ "length": 8 }));
    let events = server.logs.all();
    let text = format!("{events:?}");
    assert!(!text.contains("n-secret"), "{text}");
    let line_of = |context: &str| events.iter().find(|event| event.field("context") == Some(context)).map(|event| format!("{event:?}"));
    assert!(line_of("x").is_some_and(|line| line.contains("len") && line.contains('8')), "{text}");
    assert!(line_of("failed").is_some_and(|line| line.contains("secret_unknown_key")), "{text}");
}

/// S5. A web global cannot ask for a secret: the shared natives refuse the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_web_global_cannot_ask() {
    let server = stack();
    let answer = server.route("crm", "/probe").await;
    let seen = answer.as_array().unwrap();
    assert_eq!(seen.len(), 2, "{answer}");
    for outcome in seen {
        assert!(outcome.as_str().unwrap().contains("glue"), "{answer}");
    }
}
