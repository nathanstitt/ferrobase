//! The seed source in each runtime (plan 4d, Task 2): `Date`, `newId()`, `Math.random()` and `crypto.getRandomValues()` of
//! a pool with `PoolSettings::seed` read the seed source of the pool, and a pool with none is as before.
//!
//! Test rules: no sleep, no poll, no time bound (`HANG_GUARD` is a failure path only), no random test input. The
//! seed's random source is a fixed ChaCha20, which is the feature under test.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;

use ferrobase_data::seed::{SEED_EPOCH_MS, SeedSource};
use ferrobase_data::{
    Clock, Database, Durability, HookReply, HookSession, Options, PackageAccess, PackageName, Peers, Schema, SystemClock, TestClock, Value,
};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, Pool, PoolSettings, TokenKey};
use support::{MemoryTx, before_create, far, note, pool_with, shared_settings, tokio_runtime};

/// The job `probe` of `notes`: the five reads of the five natives, in a fixed order.
const PROBE: &str = "import { newId } from 'ferrobase:server'
jobs.define('probe', () => [Date.now(), newId(), Math.random(), Array.from(crypto.getRandomValues(new Uint8Array(4))), new Date().getTime()])
";

/// The settings of a seeded pool.
fn seeded() -> PoolSettings {
    PoolSettings { seed: Some(Arc::new(SeedSource::new(SEED_EPOCH_MS, "test"))), ..shared_settings(1, 2) }
}

/// The answer of `probe` of `pool` as JSON values.
fn probe(pool: &Arc<Pool>) -> Vec<serde_json::Value> {
    let runtime = tokio_runtime();
    match runtime.block_on(pool.run_for_tests("probe", "null")) {
        Ok(text) => match serde_json::from_str::<Vec<serde_json::Value>>(&text) {
            Ok(values) => values,
            Err(error) => panic!("the answer is not a list: {text}: {error}"),
        },
        Err(error) => panic!("the probe failed: {error:?}"),
    }
}

/// Q2 (fact B2): a replacement of `Math.random` by `Object.defineProperty` is what a module and a call see.
#[test]
fn math_random_can_be_replaced() {
    let pool = pool_with(
        "const loaded = Math.random()
Object.defineProperty(Math, 'random', { value: () => 0.25, writable: true, configurable: true })
jobs.define('read', () => [loaded !== 0.25, Math.random()])
",
        shared_settings(1, 2),
    );
    let runtime = tokio_runtime();
    assert_eq!(runtime.block_on(pool.run_for_tests("read", "null")), Ok("[true,0.25]".to_string()));
}

/// J1: a seeded pool gives fixed values, the same in two pools.
#[test]
fn a_seeded_pool_gives_fixed_values() {
    let first = probe(&pool_with(PROBE, seeded()));
    let second = probe(&pool_with(PROBE, seeded()));
    assert_eq!(first, second);
    assert_eq!(first.len(), 5);
    assert_eq!(first[0], serde_json::json!(1_767_225_600_001_i64));
    let id = first[1].as_str().unwrap_or_default();
    assert!(id.starts_with("01KDVDNA02"), "{id}");
    let random = first[2].as_f64().unwrap_or(-1.0);
    assert!((0.0..1.0).contains(&random), "{random}");
    assert_eq!(first[3].as_array().map(Vec::len), Some(4));
    assert_eq!(first[4], serde_json::json!(1_767_225_600_003_i64));
}

/// J2: a pool with no seed reads the system, as before; this is the twin of J1.
#[test]
fn a_pool_with_no_seed_is_unchanged() {
    let before = SystemClock.now_ms();
    let values = probe(&pool_with(PROBE, PoolSettings { seed: None, ..shared_settings(1, 2) }));
    let now = values[0].as_i64().unwrap_or(0);
    assert!(now >= before, "{now} < {before}");
    assert_ne!(now, 1_767_225_600_001_i64);
    let id = values[1].as_str().unwrap_or_default();
    assert!(!id.starts_with("01KDVDNA"), "{id}");
    assert!(values[4].as_i64().unwrap_or(0) >= before);
}

/// J3: a value read while a module loads is the system value, not a seed value: the number of loads of a run is not fixed.
#[test]
fn a_load_reads_no_seed_value() {
    let before = SystemClock.now_ms();
    let pool = pool_with("const loadedAt = Date.now()\njobs.define('probe', () => [loadedAt, Date.now()])\n", seeded());
    let runtime = tokio_runtime();
    let text = match runtime.block_on(pool.run_for_tests("probe", "null")) {
        Ok(text) => text,
        Err(error) => panic!("the probe failed: {error:?}"),
    };
    let values: Vec<i64> = serde_json::from_str(&text).unwrap_or_default();
    assert_eq!(values.len(), 2, "{text}");
    assert!(values[0] >= before, "{} < {before}", values[0]);
    assert_eq!(values[1], 1_767_225_600_001_i64);
}

/// The title that the `before` create hook of the bundle gives to a note, as a lease calls it.
fn hook_title(settings: PoolSettings) -> String {
    let pool = pool_with("hooks.before('notes/notes', 'create', ({ record }) => { record.title = String(Date.now()) })\n", settings);
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
    match lease.call(before_create(note("n", "x")), &mut MemoryTx::default(), far()) {
        Ok(HookReply::Record(record)) => match record.get("title") {
            Some(Value::Text(title)) => title.clone(),
            other => panic!("no title: {other:?}"),
        },
        other => panic!("the hook did not give a record: {other:?}"),
    }
}

/// J4: a hook on a write runtime reads the seed clock too; the twin with no seed reads the system.
#[test]
fn a_hook_on_a_write_runtime_reads_the_seed_clock() {
    let seeded = hook_title(PoolSettings { seed: Some(Arc::new(SeedSource::new(SEED_EPOCH_MS, "test"))), ..support::pool_settings(1) });
    assert_eq!(seeded, "1767225600001");
    let before = SystemClock.now_ms();
    let plain = hook_title(support::pool_settings(1));
    assert!(plain.parse::<i64>().unwrap_or(0) >= before, "{plain} < {before}");
}

const DRAW: &str = "import { jobs, newId } from 'ferrobase:server'
jobs.define('draw', () => [Math.random(), newId().slice(10)])
";

/// A seeded pool of the packages `notes` and `crm`, both with the job `draw`.
fn two_package_pool() -> Arc<Pool> {
    let name = |text: &str| PackageName::parse(text).unwrap_or_else(|error| panic!("{text}: {error:?}"));
    let none = Peers::default();
    let access = PackageAccess::new([(name("notes"), none.clone()), (name("crm"), none)].into());
    let packages = ["notes", "crm"];
    let bundle = Bundle {
        modules: packages
            .iter()
            .map(|package| BundleModule { name: format!("server/{package}.js"), code: DRAW.to_string(), map: None })
            .collect(),
        packages: packages.iter().map(|package| BundlePackage { package: name(package), entry: format!("server/{package}.js") }).collect(),
        access,
        grants: Default::default(),
        build_id: "seed-runtime".to_string(),
        step_modules: Default::default(),
    };
    match Pool::start_with_timer(bundle, Arc::new(support::pool_schema()), seeded(), support::TestTimer::held()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    }
}

/// The answer of `draw` of the package `package`.
fn draw(pool: &Arc<Pool>, package: &str) -> String {
    let package = PackageName::parse(package).unwrap_or_else(|error| panic!("{package}: {error:?}"));
    match tokio_runtime().block_on(pool.run_package_for_tests(&package, "draw", "null")) {
        Ok(text) => text,
        Err(error) => panic!("the draw failed: {error:?}"),
    }
}

/// The stream of a call is the package of the call (ruling 3 and 34): two packages draw different values, and the draws
/// of one package do not move the draws of the other.
#[test]
fn each_package_draws_from_its_own_stream() {
    let first = two_package_pool();
    let (notes, crm) = (draw(&first, "notes"), draw(&first, "crm"));
    assert_ne!(notes, crm);
    // The other order, in a new pool of the same seed: each package still gets its own first draw.
    let second = two_package_pool();
    let (crm_again, notes_again) = (draw(&second, "crm"), draw(&second, "notes"));
    assert_eq!(notes, notes_again);
    assert_eq!(crm, crm_again);
}

/// A token key of fixed bytes: only the issue of a code needs a key to exist.
struct FixedKey;

impl TokenKey for FixedKey {
    fn token_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok([1; 32])
    }

    fn code_mac(&self, _parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok([2; 32])
    }
}

/// The id and the code that one seeded pool issues (ten digits, so that two equal codes are not a chance).
fn issued_code() -> String {
    let schema = support::pool_schema();
    let code = "import { jobs, codes } from 'ferrobase:server'
jobs.define('issue', async () => codes.issue({ purpose: 'login', subject: 'u', ttl: 60000, digits: 10 }))
";
    let timer = support::TestTimer::held();
    let pool = match Pool::start_with_timer(support::bundle(code), Arc::new(support::pool_schema()), seeded(), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap_or_else(|error| panic!("no directory: {error}"));
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer,
        clock: Arc::new(TestClock::at(SEED_EPOCH_MS)),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), Schema::clone(&schema), options).unwrap_or_else(|error| panic!("{error:?}"));
    let ddl = data_support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl))
        .unwrap_or_else(|error| panic!("{error:?}"))
        .unwrap_or_else(|error| panic!("{error:?}"));
    pool.attach(Arc::new(db));
    pool.attach_token_key(Arc::new(FixedKey));
    match tokio_runtime().block_on(pool.run_for_tests("issue", "null")) {
        Ok(text) => text,
        Err(error) => panic!("the issue failed: {error:?}"),
    }
}

/// A code protects an account, so it stays random in a seeded pool by design (a seed's streams are public): two runs of
/// the same seed issue different codes.
#[test]
fn a_code_of_a_seeded_pool_is_not_seeded() {
    let (first, second) = (issued_code(), issued_code());
    assert!(first.contains("code"), "{first}");
    assert_ne!(first, second);
}
