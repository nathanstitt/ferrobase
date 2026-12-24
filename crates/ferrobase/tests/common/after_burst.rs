//! The real-clock burst of `after` hooks of G105: a database whose commits go to a pool with the binary's defaults, a
//! burst of creates that each fire two empty `after` hooks, and probes of a public route while the runs drain.
//!
//! No `#[test]` calls `run_burst`: its numbers depend on the speed of the machine, so it runs only as the example of
//! the measurements (ruling 5 of the plan of G105). The cargo form of the bar is the deterministic test
//! `a_route_starts_before_queued_after_loads_and_no_run_is_lost` of `ferrobase-js`. The example compiles this file
//! with `#[path]`, so it uses only crates that the example reaches: no `crate::common`.
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ferrobase::ServerCodeFlags;
use ferrobase_data::{Authority, CollectionName, Database, Durability, Op, Options, Origin, PackageName, Schema, User, Value};
use ferrobase_js::{Bundle, Pool, RouteLimits, RouteLookup, RouteRequest, RouteResponse};
use ferrobase_sync::test_support::HANG_GUARD;

/// The size of the text of the bundle, at least: the functions that pad it are never called, as in `tinyBig` of the
/// report of the slow hooks.
pub const PAD_BYTES: usize = 450_000;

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

/// One burst: `users` creates of one row each, from `writers` threads, on a pool with the settings of `flags`.
pub struct Burst {
    pub users: usize,
    pub writers: usize,
    pub flags: ServerCodeFlags,
}

/// What a burst did. `probes` counts the statuses of the route probes; `probe_ms` is the median and the largest time
/// of one probe; `settle_ms` is the time from the first write to the settle of the pool; `cpu_s` is the user and
/// system time of the process in the burst. A test asserts only the counts.
#[derive(Debug)]
pub struct BurstOutcome {
    pub failed: usize,
    pub lost: usize,
    pub dropped: usize,
    pub abandoned: usize,
    pub probes: BTreeMap<u16, usize>,
    pub probe_ms: (u128, u128),
    pub settle_ms: u128,
    pub cpu_s: f64,
}

/// The package of the burst.
fn package() -> PackageName {
    PackageName::parse("burst").unwrap_or_else(|error| panic!("the package name: {error}"))
}

/// The code of the burst: two empty `after` hooks of a create of `burst/users`, the public route `GET /ping`, and
/// functions that no one calls until the text has `PAD_BYTES`.
fn code() -> String {
    let mut code = String::from(
        "import { hooks, routes } from 'ferrobase:server'
hooks.after('burst/users', 'create', async () => {})
hooks.after('burst/users', 'create', async () => {})
routes.get('/ping', () => Response.json({ ok: true }), { public: true })
",
    );
    let pad = "x".repeat(96);
    let mut index = 0;
    while code.len() < PAD_BYTES {
        code.push_str(&format!("function pad{index}() {{ return '{pad}' }}\n"));
        index += 1;
    }
    code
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

/// One probe of `GET /ping`: its status and its time.
async fn probe(pool: &Arc<Pool>, limits: RouteLimits) -> (u16, Duration) {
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
        request_id: "burst-probe".to_string(),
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

/// Runs the burst `burst` on the real clock and gives its outcome.
///
/// # Panics
///
/// A step of the set-up fails, a write fails, or the pool does not settle in `HANG_GUARD` (with its counts).
pub fn run_burst(burst: &Burst) -> BurstOutcome {
    let settings = burst.flags.settings().unwrap_or_else(|error| panic!("the server code settings: {error}"));
    let events = ferrobase_testlog::Capturing::start();
    let schema = Schema::from_compiled(&package(), SCHEMA).unwrap_or_else(|error| panic!("the schema: {error}"));
    let bundle = Bundle::single(package(), code(), None, "after-burst");
    let pool = Pool::start(bundle, Arc::new(schema.clone()), settings.pool_of(&[])).unwrap_or_else(|error| panic!("the pool: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_limits: settings.hooks(),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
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
    let dispatch = events.dispatch().clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap_or_else(|error| panic!("the runtime: {error}"));
    let limits = RouteLimits { call: settings.call_limit, stream_call: settings.route_stream_limit, wait: settings.route_wait };
    let done = Arc::new(AtomicBool::new(false));
    let (probe_pool, probe_done) = (pool.clone(), done.clone());
    let probes = ferrobase_log::spawn_on(runtime.handle(), async move {
        let mut taken = Vec::new();
        while !probe_done.load(Ordering::SeqCst) || taken.len() < MIN_PROBES {
            taken.push(probe(&probe_pool, limits).await);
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
    runtime.block_on(async {
        if tokio::time::timeout(HANG_GUARD, pool.settled()).await.is_err() {
            panic!("the after runs did not settle in {HANG_GUARD:?}; counts {:?}", pool.counts());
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
    let mut times: Vec<u128> = taken.iter().map(|(_, time)| time.as_millis()).collect();
    times.sort_unstable();
    let probe_ms = (times.get(times.len() / 2).copied().unwrap_or(0), times.last().copied().unwrap_or(0));
    let runs = |event: &ferrobase_testlog::Event| match event.field("runs").map(str::parse::<usize>) {
        Some(Ok(runs)) => runs,
        _ => panic!("an after_hook_dropped event with no count of runs: {event:?}"),
    };
    BurstOutcome {
        failed: events.named("after_hook_failed").len(),
        lost: events.named("after_hook_lost").len(),
        dropped: events.named("after_hook_dropped").iter().map(runs).sum(),
        abandoned: pool.counts().abandoned,
        probes: statuses,
        probe_ms,
        settle_ms,
        cpu_s,
    }
}
