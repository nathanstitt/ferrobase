//! A runtime that the engine keeps aside holds a place of its shared thread (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 7.4 and 7.5; Task 12C).
//!
//! The case runs in a child process of this test binary: a kept runtime is never freed. The child reads the kept
//! runtimes in the counts of its pool, prints one line for each fact, and the parent asserts the lines and the status.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The child waits on
//! `Pool::wait_for_counts` and on the results of its calls; its watchdog (`HANG_GUARD`) is a failure path only.
use crate::support;

use std::time::Duration;

use ferrobase_js::{EngineCounts, PoolSettings};
use support::{
    CALL_MEMORY, HOUR, RoutePool, in_child, job_result, pool_with, run_child, shared_settings, spawn_job, tokio_runtime, wait_for,
};

const NAME: &str = "a_kept_runtime_holds_a_place_of_its_thread";

#[test]
fn a_kept_runtime_holds_a_place_of_its_thread() {
    if in_child(NAME) {
        let runtime = tokio_runtime();
        let counts = EngineCounts::new();
        let pool = pool_with(
            "jobs.define('leak', () => { __test.leak(); return 'leak' })
jobs.define('wait', async () => { await __test.wait('w'); return 'w' })
jobs.define('ok', () => 'ok')
",
            // No idle runtime: the runtime of the leak is dropped at the end of its call, so it is kept aside then.
            PoolSettings { counts: counts.clone(), idle_runtimes: 0, ..shared_settings(1, 2) },
        );
        let hour = Duration::from_secs(3600);
        let leak = spawn_job(&runtime, &pool, "leak", hour);
        if job_result(&leak, "the leak") == Ok("\"leak\"".to_string()) {
            println!("leak done");
        }
        let wait = spawn_job(&runtime, &pool, "wait", hour);
        wait_for(&pool, |counts| counts.shared_calls == 1);
        let ok = spawn_job(&runtime, &pool, "ok", hour);
        wait_for(&pool, |counts| counts.waiting_calls == 1);
        println!("second job waits for a place");
        pool.open_for_tests("w");
        if job_result(&wait, "the wait") == Ok("\"w\"".to_string()) && job_result(&ok, "the second job") == Ok("\"ok\"".to_string()) {
            println!("both jobs done");
        }
        println!("kept_runtimes {}", counts.kept());
        return;
    }
    let child = run_child(support::CHILD_CASE, module_path!(), NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["leak done", "second job waits for a place", "both jobs done", "kept_runtimes 1"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}

const RAISED: &str = "a_raised_call_that_kept_runtimes_block_starts_when_their_thread_goes";

/// Fix round 2 of PR 2 of user-sql-read: a kept runtime is never dropped, so its places come free only with its thread.
/// A thread of 2 places keeps the runtime of a job (1 place). A raised route call of 2 places waits and holds its
/// class, so a later normal route call waits behind it, although 1 place is free. A route call keeps its generation
/// (ruling 31), so only a new thread in the slot frees the places: a job panics its thread, the pool starts the thread
/// again, the waiters wake, and the raised call starts on the new thread before its wait limit (an hour).
#[test]
fn a_raised_call_that_kept_runtimes_block_starts_when_their_thread_goes() {
    if in_child(RAISED) {
        let routes = RoutePool::start(
            &[("notes", Some(2 * CALL_MEMORY)), ("crm", None)],
            2,
            "jobs.define('leak', () => { __test.leak(); return 'leak' })\njobs.define('boom', () => { __test.panic() })",
        );
        let pool = &routes.pool;
        let leak = spawn_job(&routes.runtime, pool, "leak", HOUR);
        if job_result(&leak, "the leak") == Ok("\"leak\"".to_string()) {
            println!("leak done");
        }
        let raised = routes.spawn_route("notes", "/big/raised");
        wait_for(pool, |counts| counts.waiting_calls == 1);
        let later = routes.spawn_route("crm", "/big/later");
        wait_for(pool, |counts| counts.waiting_calls == 2);
        if pool.counts().shared_calls == 0 {
            println!("both calls wait");
        }
        let boom = spawn_job(&routes.runtime, pool, "boom", HOUR);
        if job_result(&boom, "the panic") == Err(ferrobase_js::CallError::Recreated("panic")) {
            println!("the thread panicked");
        }
        pool.wait_for_requests_for_tests("wait:raised", 1);
        println!("raised call started");
        for gate in ["raised", "later"] {
            pool.open_for_tests(gate);
        }
        if routes.status(raised) == 200 && routes.status(later) == 200 {
            println!("both calls done");
        }
        return;
    }
    let child = run_child(support::CHILD_CASE, module_path!(), RAISED);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["leak done", "both calls wait", "the thread panicked", "raised call started", "both calls done"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}
