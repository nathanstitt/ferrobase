//! The memory of one call (G125): the memory limit of a runtime is its size after the load of the bundle and after each
//! call, plus the call memory. A runtime that keeps more than a quarter of the call memory of data is retired.
//!
//! Test rules: no assertion on elapsed time, no sleep. The pools run on a held timer. The sizes are far from each limit
//! that a case names, so that they hold on Linux and on macOS.
use crate::support;

use std::sync::Arc;

use ferrobase_data::seed::{SEED_EPOCH_MS, SeedSource};
use ferrobase_data::{HookError, PackageName};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, Pool, PoolSettings};
use support::{
    CALL_MEMORY, CallUntil, Events, HOUR, MemoryTx, RoutePool, TestTimer, before_at, collect_events, far, job_result, note, pool_schema,
    pool_settings, pool_with, shared_settings, spawn_job, tokio_runtime_with,
};

const MIB: usize = 1024 * 1024;

/// A bundle of the packages `packages` (a name and the code of its entry), with the chunks `chunks` (a module name and
/// its code).
fn packages(packages: &[(&str, &str)], chunks: &[(&str, &str)]) -> Bundle {
    let names: Vec<PackageName> = packages.iter().map(|(name, _)| PackageName::parse(name).unwrap()).collect();
    let entries = names.iter().zip(packages).map(|(name, (_, code))| (ferrobase_js::module_of(name), *code));
    let modules = entries
        .chain(chunks.iter().map(|(name, code)| ((*name).to_string(), *code)))
        .map(|(name, code)| BundleModule { name, code: code.to_string(), map: None })
        .collect();
    Bundle {
        modules,
        packages: names.iter().map(|name| BundlePackage { package: name.clone(), entry: ferrobase_js::module_of(name) }).collect(),
        access: ferrobase_data::PackageAccess::new(names.iter().map(|name| (name.clone(), Default::default())).collect()),
        grants: ferrobase_data::PackageGrants::app_code(names.clone()),
        build_id: "call-memory".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    }
}

/// A pool of `bundle` on a held timer, and its log.
fn start(bundle: Bundle, settings: PoolSettings) -> (Arc<Pool>, tokio::runtime::Runtime, Events) {
    let events = collect_events();
    let pool = Pool::start_with_timer(bundle, Arc::new(pool_schema()), settings, TestTimer::held())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let runtime = tokio_runtime_with(&events);
    (pool, runtime, events)
}

/// The number in the field `name` of `event`.
fn number(event: &ferrobase_testlog::Event, name: &str) -> usize {
    event.field(name).and_then(|value| value.parse().ok()).unwrap_or_else(|| panic!("no number {name} in {event:?}"))
}

/// Each event `runtime_retired_memory`: the used size is above the loaded size plus the cap, and never above that plus
/// the call memory, which is the limit of the call.
fn assert_retired_at_the_cap(events: &Events) {
    let retired = events.named("runtime_retired_memory");
    assert!(!retired.is_empty(), "no runtime_retired_memory");
    for event in retired {
        let (used, loaded, cap) = (number(&event, "used"), number(&event, "loaded"), number(&event, "cap"));
        assert_eq!(cap, CALL_MEMORY / 4);
        assert!(used > loaded + cap, "used {used}, loaded {loaded}, cap {cap}");
        assert!(used <= loaded + cap + CALL_MEMORY, "used {used}, loaded {loaded}, cap {cap}");
    }
}

/// Package B is about 4.9 MiB of code, as the core of TinyCld is (measured on macOS before G125: a route call that does
/// nothing took 1,117 KiB with the engine alone and 6,106 KiB with TinyCld core). Package A reads 12 MiB of the 16 MiB of
/// its call: with the code of B in the limit, that does not fit.
#[test]
fn a_large_module_of_package_b_does_not_lower_the_rows_of_package_a() {
    let reads = "import { jobs } from 'ferrobase:server'
jobs.define('read', () => { const rows = []; for (let i = 0; i < 12; i++) rows.push('r'.repeat(1 << 20)); return rows.length })
";
    let filler = "x".repeat(1000);
    let large: String = (0..5000).map(|i| format!("export const f{i} = () => '{filler}{i}'\n")).collect();
    let (pool, runtime, events) = start(packages(&[("notes", reads), ("crm", &large)], &[]), shared_settings(1, 1));
    let read = spawn_job(&runtime, &pool, "read", HOUR);
    assert_eq!(job_result(&read, "the read"), Ok("12".to_string()));
    let loaded = events.named("runtime_memory_loaded");
    let first = loaded.first().unwrap_or_else(|| panic!("no runtime_memory_loaded"));
    assert_eq!(number(first, "packages"), 2);
    assert!(number(first, "bytes") > 9 * MIB / 2, "{first:?}");
}

/// A place of a thread holds the loaded size of a runtime, the growth cap and the call memory. A thread of 4 times the
/// call memory and the cap, with a bundle of about 11 MiB, has room for 2 runtimes. Route calls take at most half of
/// them (Task 11), so a route call and a job fill the thread, and a second job waits. A raised call that needs more
/// places than the thread has runs alone.
#[test]
fn a_place_of_a_thread_holds_the_loaded_size_and_the_growth_cap() {
    let settings =
        PoolSettings { idle_runtimes: 0, shared_thread_memory_bytes: 4 * (CALL_MEMORY + CALL_MEMORY / 4), ..shared_settings(1, 4) };
    // Each package has the body, so the bundle holds it two times.
    let body = "const big = 'b'.repeat(9 << 19)\n";
    let routes = RoutePool::start_with(&[("notes", Some(3 * CALL_MEMORY)), ("crm", None)], settings, body);
    let call = routes.spawn_route("crm", "/big/a");
    routes.pool.wait_for_counts(|counts| counts.shared_calls == 1);
    let jobs: Vec<_> = (0..2).map(|_| spawn_job(&routes.runtime, &routes.pool, "hold", HOUR)).collect();
    routes.pool.wait_for_counts(|counts| counts.shared_calls + counts.waiting_calls == 3 && counts.shared_calls >= 2);
    assert_eq!((routes.pool.counts().shared_calls, routes.pool.counts().waiting_calls), (2, 1));
    let raised = routes.spawn_route("notes", "/big/raised");
    for gate in ["a", "job", "raised"] {
        routes.pool.open_for_tests(gate);
    }
    for call in [call, raised] {
        assert_eq!(routes.status(call), 200);
    }
    for job in &jobs {
        assert_eq!(job_result(job, "a held job"), Ok("\"held\"".to_string()));
    }
}

/// Each chunk that a call loads moves the loaded size, so that data can follow it. That rise is at most one call memory
/// above the first loaded size: 8 chunks with 3 MiB of data each pass it at the sixth call.
#[test]
fn a_runtime_whose_chunks_raise_the_loaded_size_past_one_call_memory_is_retired() {
    let imports: String = (0..8).map(|i| format!("() => import('./notes_c{i}.js'),\n")).collect();
    let code = format!(
        "import {{ routes }} from 'ferrobase:server'
const chunks = [
{imports}]
const kept = []
let calls = 0
routes.get('/chunk', async () => {{
    await chunks[calls++]()
    kept.push('d'.repeat(3 << 20))
    return new Response(null, {{ status: 200 + calls }})
}}, {{ public: true }})
"
    );
    let names: Vec<String> = (0..8).map(|i| format!("server/notes_c{i}.js")).collect();
    let chunks: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "export const part = 1\n")).collect();
    let settings = PoolSettings { idle_runtimes: 1, ..shared_settings(1, 2) };
    let (pool, runtime, events) = start(packages(&[("notes", &code)], &chunks), settings);
    let routes = RoutePool { pool, runtime, events };
    let statuses: Vec<u16> = (0..7).map(|_| routes.status(routes.spawn_route("notes", "/chunk"))).collect();
    assert_eq!(statuses, [201, 202, 203, 204, 205, 206, 201]);
    assert_eq!(routes.events.named("runtime_retired_memory").len(), 1);
}

/// The server code of all packages can be larger than the memory of one call (G148): the load has its own limit.
#[test]
fn a_load_above_the_call_memory_starts() {
    let code = "import { jobs } from 'ferrobase:server'
const code = 'c'.repeat(24 << 20)
jobs.define('length', () => code.length)
";
    let (pool, runtime, events) = start(packages(&[("notes", code)], &[]), shared_settings(1, 1));
    assert_eq!(job_result(&spawn_job(&runtime, &pool, "length", HOUR), "length"), Ok((24 * MIB).to_string()));
    let loaded = events.named("runtime_memory_loaded");
    let first = loaded.first().unwrap_or_else(|| panic!("no runtime_memory_loaded"));
    assert!(number(first, "bytes") > CALL_MEMORY, "{first:?}");
}

#[test]
fn a_load_above_the_most_loaded_size_is_refused_and_names_the_key() {
    let code = "const code = 'c'.repeat(72 << 20)\n";
    let settings = shared_settings(1, 1);
    let started = Pool::start_with_timer(packages(&[("notes", code)], &[]), Arc::new(pool_schema()), settings, TestTimer::held());
    let error = started.err().map_or_else(|| panic!("the pool started"), |error| error.to_string());
    assert!(error.contains("serverCode.loadedMemoryMaxMb") && error.contains("--loaded-memory-max-mb"), "{error}");
    assert!(error.contains("shard.org.loadedMemoryMaxMb"), "the key of an org of a shard: {error}");
}

#[test]
fn a_kept_runtime_that_ran_out_of_memory_is_not_used_again() {
    let code = "import { jobs } from 'ferrobase:server'
let calls = 0
jobs.define('count', () => ++calls)
jobs.define('many', () => { const a = []; for (;;) a.push({ i: a.length }) })
";
    let settings = PoolSettings { idle_runtimes: 1, ..shared_settings(1, 2) };
    let (pool, runtime, _events) = start(packages(&[("notes", code)], &[]), settings);
    let run = |name: &str| job_result(&spawn_job(&runtime, &pool, name, HOUR), name);
    assert_eq!(run("count"), Ok("1".to_string()));
    assert_eq!(run("count"), Ok("2".to_string()));
    assert_eq!(run("many"), Err(ferrobase_js::CallError::OutOfMemory));
    assert_eq!(run("count"), Ok("1".to_string()));
}

/// The loaded size of a runtime of a package whose seed chunk is `chunk`, in a pool with `seed`.
fn loaded_size(chunk: &str, seed: Option<Arc<SeedSource>>) -> usize {
    let entry = "import { __registerSeed } from 'ferrobase:server'
__registerSeed(() => import('./notes_s.js'))
";
    let settings = PoolSettings { seed, ..shared_settings(1, 1) };
    let (_pool, _runtime, events) = start(packages(&[("notes", entry)], &[("server/notes_s.js", chunk)]), settings);
    let loaded = events.named("runtime_memory_loaded");
    number(loaded.first().unwrap_or_else(|| panic!("no runtime_memory_loaded")), "bytes")
}

#[test]
fn the_loaded_size_of_a_runtime_does_not_count_the_seed_imports() {
    let small = "export default async () => {}\n".to_string();
    let large = format!("const big = '{}'\nexport default async () => {{ big.length }}\n", "x".repeat(2 * MIB));
    let grows = loaded_size(&large, None).saturating_sub(loaded_size(&small, None));
    assert!(grows < MIB / 4, "a runtime with no seed run holds the seed: {grows} bytes more");
    // The twin: the measure sees the seed when it loads.
    let seeded = || Some(Arc::new(SeedSource::new(SEED_EPOCH_MS, "test")));
    let grows = loaded_size(&large, seeded()).saturating_sub(loaded_size(&small, seeded()));
    assert!(grows > MIB, "a seeded runtime does not hold the seed: {grows} bytes more");
}

#[test]
fn a_runtime_that_keeps_data_in_globals_is_retired_at_the_growth_cap() {
    let code = "import { jobs } from 'ferrobase:server'
const kept = []
jobs.define('keep', () => { kept.push('x'.repeat(1 << 20)); return kept.length })
";
    let settings = PoolSettings { idle_runtimes: 1, ..shared_settings(1, 2) };
    let (pool, runtime, events) = start(packages(&[("notes", code)], &[]), settings);
    let lengths: Vec<String> =
        (0..5).map(|_| job_result(&spawn_job(&runtime, &pool, "keep", HOUR), "keep").unwrap_or_else(|error| panic!("{error:?}"))).collect();
    // 4 MiB of kept data and its headers are above the cap of 4 MiB: the fifth call has a new runtime.
    assert_eq!(lengths, ["1", "2", "3", "4", "1"]);
    assert_retired_at_the_cap(&events);
}

#[test]
fn a_write_runtime_that_keeps_data_in_globals_is_made_again_at_the_growth_cap() {
    let events = collect_events();
    let settings = PoolSettings {
        runtime: ferrobase_js::RuntimeSettings { memory_bytes: CALL_MEMORY, ..ferrobase_js::RuntimeSettings::default() },
        ..pool_settings(1)
    };
    let pool = pool_with(
        "const kept = []
hooks.before('notes/notes', 'create', () => { kept.push('x'.repeat(1 << 20)); throw rejectWith(String(kept.length), 'kept') })
",
        settings,
    );
    let lengths: Vec<String> = (0..5)
        .map(|_| {
            let mut session = pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
            match session.call_until(before_at(0, note("n", "x")), &mut MemoryTx::default(), far()) {
                Err(HookError::Rejected { reason, .. }) => reason,
                other => panic!("expected the rejection of the hook, got {other:?}"),
            }
        })
        .collect();
    assert_eq!(lengths, ["1", "2", "3", "4", "1"]);
    assert_eq!(pool.counts().write_recreations, 1);
    assert_retired_at_the_cap(&events);
}

#[test]
fn the_next_call_gets_its_full_call_memory_above_what_is_kept() {
    let code = "import { jobs } from 'ferrobase:server'
let kept = ''
jobs.define('keep', () => { kept = 'k'.repeat(3 << 20); return kept.length })
jobs.define('read', () => 'r'.repeat(14 << 20).length + kept.length)
";
    let settings = PoolSettings { idle_runtimes: 1, ..shared_settings(1, 2) };
    let (pool, runtime, _events) = start(packages(&[("notes", code)], &[]), settings);
    assert_eq!(job_result(&spawn_job(&runtime, &pool, "keep", HOUR), "keep"), Ok((3 * MIB).to_string()));
    assert_eq!(job_result(&spawn_job(&runtime, &pool, "read", HOUR), "read"), Ok((17 * MIB).to_string()));
}

#[test]
fn a_route_that_imports_a_6_mib_chunk_keeps_its_runtime() {
    // The code of the package is 2 MiB, so the runtime is above half of the call memory after the chunk.
    let code = "import { routes } from 'ferrobase:server'
const code = 'c'.repeat(2 << 20)
let calls = 0
routes.get('/chunk', async () => {
    calls++
    const chunk = await import('./notes_c.js')
    return new Response(null, { status: 200 + (chunk.data.length + code.length > 0 ? calls : 0) })
}, { public: true })
";
    let chunk = "export const data = 'y'.repeat(6 << 20)\n";
    let settings = PoolSettings { idle_runtimes: 1, ..shared_settings(1, 2) };
    let (pool, runtime, events) = start(packages(&[("notes", code)], &[("server/notes_c.js", chunk)]), settings);
    let routes = RoutePool { pool, runtime, events };
    let statuses: Vec<u16> = (0..3).map(|_| routes.status(routes.spawn_route("notes", "/chunk"))).collect();
    assert_eq!(statuses, [201, 202, 203], "the runtime was not kept");
    assert!(routes.events.named("runtime_retired_memory").is_empty());
}

#[test]
fn a_call_that_runs_out_of_memory_ends_with_out_of_memory() {
    let code = "import { jobs } from 'ferrobase:server'
jobs.define('many', () => { try { const a = []; for (;;) a.push({ i: a.length }) } catch { console.log('caught-ran'); return 'caught' } })
";
    let (pool, runtime, events) = start(packages(&[("notes", code)], &[]), shared_settings(1, 1));
    let many = spawn_job(&runtime, &pool, "many", HOUR);
    assert_eq!(job_result(&many, "many"), Err(ferrobase_js::CallError::OutOfMemory));
    assert!(events.named("caught-ran").is_empty(), "the catch ran at the memory limit");
}

#[test]
fn garbage_above_half_the_growth_cap_is_collected_and_the_runtime_is_kept() {
    // Each call leaves 3 MiB in a cycle, which only the GC frees: half of the cap of 4 MiB is 2 MiB.
    let code = "import { jobs } from 'ferrobase:server'
let calls = 0
jobs.define('garbage', () => { const a = { text: 'x'.repeat(3 << 20) }; a.self = a; return ++calls })
";
    let settings = PoolSettings { idle_runtimes: 1, ..shared_settings(1, 2) };
    let (pool, runtime, events) = start(packages(&[("notes", code)], &[]), settings);
    let counts: Vec<Result<String, ferrobase_js::CallError>> =
        (0..5).map(|_| job_result(&spawn_job(&runtime, &pool, "garbage", HOUR), "garbage")).collect();
    assert_eq!(counts, ["1", "2", "3", "4", "5"].map(|count| Ok(count.to_string())));
    assert!(events.named("runtime_retired_memory").is_empty());
}

/// A bundle whose load holds 12 MiB, and the settings of a call memory of 4 MiB (G149). QuickJS runs its own GC only
/// when its count passes 1.5 times its count after its last GC, here about 18 MiB: far past the limit of a call, which
/// is the loaded size plus 4 MiB. Each job makes 16 MiB of cycles, which only the GC frees, and calls `JSON.stringify`
/// for each one; `garbage` keeps none of them and `kept` keeps each one.
fn garbage_pool() -> (Arc<Pool>, tokio::runtime::Runtime, Events) {
    let code = "import { jobs } from 'ferrobase:server'
const base = 'b'.repeat(12 << 20)
const shapes = []
for (let i = 0; i < 1000; i++) shapes.push({ i })
const cycles = (keep) => {
    const kept = []
    for (let i = 0; i < 8192; i++) {
        const cycle = { text: 'g'.repeat(2048 + (i % 8)) }
        cycle.self = cycle
        if (keep) kept.push(cycle)
        JSON.stringify(i)
    }
    return base.length + shapes.length + kept.length
}
jobs.define('garbage', () => cycles(false))
jobs.define('kept', () => cycles(true))
";
    let settings = PoolSettings { shared_call_memory_bytes: 4 * MIB, shared_thread_memory_bytes: 64 * MIB, ..shared_settings(1, 1) };
    start(packages(&[("notes", code)], &[]), settings)
}

#[test]
fn a_call_whose_garbage_passes_the_call_memory_is_collected_and_ends() {
    let (pool, runtime, _events) = garbage_pool();
    let garbage = spawn_job(&runtime, &pool, "garbage", HOUR);
    assert_eq!(job_result(&garbage, "garbage"), Ok((12 * MIB + 1000).to_string()));
}

#[test]
fn a_call_whose_live_set_passes_the_call_memory_ends_out_of_memory() {
    let (pool, runtime, _events) = garbage_pool();
    let kept = spawn_job(&runtime, &pool, "kept", HOUR);
    assert_eq!(job_result(&kept, "kept"), Err(ferrobase_js::CallError::OutOfMemory));
}
