//! The real-clock burst of `after` hooks of G105: a database whose commits go to a pool with the binary's defaults, a
//! burst of creates that each fire two `after` hooks that each add 1 to a KV counter, and probes of a public route while
//! the runs drain.
//!
//! Also the real-clock burst of transactions of G107 (`run_tx_burst`): route calls at one time on one shared thread,
//! each with one small `db.transaction`.
//!
//! No test calls `run_burst` or `run_tx_burst`: their numbers depend on the speed of the machine, so they run only as
//! this example of the measurements (ruling 5 of the plan of G105). The cargo forms of the bars are the deterministic tests
//! `a_route_starts_before_queued_after_loads_and_no_run_is_lost` and
//! `twenty_transactions_behind_gated_loads_get_no_refusal` of `ferrobase-js`.
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ferrobase::{ServerCodeFlags, ServerCodeSettings};
use ferrobase_data::{Authority, CollectionName, Database, Durability, Op, Options, Origin, PackageName, Schema, User, Value};
use ferrobase_js::{Bundle, JobSettings, Jobs, Pool, RouteLimits, RouteLookup, RouteRequest, RouteResponse};
use ferrobase_sync::test_support::HANG_GUARD;

/// The size of the built bundle of the burst, at least: TinyCld's server code (578 KB, of which zod is 190 KB). The
/// functions that pad it are never called, as in `tinyBig` of the report of the slow hooks.
pub const BUNDLE_BYTES: usize = 578_000;

/// The probes of the route, at least, also when the burst ends before them.
pub const MIN_PROBES: usize = 20;

/// The schema of the burst: one collection `burst/users` with a text `name`.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "users": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// One burst: `users` creates of one row each, from `writers` threads, on a pool of `bundle` (see [`zod_bundle`]) with
/// the settings of `flags`.
pub struct Burst {
    pub users: usize,
    pub writers: usize,
    pub flags: ServerCodeFlags,
    pub bundle: Bundle,
}

/// The bundle of the burst, as the server build of an app makes it: the bundle, its bytes, and the bytes of the build
/// with no pad (zod and the code of the burst).
pub struct BuiltBundle {
    pub bundle: Bundle,
    pub bytes: usize,
    pub unpadded_bytes: usize,
}

/// What a burst did. `ok_runs` is the KV counter `n` after the settle: each `after` run that ended well added 1 to it in
/// its own `db.transaction`, so a run that never started or never ended is not in it. `probes` counts the statuses of
/// the route probes; `probe_ms` is the median and the largest time of one probe; `settle_ms` is the time from the first
/// write to the settle of the after runner; `failed` and `failed_attempts` are its `after_failures` (runs that ended
/// `failed`, and failed attempts, which a later attempt can make good); `cpu_s` is the user and system time of the
/// process in the burst.
#[derive(Debug)]
pub struct BurstOutcome {
    pub ok_runs: i64,
    pub failed: u64,
    pub failed_attempts: u64,
    pub abandoned: usize,
    pub probes: BTreeMap<u16, usize>,
    pub probe_ms: (f64, f64),
    pub settle_ms: u128,
    pub cpu_s: f64,
}

/// The package of the burst.
fn package() -> PackageName {
    PackageName::parse("burst").unwrap_or_else(|error| panic!("the package name: {error}"))
}

/// The server code of the burst: two `after` hooks of a create of `burst/users`, the public route `GET /ping`, which
/// checks a row with a zod schema, and `pad_bytes` of functions that no one calls. The route reads the pad, so the build
/// keeps it.
///
/// Each hook adds 1 to the KV key `n` in one `db.transaction`, as `POST /tx` of [`tx_code`] does: the transaction holds
/// the single writer, so no count is lost to a race, and the harness reads the count of the runs that ended well. That
/// is one write for each run, which an empty hook does not do.
fn code(pad_bytes: usize) -> String {
    let mut code = String::from(
        "import { db, hooks, kv, routes } from 'ferrobase:server'
import { z } from 'zod'

const User = z.object({
    id: z.string().min(1),
    name: z.string().min(1).max(200),
    email: z.email().optional(),
    tags: z.array(z.string()).default([]),
    created: z.iso.datetime().optional(),
})
const parts: Record<string, () => string> = {}
const count = () => db.transaction(async () => { const n = (await kv.get('n')) ?? 0; await kv.set('n', n + 1) })
hooks.after('burst/users', 'create', count)
hooks.after('burst/users', 'create', () => count())
routes.get('/ping', () => Response.json({ ok: User.safeParse({ id: 'a', name: 'b' }).success, parts: Object.keys(parts).length }), {
    public: true,
})
",
    );
    let pad = "x".repeat(96);
    let start = code.len();
    let mut index = 0;
    while code.len() - start < pad_bytes {
        code.push_str(&format!("parts.p{index} = () => '{pad}'\n"));
        index += 1;
    }
    code
}

/// The bytes of the modules of a bundle.
fn bytes_of(bundle: &Bundle) -> usize {
    bundle.modules.iter().map(|module| module.code.len()).sum()
}

/// The server build of `ferrobase build` of the package `burst` with `code`, in an app whose `node_modules/zod` links
/// to `zod`.
fn build(zod: &Path, code: &str) -> Bundle {
    let app = ferrobase_testlog::private_tempdir();
    let modules = app.path().join("node_modules");
    std::fs::create_dir_all(&modules).unwrap_or_else(|error| panic!("the node_modules of the app: {error}"));
    std::os::unix::fs::symlink(zod, modules.join("zod")).unwrap_or_else(|error| panic!("the link to zod: {error}"));
    let dir = app.path().join("packages/burst");
    std::fs::create_dir_all(dir.join("server")).unwrap_or_else(|error| panic!("the package dir: {error}"));
    std::fs::write(dir.join("server/index.ts"), code).unwrap_or_else(|error| panic!("the server code: {error}"));
    let inputs = [ferrobase_build::ServerPackageInput {
        name: "burst",
        dir: &dir,
        entry: Some("server/index.ts"),
        version: "1.0.0",
        fields_module: None,
        seed: None,
    }];
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|error| panic!("the runtime: {error}"));
    let (built, _) = runtime.block_on(ferrobase_build::build_server_bundle_with_files(app.path(), &inputs, "app"));
    let built = built.unwrap_or_else(|error| panic!("the build of the burst: {error}"));
    let mut bundle = Bundle::single(package(), String::new(), None, "after-burst");
    bundle.modules = built
        .modules
        .into_iter()
        .map(|module| ferrobase_js::BundleModule { name: module.file, code: module.code, map: Some(module.map) })
        .collect();
    bundle
}

/// The bundle of the burst with the zod package at `zod`: the build with no pad, then the build with the pad that
/// brings it to `BUNDLE_BYTES`.
///
/// # Panics
///
/// A build fails.
pub fn zod_bundle(zod: &Path) -> BuiltBundle {
    let unpadded_bytes = bytes_of(&build(zod, &code(0)));
    let bundle = build(zod, &code(BUNDLE_BYTES.saturating_sub(unpadded_bytes)));
    BuiltBundle { bytes: bytes_of(&bundle), bundle, unpadded_bytes }
}

/// The user and system time of this process so far, in seconds.
fn cpu_seconds() -> f64 {
    let usage =
        nix::sys::resource::getrusage(nix::sys::resource::UsageWho::RUSAGE_SELF).unwrap_or_else(|error| panic!("getrusage: {error}"));
    let span = |time: nix::sys::time::TimeVal| {
        let seconds = u64::try_from(time.tv_sec()).unwrap_or(0);
        let micros = u64::try_from(time.tv_usec()).unwrap_or(0);
        Duration::from_secs(seconds).saturating_add(Duration::from_micros(micros))
    };
    span(usage.user_time()).saturating_add(span(usage.system_time())).as_secs_f64()
}

/// The limits of a route call with `settings`, as `serve` takes them.
fn limits_of(settings: &ServerCodeSettings) -> RouteLimits {
    RouteLimits {
        call: settings.call_limit,
        call_wall: settings.call_wall_limit,
        stream_call: settings.route_stream_limit,
        wait: settings.route_wait,
    }
}

/// The probe `index` of `GET /ping`: its status and its time. Each probe has its own request id, as each call of `POST
/// /tx` has.
async fn probe(pool: &Arc<Pool>, limits: RouteLimits, index: usize) -> (u16, Duration) {
    let matched = match pool.find_route("burst", "GET", "/ping") {
        RouteLookup::Found(found) => found,
        other => panic!("GET /ping of burst finds no route: {other:?}"),
    };
    let request = RouteRequest {
        matched,
        method: "GET".to_string(),
        url: "https://burst.test/ping".to_string(),
        headers: Vec::new(),
        caller: None,
        client: None,
        body: None,
        request_id: format!("burst-probe-{index}"),
        session_slot: None,
    };
    let began = Instant::now();
    let status = match pool.route(request, limits).await {
        RouteResponse::Head { status, .. } | RouteResponse::Error { status, .. } => status,
    };
    (status, began.elapsed())
}

/// The create of the row of the user `index`.
fn create(collection: &CollectionName, index: usize) -> (User, Vec<Op>) {
    let user = ferrobase_data::test_user(ferrobase_data::test_id(&format!("u{index}")), "member");
    let row = [
        ("id".to_string(), Value::Text(ferrobase_data::test_id(&format!("r{index}")))),
        ("name".to_string(), Value::Text(format!("user {index}"))),
    ]
    .into();
    (user, vec![Op::Insert { collection: collection.clone(), row }])
}

/// A pool with the settings of some flags over a database of the schema of the burst, with the transaction limit of
/// those settings.
struct Server {
    settings: ServerCodeSettings,
    pool: Arc<Pool>,
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

impl Server {
    /// The server of `bundle` of the package `burst` with the settings of `flags`.
    fn start(flags: &ServerCodeFlags, bundle: Bundle) -> Server {
        let settings = flags.settings().unwrap_or_else(|error| panic!("the server code settings: {error}"));
        let schema = Schema::from_compiled(&package(), SCHEMA).unwrap_or_else(|error| panic!("the schema: {error}"));
        let pool = Pool::start(bundle, Arc::new(schema.clone()), settings.pool()).unwrap_or_else(|error| panic!("the pool: {error}"));
        let dir = ferrobase_testlog::private_tempdir();
        let options = Options { durability: Durability::Off, hook_limits: settings.hooks(), ..Options::default() };
        let mut ddl = Vec::new();
        for name in schema.collections.keys() {
            ddl.extend(ferrobase_migrate::create_statements(&schema, &name.table()).unwrap_or_else(|error| panic!("the DDL: {error}")));
        }
        let ddl = ddl.join("\n");
        let db = Database::open(&dir.path().join("data"), schema, options).unwrap_or_else(|error| panic!("the database: {error}"));
        match db.with_writer(move |conn| conn.execute_batch(&ddl)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => panic!("the tables: {error}"),
            Err(error) => panic!("the writer: {error}"),
        }
        let db = Arc::new(db);
        pool.attach(db.clone());
        Server { settings, pool, db, _dir: dir }
    }
}

/// Runs the burst `burst` on the real clock and gives its outcome.
///
/// # Panics
///
/// A step of the set-up fails, a write fails, or no `after` run ends in `HANG_GUARD` before they are all done (with the
/// counts of the pool).
pub fn run_burst(burst: &Burst) -> BurstOutcome {
    let Server { settings, pool, db, _dir } = Server::start(&burst.flags, burst.bundle.clone());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|error| panic!("the runtime: {error}"));
    let after = {
        let _entered = runtime.enter();
        Jobs::start(pool.clone(), db.clone(), JobSettings::for_after(pool.settings()))
            .unwrap_or_else(|error| panic!("the after runner: {error:?}"))
    };
    let limits = limits_of(&settings);
    let done = Arc::new(AtomicBool::new(false));
    let (probe_pool, probe_done) = (pool.clone(), done.clone());
    let probes = ferrobase_log::spawn_on(runtime.handle(), async move {
        let mut taken = Vec::new();
        while !probe_done.load(Ordering::SeqCst) || taken.len() < MIN_PROBES {
            let index = taken.len();
            taken.push(probe(&probe_pool, limits, index).await);
        }
        taken
    });
    let collection = CollectionName::parse("burst/users").unwrap_or_else(|error| panic!("the collection: {error}"));
    let cpu_before = cpu_seconds();
    let began = Instant::now();
    std::thread::scope(|scope| {
        let writers = burst.writers.max(1);
        for writer in 0..writers {
            let (db, collection) = (&db, &collection);
            ferrobase_log::spawn_scoped(scope, move || {
                for index in (writer..burst.users).step_by(writers) {
                    let (user, ops) = create(collection, index);
                    let origin = Origin::client(format!("burst-{index}"), user.clone());
                    if let Err(error) = db.write_keyed_with(&Authority::User(user), origin, None, ops, None) {
                        panic!("the write of user {index}: {error}");
                    }
                }
            });
        }
    });
    // A guard on progress, not on the whole time: a large burst with no idle runtime takes longer than one guard.
    runtime.block_on(async {
        let mut idle = std::pin::pin!(after.idle());
        let mut ended = after.ended();
        while tokio::time::timeout(HANG_GUARD, &mut idle).await.is_err() {
            let now = after.ended();
            if now == ended {
                panic!("no after run ended in {HANG_GUARD:?}; counts {:?}", pool.counts());
            }
            ended = now;
        }
    });
    let settle_ms = began.elapsed().as_millis();
    let cpu_s = cpu_seconds() - cpu_before;
    done.store(true, Ordering::SeqCst);
    let taken = runtime.block_on(async {
        match tokio::time::timeout(HANG_GUARD, probes).await {
            Ok(Ok(taken)) => taken,
            Ok(Err(error)) => panic!("the probe task ended: {error}"),
            Err(_) => panic!("the probes did not end in {HANG_GUARD:?}"),
        }
    });
    let mut statuses = BTreeMap::new();
    for (status, _) in &taken {
        *statuses.entry(*status).or_insert(0) += 1;
    }
    let mut times: Vec<Duration> = taken.iter().map(|(_, time)| *time).collect();
    times.sort_unstable();
    let ms = |time: Option<&Duration>| time.map_or(0.0, |time| time.as_secs_f64() * 1000.0);
    let probe_ms = (ms(times.get(times.len() / 2)), ms(times.last()));
    let (failed, failed_attempts) = after.after_failures();
    BurstOutcome {
        ok_runs: kv_counter(&db),
        failed,
        failed_attempts,
        abandoned: pool.counts().abandoned,
        probes: statuses,
        probe_ms,
        settle_ms,
        cpu_s,
    }
}

/// The functions of the bundle of the burst of transactions: each load runs their definitions (about 600 KB of text),
/// as the bundle of the report of G107.
pub const TX_PARTS: usize = 4500;

/// One burst of transactions: `calls` calls of `POST /tx` at one time, on a pool with the settings of `flags`.
pub struct TxBurst {
    pub calls: usize,
    pub flags: ServerCodeFlags,
}

/// What a burst of transactions did: the count of each status of `POST /tx` (200; 409 `transaction_closed`; 408
/// `hook_timeout`; 500 any other error), the KV counter `n` after the calls, and the abandoned threads.
#[derive(Debug)]
pub struct TxOutcome {
    pub statuses: BTreeMap<u16, usize>,
    pub counter: i64,
    pub abandoned: usize,
}

/// The code of the burst of transactions: `TX_PARTS` functions that each load defines, the public route `POST /tx`,
/// which adds 1 to the KV key `n` in one `db.transaction` and maps a refusal to a status (ruling R20).
fn tx_code() -> String {
    let mut code = String::from("import { routes, kv } from 'ferrobase:server'\nconst parts = {}\n");
    for index in 0..TX_PARTS {
        code.push_str(&format!(
            "parts.p{index} = () => {{ const list = [{index}, {}, {}]; return list.map(x => x * {index}).filter(x => x > {index}).join('-{index}') }}\n",
            index + 1,
            index + 2
        ));
    }
    code.push_str(
        "routes.post('/tx', async (_request, ctx) => {
    try {
        await ctx.admin.db.transaction(async () => { const n = (await kv.get('n')) ?? 0; await kv.set('n', n + 1) })
        return new Response(String(Object.keys(parts).length))
    } catch (error) {
        const code = error?.code
        return new Response(code ?? 'error', { status: code === 'transaction_closed' ? 409 : code === 'hook_timeout' ? 408 : 500 })
    }
}, { public: true })
",
    );
    code
}

/// One call of `POST /tx`: its status.
async fn tx_call(pool: &Arc<Pool>, limits: RouteLimits, index: usize) -> u16 {
    let matched = match pool.find_route("burst", "POST", "/tx") {
        RouteLookup::Found(found) => found,
        other => panic!("POST /tx of burst finds no route: {other:?}"),
    };
    let request = RouteRequest {
        matched,
        method: "POST".to_string(),
        url: "https://burst.test/tx".to_string(),
        headers: Vec::new(),
        caller: None,
        client: None,
        body: None,
        request_id: format!("burst-tx-{index}"),
        session_slot: None,
    };
    match pool.route(request, limits).await {
        RouteResponse::Head { status, .. } | RouteResponse::Error { status, .. } => status,
    }
}

/// Runs the burst of transactions `burst` on the real clock and gives its outcome.
///
/// # Panics
///
/// A step of the set-up fails, the calls do not end in `HANG_GUARD`, or the KV counter cannot be read.
pub fn run_tx_burst(burst: &TxBurst) -> TxOutcome {
    let Server { settings, pool, db, _dir } = Server::start(&burst.flags, Bundle::single(package(), tx_code(), None, "tx-burst"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|error| panic!("the runtime: {error}"));
    let limits = limits_of(&settings);
    let taken = runtime.block_on(async {
        let calls = (0..burst.calls).map(|index| tx_call(&pool, limits, index));
        match tokio::time::timeout(HANG_GUARD, futures_util::future::join_all(calls)).await {
            Ok(taken) => taken,
            Err(_) => panic!("the calls of POST /tx did not end in {HANG_GUARD:?}"),
        }
    });
    let mut statuses = BTreeMap::new();
    for status in taken {
        *statuses.entry(status).or_insert(0) += 1;
    }
    TxOutcome { statuses, counter: kv_counter(&db), abandoned: pool.counts().abandoned }
}

/// The KV counter `n` of the package `burst`: 0 when no call set it.
///
/// # Panics
///
/// The counter cannot be read or is not a number.
fn kv_counter(db: &Database) -> i64 {
    let counter = db
        .read_for_tests(|conn| {
            let mut statement = conn.prepare("SELECT value FROM _kv WHERE package = 'burst' AND key = 'n'")?;
            let values: Vec<String> = statement.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
            Ok(values.into_iter().next())
        })
        .unwrap_or_else(|error| panic!("the read of the KV counter: {error}"));
    counter.map_or(0, |text| text.parse().unwrap_or_else(|error| panic!("the KV counter {text}: {error}")))
}
