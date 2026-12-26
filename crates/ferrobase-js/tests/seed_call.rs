//! The registration of a seed (plan 4d, Task 3): the hidden `__registerSeed` of `ferrobase:server`, which the generated
//! entry of a package with a `seed.ts` calls. Only `Pool::run_seed` calls the registered function (Task 4).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use crate::data_support;
use crate::support;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::seed::{SEED_EPOCH_MS, SeedSource, seed_row_id};
use ferrobase_data::{Authority, CollectionName, Database, Durability, Options, PackageAccess, PackageName, RowId, Schema, Value};
use ferrobase_js::seed::{
    SeedClockInfo, SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs, SeedUserListed,
};
use ferrobase_js::{
    Bundle, BundleModule, BundlePackage, CallError, LoadError, Pool, PoolSettings, Registrations, RuntimeSettings, RuntimeThread, TimeoutOf,
};
use support::{Events, HANG_GUARD, TestTimer, collect_events, shared_settings, tokio_runtime, tokio_runtime_with};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

/// A bundle of the packages `entries` (the bundle order), each with the text of its entry module after the fingerprint
/// step of the server build (ruling B of g88).
fn bundle(entries: &[(&str, &str)]) -> Bundle {
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule {
                name: format!("server/{package}.js"),
                code: ferrobase_build::fingerprint_server_code(code)
                    .unwrap_or_else(|refusal| panic!("the build refuses the test code: {refusal}")),
                map: None,
            })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access: PackageAccess::new(entries.iter().map(|(package, _)| (name(package), ferrobase_data::Peers::default())).collect()),
        grants: Default::default(),
        build_id: "seed".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

const REGISTER: &str = "import { __registerSeed } from 'ferrobase:server'\n";

/// The table of the load of `bundle`, or the error of the load or of the check.
fn table(bundle: &Bundle) -> Result<Registrations, LoadError> {
    let (_runtime, raw) = RuntimeThread::start(bundle, &RuntimeSettings::default())?;
    Registrations::check(raw, &Schema::default(), &bundle.access)
}

/// L1: each package registers its seed, a second one of a package is `seed_twice`, and a seed that is no function throws.
#[test]
fn a_seed_registers_by_package() {
    let one = format!("{REGISTER}__registerSeed(async () => {{}})\n");
    let both = bundle(&[("demo", &one), ("extra", &one)]);
    let registrations = table(&both).unwrap_or_else(|error| panic!("the load failed: {error}"));
    let demo = registrations.seeds.get(&name("demo")).copied();
    let extra = registrations.seeds.get(&name("extra")).copied();
    assert_eq!(registrations.seeds.len(), 2, "{:?}", registrations.seeds);
    assert!(demo.is_some() && extra.is_some() && demo != extra, "{demo:?} {extra:?}");

    let twice = format!("{REGISTER}__registerSeed(async () => {{}})\n__registerSeed(async () => {{}})\n");
    match table(&bundle(&[("demo", &twice)])) {
        Err(LoadError::Registration { code, message, .. }) => {
            assert_eq!(code, "seed_twice");
            assert!(message.contains("demo"), "{message}");
        }
        other => panic!("a second seed must be refused with seed_twice: {other:?}"),
    }

    // The package of a registration is the one that loads the code: a name that the call gives is not read, and a package
    // that registers nothing has no seed.
    let named = format!("{REGISTER}__registerSeed(async () => {{}}, 'extra')\n");
    let loaded = table(&bundle(&[("demo", &named), ("extra", "export {}\n")])).unwrap_or_else(|error| panic!("the load failed: {error}"));
    let owners: Vec<&PackageName> = loaded.seeds.keys().collect();
    assert_eq!(owners, [&name("demo")], "{:?}", loaded.seeds);

    let not_a_function = format!("{REGISTER}__registerSeed(3)\n");
    match table(&bundle(&[("demo", &not_a_function)])) {
        Err(error) => assert!(error.to_string().contains("TypeError"), "{error}"),
        Ok(table) => panic!("a seed that is no function must fail the load: {:?}", table.seeds),
    }
}

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, hooks, db, kv, mail, push, __registerSeed as registerLoader } from 'ferrobase:server'
// The seed of a test is in the entry: its loader gives it at once.
const __registerSeed = (run) => registerLoader(async () => ({ default: run }))
// A job that sends one request as the test names it, and gives the code of the refusal.
jobs.define('side', async ({ payload }) => {
    const answer = JSON.parse(await __test.request(JSON.stringify({ op: payload.op, h: 1, ...payload.fields })))
    return answer.error?.code ?? 'answered'
})
jobs.define('shared', async ({ payload }) => {
    try { await __test.sharedRequest(JSON.stringify(payload)) } catch (error) { return String(error) }
    return 'answered'
})
jobs.define('timer', async () => { await new Promise((resolve) => setTimeout(resolve, 0)); return 'timed' })
hooks.after('demo/notes', 'create', async ({ record }) => { __test.mark('after:' + record.title) })
jobs.define('writes', async () => {
    await db.create('demo/notes', { title: 'r1' })
    await db.create('demo/notes', { title: 'r2' })
    __test.mark('job_done')
})
jobs.define('held', async () => {
    await db.create('demo/notes', { title: 'r1' })
    await __test.wait('g')
})
jobs.define('t', async () => {
    Date.now()
    await new Promise((resolve) => setTimeout(resolve, 5000))
    return Date.now()
})
";

/// What `ctx.users` and `ctx.assets` did: the calls of the seed, in order. `weak` makes `create_user` refuse.
#[derive(Default)]
struct Recording {
    weak: bool,
    created: Mutex<Vec<(PackageName, String, String)>>,
    deleted: Mutex<Vec<(PackageName, String, String)>>,
    assets: Mutex<Vec<(PackageName, String)>>,
}

fn user(email: &str) -> SeedUser {
    SeedUser {
        id: "01KDVDNA00TEST0000000000AA".to_string(),
        email: email.to_string(),
        name: String::new(),
        username: None,
        role: "member".to_string(),
        superuser: false,
    }
}

impl SeedServices for Recording {
    fn create_user(&self, package: PackageName, run: SeedRunInfo, args: SeedUserArgs) -> SeedFuture<Result<SeedUser, SeedServiceError>> {
        self.created.lock().unwrap_or_else(PoisonError::into_inner).push((package, run.env.as_str().to_string(), format!("{args:?}")));
        let result = if self.weak {
            Err(SeedServiceError::new("weak_password", "the password is too weak"))
        } else if args.id.is_some() {
            Ok(SeedUser { id: args.id.unwrap_or_default(), ..user(&args.email) })
        } else {
            Ok(user(&args.email))
        };
        Box::pin(async move { result })
    }

    fn user(&self, email: String) -> SeedFuture<Result<Option<SeedUser>, SeedServiceError>> {
        let found = (email == "ann@example.test").then(|| user(&email));
        Box::pin(async move { Ok(found) })
    }

    fn users(
        &self,
        seeded: Option<bool>,
        _after: Option<String>,
        _limit: u16,
    ) -> SeedFuture<Result<Vec<SeedUserListed>, SeedServiceError>> {
        let listed = |email: &str, seeded: bool| SeedUserListed { user: user(email), seeded };
        let all = vec![listed("ann@example.test", true), listed("visitor@example.test", false)];
        let page = all.into_iter().filter(|each| seeded.is_none_or(|wanted| wanted == each.seeded)).collect();
        Box::pin(async move { Ok(page) })
    }

    fn delete_user(&self, package: PackageName, run: SeedRunInfo, email: String) -> SeedFuture<Result<bool, SeedServiceError>> {
        self.deleted.lock().unwrap_or_else(PoisonError::into_inner).push((package, run.env.as_str().to_string(), email));
        Box::pin(async { Ok(true) })
    }

    fn asset(&self, package: PackageName, path: String) -> SeedFuture<Result<Bytes, SeedServiceError>> {
        self.assets.lock().unwrap_or_else(PoisonError::into_inner).push((package, path.clone()));
        let answer =
            if path == "a.txt" { Ok(Bytes::from_static(b"hello")) } else { Err(SeedServiceError::new("not_found", "no such asset")) };
        Box::pin(async move { answer })
    }
}

/// A seed pool of the package `demo` on a database whose clock is the clock of the seed source of the environment `test`.
struct Seeded {
    _dir: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
    db: Arc<Database>,
    pool: Arc<Pool>,
    after: Arc<ferrobase_js::Jobs>,
    source: Arc<SeedSource>,
    services: Arc<Recording>,
    events: Events,
    timer: Arc<TestTimer>,
}

fn seeded(seed_body: &str, services: Recording, change: impl FnOnce(&mut PoolSettings)) -> Seeded {
    seeded_on(seed_body, None, services, None, change)
}

/// `bundle` with the chunk `server/demo_s.js` of the code `chunk`, as the lazy `import()` of a seed in a build.
fn with_seed_chunk(mut bundle: Bundle, chunk: &str) -> Bundle {
    bundle.modules.push(BundleModule { name: "server/demo_s.js".to_string(), code: chunk.to_string(), map: None });
    bundle
}

/// As [`seeded`], with the chunk `chunk` of the seed, and the clock `database_clock` for the database (`None`: the clock
/// of the seed source, as a fresh run).
fn seeded_on(
    seed_body: &str,
    chunk: Option<&str>,
    services: Recording,
    database_clock: Option<Arc<dyn ferrobase_data::Clock>>,
    change: impl FnOnce(&mut PoolSettings),
) -> Seeded {
    let events = collect_events();
    let timer = TestTimer::held();
    let source = Arc::new(SeedSource::new(SEED_EPOCH_MS, "test"));
    let mut settings = PoolSettings { seed: Some(source.clone()), ..shared_settings(1, 4) };
    change(&mut settings);
    let schema = Schema::from_compiled(&name("demo"), SCHEMA).unwrap();
    let code = format!("{PRELUDE}{seed_body}");
    // The map names `seed.ts` as the source of each line of the module, so a stack names it.
    let mut with_map = bundle(&[("demo", &code)]);
    let mappings = vec!["AACA"; code.lines().count()].join(";");
    with_map.modules[0].map = Some(format!(r#"{{"version":3,"sources":["seed.ts"],"names":[],"mappings":"{mappings}"}}"#));
    if let Some(chunk) = chunk {
        with_map = with_seed_chunk(with_map, chunk);
    }
    let pool = match Pool::start_with_timer(with_map, Arc::new(schema.clone()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        // A database of an in-place run has no seed source and the clock of the system.
        seed: database_clock.is_none().then(|| source.clone()),
        clock: database_clock.unwrap_or_else(|| source.clock()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    let ddl = data_support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let services = Arc::new(services);
    pool.attach_seed(services.clone());
    let runtime = tokio_runtime_with(&events);
    let after = {
        let _in = runtime.enter();
        support::after_runner(&pool, &db)
    };
    Seeded { _dir: dir, runtime, db, pool, after, source, services, events, timer }
}

fn run_info() -> SeedRunInfo {
    SeedRunInfo {
        env: SeedEnv::parse("test").unwrap(),
        run: 1,
        clock: SeedClockInfo { day: "2026-01-01".to_string(), utc_offset_minutes: 0 },
    }
}

impl Seeded {
    /// The result of the seed of `demo`; a wait past `HANG_GUARD` fails the test.
    fn run(&self) -> Result<(), CallError> {
        let package = name("demo");
        let call = self.pool.run_seed(&package, run_info(), Duration::from_secs(3600));
        match self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await }) {
            Ok(result) => result,
            Err(_) => panic!("the seed did not end in {HANG_GUARD:?}; counts {:?}", self.pool.counts()),
        }
    }

    /// The text that the job `job` of `demo` gives for `payload`.
    fn job(&self, job: &str, payload: &str) -> String {
        let package = name("demo");
        let call = self.pool.run_package_for_tests(&package, job, payload);
        match self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, call).await }) {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => panic!("the job {job} failed: {error:?}"),
            Err(_) => panic!("the job {job} did not end in {HANG_GUARD:?}"),
        }
    }

    fn title(&self, id: &str) -> Option<Value> {
        let collection = CollectionName::parse("demo/notes").unwrap();
        let row = self.db.get_record(&Authority::Full, &collection, &RowId::from(id.to_string())).unwrap();
        row.and_then(|row| row.get("title").cloned())
    }

    fn logged(&self, text: &str) -> bool {
        self.events.all().iter().any(|event| event.message.contains(text))
    }
}

/// The loader of the seed imports the chunk, as the entry of a build does; `probe` gives the loads of the chunk in the
/// runtime.
const LAZY_SEED: &str = "await registerLoader(() => import('./demo_s.js'))
jobs.define('probe', () => globalThis.seedLoads ?? 0)
";

/// A seed module that counts its loads and logs its run.
const SEED_CHUNK: &str = "globalThis.seedLoads = (globalThis.seedLoads ?? 0) + 1
export default async (ctx) => { ctx.log.info('s', 'ran') }
";

/// A pool of `LAZY_SEED` and `chunk` with `seed: None`, and its runtime.
fn unseeded(chunk: &str) -> (Arc<Pool>, tokio::runtime::Runtime) {
    let schema = Schema::from_compiled(&name("demo"), SCHEMA).unwrap();
    let code = format!("{PRELUDE}{LAZY_SEED}");
    let lazy = with_seed_chunk(bundle(&[("demo", &code)]), chunk);
    let pool = Pool::start_with_timer(lazy, Arc::new(schema), shared_settings(1, 2), TestTimer::held())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    (pool, tokio_runtime())
}

/// G125: the seed module of a package loads only in the runtimes of a seeded pool, with the load of the package.
#[test]
fn a_seed_module_loads_only_in_a_seeded_pool() {
    let (pool, runtime) = unseeded(SEED_CHUNK);
    assert_eq!(runtime.block_on(pool.run_package_for_tests(&name("demo"), "probe", "null")), Ok("0".to_string()));

    let server = seeded_on(LAZY_SEED, Some(SEED_CHUNK), Recording::default(), None, |_| {});
    assert_eq!(server.job("probe", "null"), "1", "the seed did not load with the package");
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert!(server.logged("ran"), "{:?}", server.events.all());
    assert_eq!(server.job("probe", "null"), "1");
}

/// The load of a seeded pool of `LAZY_SEED` and `chunk` fails with an error that names the package and holds `reason`.
/// The twin: a pool with no seed never loads the module, and starts.
fn assert_only_a_seeded_load_fails(chunk: &str, reason: &str) {
    let (_pool, _runtime) = unseeded(chunk);
    let schema = Schema::from_compiled(&name("demo"), SCHEMA).unwrap();
    let code = format!("{PRELUDE}{LAZY_SEED}");
    let lazy = with_seed_chunk(bundle(&[("demo", &code)]), chunk);
    let source = Arc::new(SeedSource::new(SEED_EPOCH_MS, "test"));
    let settings = PoolSettings { seed: Some(source), ..shared_settings(1, 2) };
    match Pool::start_with_timer(lazy, Arc::new(schema), settings, TestTimer::held()) {
        Err(error) => {
            let text = error.to_string();
            assert!(text.contains(reason) && text.contains("demo"), "{text}");
        }
        Ok(_) => panic!("the seeded pool started with the seed module `{chunk}`"),
    }
}

/// G125: a default export that is no function fails the load of a seeded pool, as a registration of no function does.
#[test]
fn a_seed_default_that_is_no_function_fails_the_load_of_a_seeded_pool() {
    assert_only_a_seeded_load_fails("export default 3\n", "the default export of a seed is not a function");
}

/// G125: a seed module that throws at its top level fails the load of a seeded pool with its error.
#[test]
fn a_seed_that_throws_at_its_top_level_fails_the_load_of_a_seeded_pool() {
    assert_only_a_seeded_load_fails("throw new Error('seed-top-level')\nexport default async () => {}\n", "seed-top-level");
}

/// G125: a seed module whose top-level `await` does not settle fails the load of a seeded pool, not the later seed run.
#[test]
fn a_seed_that_does_not_settle_fails_the_load_of_a_seeded_pool() {
    let chunk = "await new Promise(() => {})\nexport default async () => {}\n";
    assert_only_a_seeded_load_fails(chunk, "awaits a promise that nothing resolves");
}

/// The seed that S1 and S3 use: a user, a row with a stable id, and an asset in the log.
const FULL_SEED: &str = "__registerSeed(async (ctx) => {
    const u = await ctx.users.create({ email: 'ann@example.test', role: 'member', password: 'seed-password' })
    await ctx.db.create('demo/notes', { id: ctx.id('first'), title: ctx.env + ':' + u.id })
    ctx.log.info('seed', new TextDecoder().decode(await ctx.assets.read('a.txt')))
})
";

/// S1: a seed runs with its context.
#[test]
fn a_seed_runs_with_its_context() {
    let server = seeded(FULL_SEED, Recording::default(), |_| {});
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    let id = seed_row_id("demo", "test", "first").unwrap();
    assert_eq!(server.title(&id), Some(Value::Text("test:01KDVDNA00TEST0000000000AA".to_string())));
    let created = server.services.created.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!((&created[0].0, created[0].1.as_str()), (&name("demo"), "test"));
    assert!(created[0].2.contains("id: None"), "{}", created[0].2);
    let assets = server.services.assets.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(assets, [(name("demo"), "a.txt".to_string())]);
    assert!(server.logged("hello"), "{:?}", server.events.all());
}

/// S2: `users.get`, `users.list` and `users.delete`; a job gets `unavailable_here` for the list and the delete.
#[test]
fn users_get_list_and_delete() {
    let body = "__registerSeed(async (ctx) => {
    ctx.log.info('got', JSON.stringify(await ctx.users.get('ann@example.test')))
    ctx.log.info('nobody', JSON.stringify(await ctx.users.get('nobody@example.test')))
    ctx.log.info('listed', JSON.stringify((await ctx.users.list({ seeded: false })).map((u) => u.email)))
    ctx.log.info('deleted', JSON.stringify(await ctx.users.delete('visitor@example.test')))
})
";
    let server = seeded(body, Recording::default(), |_| {});
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert!(server.logged(r#"{"id":"01KDVDNA00TEST0000000000AA","email":"ann@example.test""#), "{:?}", server.events.all());
    assert!(server.logged("null"), "the answer for an unknown email is null");
    assert!(server.logged(r#"["visitor@example.test"]"#), "{:?}", server.events.all());
    assert!(server.logged("true"), "the delete answers true");
    let deleted = server.services.deleted.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(deleted, [(name("demo"), "test".to_string(), "visitor@example.test".to_string())]);
    for op in ["seed.users.list", "seed.users.delete"] {
        let answer = server.job("side", &format!(r#"{{"op":"{op}","fields":{{"email":"visitor@example.test"}}}}"#));
        assert_eq!(answer, r#""unavailable_here""#, "{op}");
    }
}

/// S3: only a seed has `ctx.users` and `ctx.assets`: a job and a request of a web global are refused.
#[test]
fn only_a_seed_has_users_and_assets() {
    let server = seeded(FULL_SEED, Recording::default(), |_| {});
    let create = r#"{"op":"seed.users.create","fields":{"email":"x@example.test","role":"member","password":"a-password"}}"#;
    assert_eq!(server.job("side", create), r#""unavailable_here""#);
    assert_eq!(server.job("side", r#"{"op":"seed.asset","fields":{"path":"a.txt"}}"#), r#""unavailable_here""#);
    let shared = server.job("shared", r#"{"op":"seed.users.get","h":1,"email":"ann@example.test"}"#);
    assert!(shared.contains("glue"), "a request of a web global must be refused: {shared}");
    assert!(server.services.created.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
    // The twin: the seed has them (S1).
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert_eq!(server.services.created.lock().unwrap_or_else(PoisonError::into_inner).len(), 1);

    // A pool with no seed source cannot run a seed.
    let timer = TestTimer::held();
    let schema = Schema::from_compiled(&name("demo"), SCHEMA).unwrap();
    let code = format!("{PRELUDE}{FULL_SEED}");
    let pool = Pool::start_with_timer(bundle(&[("demo", &code)]), Arc::new(schema), shared_settings(1, 2), timer).unwrap();
    let package = name("demo");
    let result = server.runtime.block_on(pool.run_seed(&package, run_info(), Duration::from_secs(60)));
    assert_eq!(result, Err(CallError::UnknownJob("seed_needs_seed_pool".to_string())));
}

/// S4: no password in the log, and none in the `Debug` of the arguments.
#[test]
fn no_password_in_the_log() {
    let body = "__registerSeed(async (ctx) => {
    await ctx.users.create({ email: 'ann@example.test', role: 'member', password: 'Secret-Seed-1!' })
})
";
    let server = seeded(body, Recording { weak: true, ..Recording::default() }, |_| {});
    match server.run() {
        Err(CallError::Thrown { code, .. }) => assert_eq!(code.as_deref(), Some("weak_password")),
        other => panic!("the seed must reject with weak_password: {other:?}"),
    }
    let created = server.services.created.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(created.len(), 1);
    assert!(!created[0].2.contains("Secret-Seed-1!"), "{}", created[0].2);
    assert!(!server.logged("Secret-Seed-1!"), "the password is in the log: {:?}", server.events.all());
}

/// S5: a throw ends the seed, with the stack.
#[test]
fn a_throw_ends_the_seed() {
    let body = "__registerSeed(async (ctx) => {
    await ctx.db.create('demo/notes', { id: ctx.id('one'), title: 'one' })
    throw new Error('broken seed')
})
";
    let server = seeded(body, Recording::default(), |_| {});
    match server.run() {
        Err(CallError::Thrown { message, stack, .. }) => {
            assert!(message.contains("broken seed"), "{message}");
            assert!(stack.contains("seed.ts"), "{stack}");
        }
        other => panic!("the seed must throw: {other:?}"),
    }
}

/// S6: a seed has no network and no timer; the twin: a job awaits a timer.
#[test]
fn fetch_and_timers_are_refused_in_a_seed() {
    // A port that nothing listens on: the listener is bound on port 0 and closed.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    let body = format!(
        "__registerSeed(async (ctx) => {{
    const codes = []
    const attempt = async (run) => {{ try {{ await run(); codes.push('answered') }} catch (error) {{ codes.push(error.code) }} }}
    await attempt(() => fetch('{url}'))
    await attempt(() => setTimeout(() => {{}}, 1))
    await attempt(() => __test.side('timer', {{ at: 0 }}))
    ctx.log.info('codes', codes.join(','))
}})
"
    );
    let server = seeded(&body, Recording::default(), |_| {});
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert!(server.logged("unavailable_here,unavailable_here,unavailable_here"), "{:?}", server.events.all());
    assert_eq!(server.job("timer", "null"), r#""timed""#);
}

/// The seed of S11: one turn that waits on the gate `g` (the thread blocks inside the turn), then runs a loop of 2 million
/// steps, long enough for the interrupt handler to read the end of the turn many times.
const GATED_LOOP_SEED: &str = "__registerSeed(async () => {
    __test.block('g')
    for (let i = 0; i < 2000000; i++) {}
})
";

impl Seeded {
    /// Starts the seed on the runtime of the test; the result comes on the channel.
    fn start(&self) -> std::sync::mpsc::Receiver<Result<(), CallError>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, package) = (self.pool.clone(), name("demo"));
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            let result = pool.run_seed(&package, run_info(), Duration::from_secs(3600)).await;
            // A test that failed first has dropped the receiver.
            let _ = sender.send(result);
        });
        receiver
    }
}

/// S11: a seed has its own turn limit (ruling 46): 1.5 s on the held timer ends a turn of a pool whose limit is 1 s only
/// when the seed has no limit of its own.
#[test]
fn a_seed_has_its_turn_limit() {
    let settings = |seed_turn_limit: Option<Duration>| {
        move |settings: &mut PoolSettings| {
            settings.turn_limit = Duration::from_secs(1);
            settings.seed_turn_limit = seed_turn_limit;
        }
    };

    // The turn waits on the gate while the test moves the clock 1.5 s: past the limit of the pool (1 s), before the limit
    // of the seed (2 s). Then the turn goes on, and each read of its end by the interrupt handler decides.
    let server = seeded(GATED_LOOP_SEED, Recording::default(), settings(Some(Duration::from_secs(2))));
    let gate = server.pool.shared_gate_for_tests(0, "g");
    let ended = server.start();
    support::seen(&server.pool, "block:g");
    server.timer.advance(Duration::from_millis(1500));
    gate.send(()).unwrap();
    assert_eq!(support::within_guard(&ended, "the seed with its own turn limit"), Ok(()));

    // The twin: no limit of its own, so the limit of the pool (1 s) ends the turn.
    let server = seeded(GATED_LOOP_SEED, Recording::default(), settings(None));
    let gate = server.pool.shared_gate_for_tests(0, "g");
    let ended = server.start();
    support::seen(&server.pool, "block:g");
    server.timer.advance(Duration::from_millis(1500));
    gate.send(()).unwrap();
    let result = support::within_guard(&ended, "the seed with the limit of the pool");
    assert_eq!(result, Err(CallError::Timeout(TimeoutOf::Turn)));
}

impl Seeded {
    /// Starts the job `job` of `demo` on the runtime of the test; its text comes on the channel.
    fn start_job(&self, job: &str) -> std::sync::mpsc::Receiver<Result<String, CallError>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, package, job) = (self.pool.clone(), name("demo"), job.to_string());
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            let result = pool.run_package_for_tests(&package, &job, "null").await;
            // A test that failed first has dropped the receiver.
            let _ = sender.send(result);
        });
        receiver
    }

    /// True when `stalled()` is ready now: polled once with a waker that does nothing.
    fn is_stalled(&self) -> bool {
        let mut stalled = std::pin::pin!(self.pool.stalled());
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        stalled.as_mut().poll(&mut context).is_ready()
    }
}

/// The text of the timer request of the job `t`: its first `Date.now()` is the first tick of the run, and the timer
/// waits 5 s after that.
fn timer_request() -> String {
    format!(r#"{{"op":"timer","h":1,"at":{}}}"#, SEED_EPOCH_MS + 1 + 5000)
}

/// S9: a serial pool says when its one call waits for time only, and the run moves the clock to the wait. The twin: a
/// pool that is not serial never says it.
#[test]
fn serial_pool_and_timers() {
    let server = seeded("", Recording::default(), |settings| settings.serial = true);
    let ended = server.start_job("t");
    server
        .runtime
        .block_on(async { tokio::time::timeout(HANG_GUARD, server.pool.stalled()).await })
        .unwrap_or_else(|_| panic!("the pool did not stall"));
    let clock = server.source.clock();
    let at = clock.earliest_sleep().unwrap_or_else(|| panic!("a stalled pool has a wait that the clock knows"));
    assert_eq!(at, SEED_EPOCH_MS + 1 + 5000);
    clock.jump_to(at);
    let value = support::within_guard(&ended, "the job with the timer").unwrap_or_else(|error| panic!("the job failed: {error:?}"));
    let now: i64 = value.parse().unwrap();
    assert!(now >= SEED_EPOCH_MS + 5000, "{now}");
    assert!(!server.is_stalled(), "the call ended: nothing waits for time");

    let server = seeded("", Recording::default(), |_| {});
    let ended = server.start_job("t");
    support::seen(&server.pool, &timer_request());
    assert!(!server.is_stalled(), "a pool that is not serial never says that it stalled");
    server.source.clock().jump_to(SEED_EPOCH_MS + 5001);
    support::within_guard(&ended, "the job of the twin").unwrap_or_else(|error| panic!("the job failed: {error:?}"));
}

/// A test clock that tells the test when a wait starts on it, so that the test moves the clock after the start.
struct SpyClock {
    clock: ferrobase_data::TestClock,
    registered: Mutex<std::sync::mpsc::Sender<i64>>,
}

impl ferrobase_data::Clock for SpyClock {
    fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let waiting = self.clock.sleep_until(at_ms);
        // The test has dropped the receiver when it failed first.
        let _ = self.registered.lock().unwrap_or_else(PoisonError::into_inner).send(at_ms);
        waiting
    }
}

/// S12 (plan 4d, Task 6, the carried item of Task 2): in an in-place run the database clock is the clock of the system,
/// far ahead of the seed time, so a timer of the seed pool (its `at` is the seed time plus the delay) must not end at once:
/// it ends when the delay has passed on the inner clock. The twin: a pool with no `seed_timers` on a database with a system
/// clock gives the old answer, a timer that ends at once.
#[test]
fn in_place_timers_wait_for_their_delay() {
    let inner = ferrobase_data::TestClock::at(9_000_000);
    let (registered, registrations) = std::sync::mpsc::channel();
    let timers = ferrobase_js::SeedTimers(Arc::new(SpyClock { clock: inner.clone(), registered: Mutex::new(registered) }));
    let system = Arc::new(ferrobase_data::SystemClock);
    let server = seeded_on("", None, Recording::default(), Some(system.clone()), |settings| settings.seed_timers = Some(timers));
    let ended = server.start_job("t");
    support::seen(&server.pool, &timer_request());
    // The wait is on the inner clock before the test moves it: the inner time that the wait ends at is relative to its start.
    let at = support::within_guard(&registrations, "the wait on the inner clock");
    assert_eq!(at, 9_000_000 + 5000, "5 s of seed time are 5 s of inner time");
    assert!(ended.try_recv().is_err(), "the timer of 5 s does not end at once");
    inner.advance(Duration::from_millis(4999));
    assert!(ended.try_recv().is_err(), "4,999 ms fall short");
    inner.advance(Duration::from_millis(1));
    let value = support::within_guard(&ended, "the job with the timer").unwrap_or_else(|error| panic!("the job failed: {error:?}"));
    let now: i64 = value.parse().unwrap();
    assert!(now >= SEED_EPOCH_MS + 5000, "Date reads the seed time: {now}");

    let server = seeded_on("", None, Recording::default(), Some(system), |_| {});
    let ended = server.start_job("t");
    support::within_guard(&ended, "the job of the twin").unwrap_or_else(|error| panic!("the job failed: {error:?}"));
}

/// S10: a serial pool starts the `after` runs of a call's writes only when the call has ended, in the order of the commits.
/// The twin: a pool that is not serial starts one while the call waits.
#[test]
fn serial_holds_after_runs() {
    let server = seeded("", Recording::default(), |settings| settings.serial = true);
    let ended = server.start_job("writes");
    support::seen(&server.pool, "mark:after:r2");
    support::within_guard(&ended, "the job with two writes").unwrap_or_else(|error| panic!("the job failed: {error:?}"));
    let requests = server.pool.requests_for_tests();
    let at = |text: &str| requests.iter().position(|request| request == text).unwrap_or_else(|| panic!("no request {text}: {requests:?}"));
    assert!(at("mark:job_done") < at("mark:after:r1"), "{requests:?}");
    assert!(at("mark:after:r1") < at("mark:after:r2"), "{requests:?}");

    let server = seeded("", Recording::default(), |_| {});
    let ended = server.start_job("held");
    // The call still waits on the gate `g`: an `after` run that starts now does not wait for it.
    support::seen(&server.pool, "wait:g");
    support::seen(&server.pool, "mark:after:r1");
    server.pool.open_for_tests("g");
    support::within_guard(&ended, "the job of the twin").unwrap_or_else(|error| panic!("the job failed: {error:?}"));
}

/// Fix round 1, item 4: each guard of the JS half throws at once in a seed, before any request goes to Rust (a promise
/// that rejects later would be the refusal of Rust, which S6 covers).
#[test]
fn the_guards_of_the_js_half_throw_at_once_in_a_seed() {
    let body = "__registerSeed(async (ctx) => {
    const codes = []
    const at_once = (name, call) => {
        try { call(); codes.push(name + ':returned') } catch (error) { codes.push(name + ':' + error.code) }
    }
    at_once('fetch', () => fetch('http://127.0.0.1:1/'))
    at_once('setTimeout', () => setTimeout(() => {}, 1))
    at_once('setInterval', () => setInterval(() => {}, 1))
    at_once('clearTimeout', () => clearTimeout(1))
    at_once('mail', () => mail.send({ to: 'a@example.test', subject: 's', text: 't' }))
    at_once('mailLimits', () => mail.limits())
    at_once('push', () => push.send({}))
    ctx.log.info('codes', codes.join(','))
})
";
    let server = seeded(body, Recording::default(), |_| {});
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    let expected =
        ["fetch", "setTimeout", "setInterval", "clearTimeout", "mail", "mailLimits", "push"].map(|name| format!("{name}:unavailable_here"));
    assert!(server.logged(&expected.join(",")), "{:?}", server.events.all());
}

/// S7: a bad key, and an asset that is not there.
#[test]
fn bad_keys_and_assets() {
    let body = "__registerSeed(async (ctx) => {
    const codes = []
    try { ctx.id('') } catch (error) { codes.push(error.code) }
    try { await ctx.assets.read('b.txt') } catch (error) { codes.push(error.code) }
    ctx.log.info('codes', codes.join(','))
})
";
    let server = seeded(body, Recording::default(), |_| {});
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    assert!(server.logged("seed_id_key,not_found"), "{:?}", server.events.all());
}

/// The hooks of the test of the hook context of a seed and a job, as `CONTEXT_HOOKS` of `route_calls.rs` on the one
/// collection of this file: the `before` hook adds the `user` and the `authority` of its context to the title (`before`
/// when the write gives none). For a write whose title starts with `before`, the `beforeCommit` hook and the `after` hook
/// each write a note with full authority, so that their own writes start no more writes.
fn context_hooks() -> String {
    let user = ferrobase_data::test_id("u1");
    format!(
        "const seen = (ctx) => JSON.stringify({{ user: ctx.user === null ? null : ctx.user.id, authority: ctx.authority, origin: ctx.origin }})
const first = (title) => typeof title === 'string' && title.startsWith('before')
hooks.before('demo/notes', 'create', (ctx) => {{ ctx.record.title = (ctx.record.title ?? 'before') + ':' + seen(ctx) }})
hooks.beforeCommit('demo/notes', async (ctx) => {{
    if (ctx.changes.some((change) => first(change.record?.title))) await ctx.db.create('demo/notes', {{ title: 'commit:' + seen(ctx) }})
}})
hooks.after('demo/notes', 'create', async (ctx) => {{
    if (first(ctx.record.title)) await ctx.db.create('demo/notes', {{ title: 'after:' + seen(ctx) }})
}})
jobs.define('make', async () => {{ await db.create('demo/notes', {{}}) }})
jobs.define('make-as',async () => {{ await db.as({{ id: '{user}', role: 'member' }}).create('demo/notes', {{}}) }})
__registerSeed(async (ctx) => {{ await ctx.db.create('demo/notes', {{ id: ctx.id('first') }}) }})
"
    )
}

impl Seeded {
    /// The titles of the notes after the `after` runs settled.
    fn titles(&self) -> std::collections::BTreeSet<String> {
        self.runtime.block_on(support::settle(&self.after));
        let collection = CollectionName::parse("demo/notes").unwrap();
        let rows = self.db.find_records(&Authority::Full, &collection, None, &[], None).unwrap();
        rows.into_iter()
            .map(|row| match row.get("title") {
                Some(Value::Text(title)) => title.clone(),
                other => panic!("a note with the title {other:?}"),
            })
            .collect()
    }
}

/// The titles of one write of no caller with the authority `authority`: its `before`, `beforeCommit` and `after` hooks
/// see `user` null, `authority` and the origin `server`; the hooks of the full-authority writes of the `beforeCommit` and
/// the `after` hook see `user` null and `full`, and the origin `hook` (a write inside the transaction) and `server` (an
/// `after` run is a new transaction).
fn no_caller_titles(authority: &str) -> std::collections::BTreeSet<String> {
    let seen = |authority: &str, origin: &str| serde_json::json!({ "user": null, "authority": authority, "origin": origin }).to_string();
    [
        format!("before:{}", seen(authority, "server")),
        format!("commit:{}:{}", seen(authority, "server"), seen("full", "hook")),
        format!("after:{}:{}", seen(authority, "server"), seen("full", "server")),
    ]
    .into_iter()
    .collect()
}

/// The hook context of a write of a seed and of a job: no caller (`user` is null) in the `before`, the `beforeCommit` and
/// the `after` hook, and full authority. An op of `db.as(user)` of a job has the authority `user` and still no caller.
#[test]
fn the_hooks_of_a_seed_or_job_write_see_no_user_and_the_authority_of_the_write() {
    let server = seeded(&context_hooks(), Recording::default(), |_| {});
    server.run().unwrap_or_else(|error| panic!("the seed failed: {error:?}"));
    let seen = serde_json::json!({ "user": null, "authority": "full", "origin": "server" }).to_string();
    assert_eq!(server.title(&seed_row_id("demo", "test", "first").unwrap()), Some(Value::Text(format!("before:{seen}"))));
    assert_eq!(server.titles(), no_caller_titles("full"), "the seed");
    for (job, authority) in [("make", "full"), ("make-as", "user")] {
        let server = seeded(&context_hooks(), Recording::default(), |_| {});
        server.job(job, "null");
        assert_eq!(server.titles(), no_caller_titles(authority), "the job {job}");
    }
}
