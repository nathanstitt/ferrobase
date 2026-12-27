//! The OS threads of the shared calls (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.5; Task 12C fix round
//! 1): a call on a shared thread costs no OS thread of its own, also while it waits.
//!
//! The case runs in a child process of this test binary: the count of the threads of a process is only the count of
//! one case when no other test runs in that process. The count is read from `/proc/self/task` on Linux and from
//! `ps -M` on macOS (the system call of macOS for it needs `unsafe`). The child prints the counts; the parent asserts
//! them and the status.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The child waits on
//! `Pool::wait_for_counts` and on the requests of its calls; its watchdog (`HANG_GUARD`) is a failure path only.
use crate::support;

use std::time::Duration;

use ferrobase_js::{Class, PoolSettings};
use support::{
    CALL_MEMORY, HOUR, RoutePool, in_child, job_call, job_result, pool_with, run_child, shared_settings, spawn_job, tokio_runtime, wait_for,
};

const NAME: &str = "a_call_that_waits_on_a_shared_thread_holds_no_os_thread";

/// The OS threads of this process now.
fn os_threads() -> usize {
    if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
        return tasks.count();
    }
    let output = std::process::Command::new("ps").args(["-M", "-p", &std::process::id().to_string()]).output().unwrap();
    assert!(output.status.success(), "ps -M failed: {output:?}");
    // One line of titles, then one line for each thread.
    String::from_utf8_lossy(&output.stdout).lines().count() - 1
}

/// The value of the line `name <value>` of the child.
fn printed_number(stdout: &str, name: &str) -> usize {
    stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(name).and_then(|rest| rest.trim().parse().ok()))
        .unwrap_or_else(|| panic!("no line {name}: {stdout}"))
}

#[test]
fn a_call_that_waits_on_a_shared_thread_holds_no_os_thread() {
    if in_child(NAME) {
        let runtime = tokio_runtime();
        let settings = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 4,
            shared_call_memory_bytes: CALL_MEMORY,
            // 140 places of the settings: with the loaded size, each thread still has room for 128 of the 512 calls.
            shared_thread_memory_bytes: support::thread_memory(140),
            turn_limit: Duration::from_secs(3600),
            after_calls: 1000,
            ..PoolSettings::default()
        };
        let pool = pool_with(
            "jobs.define('wait', async () => { await __test.wait('w'); return 'w' })
jobs.define('ok', () => 'ok')
",
            settings,
        );
        let hour = Duration::from_secs(3600);
        // One call first, so that each thread of the tokio runtime and of the pool exists before the count.
        let first = spawn_job(&runtime, &pool, "ok", hour);
        if job_result(&first, "the first call") == Ok("\"ok\"".to_string()) {
            println!("first call done");
        }
        let base = os_threads();
        let mut calls = Vec::new();
        for _ in 0..512 {
            let (pool, call) = (pool.clone(), job_call(&pool, "wait", hour));
            calls.push(ferrobase_log::spawn_on(runtime.handle(), async move {
                match pool.place(Class::Job).await {
                    Some(place) => Some(place.run(call).await),
                    None => None,
                }
            }));
        }
        wait_for(&pool, |counts| counts.shared_calls == 512);
        pool.wait_for_requests_for_tests("wait:w", 512);
        println!("threads base {base}");
        println!("threads with 512 waiting calls {}", os_threads());
        pool.open_for_tests("w");
        let ended = runtime.block_on(async move {
            let mut ended = 0;
            for call in calls {
                if matches!(call.await, Ok(Some(Ok(ref result))) if result == "\"w\"") {
                    ended += 1;
                }
            }
            ended
        });
        println!("ended ok {ended}");
        return;
    }
    let child = run_child(support::CHILD_CASE, module_path!(), NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    assert!(child.printed("first call done"), "{report}");
    let base = printed_number(&child.stdout, "threads base");
    let waiting = printed_number(&child.stdout, "threads with 512 waiting calls");
    assert_eq!(waiting, base, "512 waiting calls changed the OS threads of the process: {report}");
    assert!(child.printed("ended ok 512"), "{report}");
}

/// Ruling 16 of user-sql-read (Option A): a route call of 48 MiB takes 3 of the 4 places of 16 MiB of its thread; a
/// job (16 MiB) takes the 4th; a second call of 48 MiB waits until the first one ends, and then runs.
#[test]
fn a_raised_route_call_takes_its_weight_in_places() {
    let weighted = RoutePool::start(&[("notes", Some(3 * CALL_MEMORY))], 4, "");
    let pool = &weighted.pool;
    let first = weighted.spawn_route("notes", "/big/one");
    wait_for(pool, |counts| counts.shared_calls == 1);
    let job = spawn_job(&weighted.runtime, pool, "hold", HOUR);
    wait_for(pool, |counts| counts.shared_calls == 2);
    let second = weighted.spawn_route("notes", "/big/two");
    wait_for(pool, |counts| counts.waiting_calls == 1 || counts.shared_calls == 3);
    assert_eq!((pool.counts().shared_calls, pool.counts().waiting_calls), (2, 1), "the second raised call must wait");
    pool.open_for_tests("one");
    assert_eq!(weighted.status(first), 200);
    wait_for(pool, |counts| counts.shared_calls == 2 && counts.waiting_calls == 0);
    pool.open_for_tests("two");
    assert_eq!(weighted.status(second), 200);
    pool.open_for_tests("job");
    assert_eq!(job_result(&job, "the job"), Ok("\"held\"".to_string()));
}

/// A thread memory that is not a whole number of places (72 MiB: 4 places of 16 MiB and 8 MiB more), and a route
/// memory of the whole thread: the pool cuts it to the 4 whole places, and the call starts and ends.
#[test]
fn a_raised_call_runs_on_a_thread_that_is_not_a_whole_number_of_places() {
    let settings =
        PoolSettings { idle_runtimes: 0, shared_thread_memory_bytes: 4 * CALL_MEMORY + CALL_MEMORY / 2, ..shared_settings(1, 4) };
    let routes = RoutePool::start_with(&[("notes", Some(4 * CALL_MEMORY + CALL_MEMORY / 2))], settings, "");
    let call = routes.spawn_route("notes", "/big/one");
    routes.pool.wait_for_requests_for_tests("wait:one", 1);
    routes.pool.open_for_tests("one");
    assert_eq!(routes.status(call), 200);
}

/// Places go in arrival order in a class: a raised route call that waits for its places holds the head of its class.
/// The route cap of a thread of 8 places is 4 (half of the places, Task 11), and 4 normal route calls fill it; a raised
/// call of 3 places waits. One normal call ends, so 1 place is free, which the raised call cannot use yet. A normal
/// route call that comes later must not take that place: it waits behind the raised call. When 2 more normal calls end,
/// the raised call starts, and the later call still waits (the route cap is full again).
#[test]
fn a_later_normal_call_waits_behind_a_raised_call() {
    let routes = RoutePool::start(&[("notes", Some(3 * CALL_MEMORY)), ("crm", None)], 8, "");
    let pool = &routes.pool;
    let normal: Vec<_> = ["a", "b", "c", "d"].iter().map(|gate| routes.spawn_route("crm", &format!("/big/{gate}"))).collect();
    wait_for(pool, |counts| counts.shared_calls == 4);
    let raised = routes.spawn_route("notes", "/big/raised");
    wait_for(pool, |counts| counts.waiting_calls == 1);
    let mut normal = normal.into_iter();
    pool.open_for_tests("a");
    assert_eq!(routes.status(normal.next().unwrap()), 200);
    // The place of `a` is free, and only the raised call waits: it cannot take 1 place.
    wait_for(pool, |counts| counts.shared_calls == 3 && counts.waiting_calls == 1);
    let later = routes.spawn_route("crm", "/big/later");
    wait_for(pool, |counts| counts.shared_calls + counts.waiting_calls == 5);
    assert_eq!(
        (pool.counts().shared_calls, pool.counts().waiting_calls),
        (3, 2),
        "the later normal call took the place that the raised call waits for"
    );
    pool.open_for_tests("b");
    pool.open_for_tests("c");
    pool.wait_for_requests_for_tests("wait:raised", 1);
    assert_eq!((pool.counts().shared_calls, pool.counts().waiting_calls), (2, 1), "the raised call and `d` hold the thread");
    assert!(!pool.requests_for_tests().contains(&"wait:later".to_string()), "the later call started before the raised call");
    for gate in ["d", "raised", "later"] {
        pool.open_for_tests(gate);
    }
    for call in normal.chain([raised, later]) {
        assert_eq!(routes.status(call), 200);
    }
}

/// A raised call that leaves its wait (its wait for a place ends) gives the head of its class back: a normal route
/// call that comes later takes a free place at once.
#[test]
fn a_raised_call_that_stops_waiting_lets_the_later_calls_go() {
    let routes = RoutePool::start(&[("notes", Some(3 * CALL_MEMORY)), ("crm", None)], 8, "");
    let pool = &routes.pool;
    let normal: Vec<_> = ["a", "b"].iter().map(|gate| routes.spawn_route("crm", &format!("/big/{gate}"))).collect();
    wait_for(pool, |counts| counts.shared_calls == 2);
    // 2 places of the route cap of 4 are free; the raised call needs 3, and its wait ends at once.
    match routes.answer(routes.spawn_route_waiting("notes", "/big/raised", Duration::ZERO)) {
        ferrobase_js::RouteResponse::Error { status, code, .. } => assert_eq!((status, code.as_str()), (503, "server_busy")),
        ferrobase_js::RouteResponse::Head { status, .. } => panic!("the raised call must not get 3 of 2 free places; it gave {status}"),
    }
    let later = routes.spawn_route("crm", "/big/later");
    wait_for(pool, |counts| counts.shared_calls + counts.waiting_calls == 3);
    assert_eq!((pool.counts().shared_calls, pool.counts().waiting_calls), (3, 0), "the later call must take a free place");
    for gate in ["a", "b", "later"] {
        pool.open_for_tests(gate);
    }
    for call in normal.into_iter().chain([later]) {
        assert_eq!(routes.status(call), 200);
    }
}

/// The route `/alloc` holds 30 MiB in one buffer.
const ALLOC: &str = "routes.get('/alloc', () => { const held = new Uint8Array(30 * 1024 * 1024); held[held.length - 1] = 1; \
                     return new Response(String(held.length)) }, { public: true })";

/// A raised route call has the heap limit of its route memory: 30 MiB fit in a route of 48 MiB, and not in a route of
/// a package with no `routeMemoryMb` (16 MiB), which runs out of memory: the answer is 500 `server_error`, and the
/// span of the call has the outcome `out_of_memory` (the span of the raised call has `ok`).
#[test]
fn a_raised_call_has_its_heap_limit() {
    let routes = RoutePool::start(&[("notes", Some(3 * CALL_MEMORY)), ("crm", None)], 4, ALLOC);
    let raised = routes.spawn_route("notes", "/alloc");
    assert_eq!(routes.status(raised), 200, "30 MiB in a route of 48 MiB");
    let normal = routes.spawn_route("crm", "/alloc");
    match routes.answer(normal) {
        ferrobase_js::RouteResponse::Error { status, code, .. } => assert_eq!((status, code.as_str()), (500, "out_of_memory")),
        ferrobase_js::RouteResponse::Head { status, .. } => panic!("30 MiB in a route of 16 MiB must run out of memory; it gave {status}"),
    }
    let captured = routes.events.captured();
    let outcome_of = |package: &str| -> Vec<String> {
        captured
            .spans_named("ferrobase.route")
            .into_iter()
            .filter(|span| span.fields.get("package").map(String::as_str) == Some(package))
            .map(|span| span.fields.get("outcome").cloned().unwrap_or_default())
            .collect()
    };
    assert_eq!(outcome_of("crm"), ["out_of_memory"], "the span of the route call of 16 MiB");
    assert_eq!(outcome_of("notes"), ["ok"], "the span of the route call of 48 MiB");
}
