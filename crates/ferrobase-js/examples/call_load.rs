//! The cost of a runtime for each call on a shared thread (docs/specs/2026-12-06-js-runtime-3-design.md, section 21,
//! risk 10; Task 12C, Step 5). Not a test: it measures, and no test asserts its numbers.
//!
//! `call_load <module file> <count>` starts a shared runtime thread on the module (one place, 16 MiB for a call, a turn
//! limit of 1 h) and runs `count` calls of the first job of the bundle, one after the other, with no idle runtime and
//! then with one. A bundle with no job gets `jobs.define('call-load', () => {})`. Each bundle also gets one job that
//! waits at `__test.wait` (feature `test-support`), for the memory of a call that waits. It prints one line `RESULT`
//! with: the load average of the machine at the start and at the end; the median and the 99th percentile of the
//! microseconds from `begin` to `Ended` (no idle runtime, one idle runtime); the same through the pool, from
//! `Pool::place` to the result of `Place::run` (`place_*`: a pool with one shared thread of one place); the
//! `malloc_size` of one loaded call runtime that waits; and the resident memory of the process with 0, 128 and 512
//! calls that wait.
//!
//! Run it in a release build: `cargo run --release -p ferrobase-js --features test-support --example call_load --
//! <dir>/server/index.js 10000`. With a third argument `--empty-job` the calls run the added empty job, also when the
//! bundle has jobs: the load of the bundle with a call that does nothing (the jobs of a real app read their payload
//! and the database, which the measurement does not give them; plan 2, Task 8, Step 3b).
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use ferrobase_data::{Origin, PackageName, Schema, SystemTimer};
use ferrobase_js::{
    Bundle, CallEnd, CallEvent, CallStart, CallTarget, Class, Pool, PoolSettings, RegistrationKind, RuntimeKind, RuntimeSettings,
    RuntimeThread, TopCall, TopTarget,
};

/// The memory limit of the runtime of one call: 16 MiB.
const CALL_MEMORY: usize = 16 * 1024 * 1024;

/// The job that waits, which the example adds to each bundle.
const WAIT_JOB: &str = "\nimport { jobs as __callLoadJobs } from 'ferrobase:server'\n__callLoadJobs.define('call-load-wait', async () => { await __test.wait('w') })\n";

/// The job that the example adds to a bundle with no job.
const EMPTY_JOB: &str = "__callLoadJobs.define('call-load', () => {})\n";

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let (Some(path), Some(count)) = (arguments.get(1), arguments.get(2).and_then(|count| count.parse::<usize>().ok())) else {
        eprintln!("usage: call_load <module file> <count>");
        std::process::exit(2);
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("cannot read {path}: {error}");
            std::process::exit(2);
        }
    };
    let load_start = load_average();
    let mut code = format!("{text}{WAIT_JOB}");
    let (probe, raw) = start(&code, kind(1, 0));
    drop(probe);
    let empty_job = arguments.get(3).is_some_and(|argument| argument == "--empty-job");
    let mut jobs = raw.iter().enumerate().filter(|(_, registration)| registration.kind == RegistrationKind::Job).map(|(index, _)| index);
    let first = jobs.next().filter(|_| !empty_job);
    let wait_index = raw.iter().position(|registration| registration.job.as_deref() == Some("call-load-wait"));
    let (job, wait) = match (first, wait_index) {
        (Some(job), Some(wait)) if job != wait => (job, wait),
        _ => {
            code.push_str(EMPTY_JOB);
            let (probe, raw) = start(&code, kind(1, 0));
            drop(probe);
            let index = |name: &str| raw.iter().position(|registration| registration.job.as_deref() == Some(name));
            match (index("call-load"), index("call-load-wait")) {
                (Some(job), Some(wait)) => (job, wait),
                _ => {
                    eprintln!("the added jobs are not in the table");
                    std::process::exit(1);
                }
            }
        }
    };
    let mut next_id = 1;
    // The memory first: after the timings the allocator of the process keeps memory that it does not give back.
    let (rss_0, rss_128, rss_512) = memory_of_waiting(&code, wait, &mut next_id);
    let malloc = memory_of_one(&code, wait, &mut next_id);
    let (median_0, p99_0) = timings(&code, kind(1, 0), job, count, &mut next_id);
    let (median_1, p99_1) = timings(&code, kind(1, 1), job, count, &mut next_id);
    let (place_median_0, place_p99_0) = place_timings(&code, 0, job, count);
    let (place_median_1, place_p99_1) = place_timings(&code, 1, job, count);
    let load_end = load_average();
    println!(
        "RESULT bytes={} load_start={load_start} load_end={load_end} median_0={median_0} p99_0={p99_0} median_1={median_1} \
         p99_1={p99_1} place_median_0={place_median_0} place_p99_0={place_p99_0} place_median_1={place_median_1} \
         place_p99_1={place_p99_1} malloc={malloc} rss_0={rss_0} rss_128={rss_128} rss_512={rss_512}",
        text.len()
    );
}

/// The schema of the pool of the measurement: the collections `notes/notes` and `notes/authors`, for a bundle with
/// hooks on them (the server code of the npm fixture, and of the example app).
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "authors": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The median and the 99th percentile, in microseconds, of `count` calls of the job `index` through the pool, one after
/// the other: a pool with one shared thread of one place and `idle_runtimes` idle runtimes; the time is from the call
/// of `Pool::place` to the result of `Place::run`, on a current-thread tokio runtime.
fn place_timings(code: &str, idle_runtimes: usize, index: usize, count: usize) -> (u128, u128) {
    let schema = match PackageName::parse("notes")
        .map_err(|error| error.to_string())
        .and_then(|name| Schema::from_compiled(&name, SCHEMA).map_err(|error| error.to_string()))
    {
        Ok(schema) => schema,
        Err(error) => {
            eprintln!("the schema of the measurement does not parse: {error}");
            std::process::exit(1);
        }
    };
    let settings = PoolSettings {
        // A bundle with jobs needs a server session (review 8 of 3a, item 3).
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        runtime: RuntimeSettings::default(),
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: CALL_MEMORY,
        turn_limit: Duration::from_secs(3600),
        idle_runtimes,
        ..PoolSettings::default()
    };
    let bundle = Bundle::single(ferrobase_data::PackageName::builtin(), code, None, "call-load");
    let pool = match Pool::start(bundle, Arc::new(schema), settings) {
        Ok(pool) => pool,
        Err(error) => {
            eprintln!("the pool did not start: {error}");
            std::process::exit(1);
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("the tokio runtime did not start: {error}");
            std::process::exit(1);
        }
    };
    // A top-level call names its job by name.
    let Some((package, name)) =
        pool.registrations().jobs.iter().find(|(_, at)| **at == index).map(|((package, name), _)| (package.clone(), name.clone()))
    else {
        eprintln!("the pool has no job at index {index}");
        std::process::exit(1);
    };
    let call = TopCall {
        target: TopTarget::Job { package, name },
        input: "{\"payload\":null,\"job\":{\"id\":\"load\",\"name\":\"load\",\"attempt\":1}}".to_string(),
        origin: Origin::new("call-load".to_string(), None),
        limit: Duration::from_secs(60),
        wall_limit: ferrobase_js::call_backstop(Duration::from_secs(60)),
        job: Some("load".to_string()),
        route: None,
        seq: None,
        listener: None,
    };
    let mut times = Vec::with_capacity(count);
    runtime.block_on(async {
        for _ in 0..count {
            let started = Instant::now();
            let result = match pool.place(Class::Job).await {
                Some(place) => place.run(call.clone()).await,
                None => {
                    eprintln!("the pool gave no place");
                    std::process::exit(1);
                }
            };
            if let Err(error) = result {
                eprintln!("a call through the pool failed: {error:?}");
                std::process::exit(1);
            }
            times.push(started.elapsed().as_micros());
        }
    });
    percentiles(times)
}

/// The median and the 99th percentile of `times`, each the value at the place rounded to the nearest.
fn percentiles(mut times: Vec<u128>) -> (u128, u128) {
    times.sort_unstable();
    let at = |percent: usize| -> u128 {
        let place = (times.len().saturating_sub(1) * percent + 50) / 100;
        times.get(place).copied().unwrap_or(0)
    };
    (at(50), at(99))
}

fn kind(calls: usize, idle_runtimes: usize) -> RuntimeKind {
    RuntimeKind::Shared { calls, call_memory_bytes: CALL_MEMORY, turn_limit: Duration::from_secs(3600), idle_runtimes }
}

fn start(code: &str, kind: RuntimeKind) -> (RuntimeThread, Vec<ferrobase_js::RawRegistration>) {
    let bundle = Bundle::single(ferrobase_data::PackageName::builtin(), code, None, "call-load");
    let settings = RuntimeSettings { memory_bytes: CALL_MEMORY, ..RuntimeSettings::default() };
    match RuntimeThread::start_kind(&bundle, &settings, kind, Arc::new(SystemTimer)) {
        Ok(started) => started,
        Err(error) => {
            eprintln!("the runtime thread did not start: {error}");
            std::process::exit(1);
        }
    }
}

/// Begins the call `id` of the job `index` and gives the receiver of its events.
fn begin(thread: &RuntimeThread, id: u64, index: usize) -> Receiver<CallEvent> {
    let (events, receiver) = channel();
    let call = CallStart {
        id,
        parent: None,
        target: CallTarget::Job { index },
        input: "{\"payload\":null,\"job\":{\"id\":\"load\",\"name\":\"load\",\"attempt\":1}}".to_string(),
        origin: Origin::new("call-load".to_string(), None),
        deadline: Instant::now() + Duration::from_secs(3600),
        run_limit: None,
        cpu: None,
        events: events.into(),
        trace: ferrobase_js::TraceContext::capture(),
        clock: None,
        date_clock: None,
        permits: None,
        turn_limit: None,
        memory_bytes: None,
        ahead: false,
    };
    if thread.begin(call).is_err() {
        eprintln!("the runtime thread ended");
        std::process::exit(1);
    }
    receiver
}

/// The next event of a call; the measurement stops when none comes in 60 s.
fn next(receiver: &Receiver<CallEvent>) -> CallEvent {
    match receiver.recv_timeout(Duration::from_secs(60)) {
        Ok(event) => event,
        Err(error) => {
            eprintln!("no event of a call came: {error}");
            std::process::exit(1);
        }
    }
}

/// The median and the 99th percentile, in microseconds, of `count` calls of the job `index`, one after the other.
fn timings(code: &str, kind: RuntimeKind, index: usize, count: usize, next_id: &mut u64) -> (u128, u128) {
    let (thread, _) = start(code, kind);
    let mut times = Vec::with_capacity(count);
    for _ in 0..count {
        let id = *next_id;
        *next_id += 1;
        let started = Instant::now();
        let events = begin(&thread, id, index);
        loop {
            match next(&events) {
                CallEvent::Ended(CallEnd::Done { .. }) => break,
                CallEvent::Ended(end) => {
                    eprintln!("a call ended with {end:?}");
                    std::process::exit(1);
                }
                CallEvent::Started | CallEvent::Request { .. } | CallEvent::Used { .. } => {}
            }
        }
        times.push(started.elapsed().as_micros());
    }
    percentiles(times)
}

/// Starts `count` calls of the waiting job on `thread` and waits until each one waits at its request.
fn wait_calls(thread: &RuntimeThread, index: usize, count: usize, next_id: &mut u64) -> Vec<(u64, u64, Receiver<CallEvent>)> {
    let mut waiting = Vec::with_capacity(count);
    for _ in 0..count {
        let id = *next_id;
        *next_id += 1;
        let events = begin(thread, id, index);
        let request = loop {
            match next(&events) {
                CallEvent::Started | CallEvent::Used { .. } => {}
                CallEvent::Request { request, .. } => break request,
                CallEvent::Ended(end) => {
                    eprintln!("a waiting call ended with {end:?}");
                    std::process::exit(1);
                }
            }
        };
        waiting.push((id, request, events));
    }
    waiting
}

/// The `malloc_size` of one call runtime that waits.
fn memory_of_one(code: &str, wait: usize, next_id: &mut u64) -> i64 {
    let (thread, _) = start(code, kind(1, 0));
    let waiting = wait_calls(&thread, wait, 1, next_id);
    let size = waiting.first().and_then(|(id, _, _)| thread.call_memory_for_tests(*id)).unwrap_or(-1);
    release(&thread, waiting);
    size
}

/// The resident memory of the process, in KiB, with 0, 128 and 512 calls that wait.
fn memory_of_waiting(code: &str, wait: usize, next_id: &mut u64) -> (u64, u64, u64) {
    let (thread, _) = start(code, kind(512, 0));
    let none = resident();
    let first = wait_calls(&thread, wait, 128, next_id);
    let at_128 = resident();
    let rest = wait_calls(&thread, wait, 384, next_id);
    let at_512 = resident();
    release(&thread, first);
    release(&thread, rest);
    (none, at_128, at_512)
}

/// Answers each waiting call and waits for its end.
fn release(thread: &RuntimeThread, waiting: Vec<(u64, u64, Receiver<CallEvent>)>) {
    for (id, request, events) in waiting {
        let _ = thread.answer(id, request, "null".to_string());
        while !matches!(next(&events), CallEvent::Ended(_)) {}
    }
}

/// The resident memory of this process, in KiB, from `ps`.
fn resident() -> u64 {
    let output = Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output();
    output.ok().and_then(|output| String::from_utf8_lossy(&output.stdout).trim().parse().ok()).unwrap_or(0)
}

/// The load average of the last minute: `/proc/loadavg` on Linux, `sysctl vm.loadavg` on macOS.
fn load_average() -> String {
    if let Ok(text) = std::fs::read_to_string("/proc/loadavg") {
        return text.split_whitespace().next().unwrap_or("?").to_string();
    }
    let output = Command::new("sysctl").args(["-n", "vm.loadavg"]).output();
    output
        .ok()
        .and_then(|output| String::from_utf8_lossy(&output.stdout).split_whitespace().nth(1).map(str::to_string))
        .unwrap_or_else(|| "?".to_string())
}
