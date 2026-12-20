//! A runtime that the engine keeps aside holds a place of its shared thread (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 7.4 and 7.5; Task 12C).
//!
//! The case runs in a child process of this test binary: a kept runtime is never freed. The child reads the kept
//! runtimes in the counts of its pool, prints one line for each fact, and the parent asserts the lines and the status.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The child waits on
//! `Pool::wait_for_counts` and on the results of its calls; its watchdog (`HANG_GUARD`) is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::time::Duration;

use ferrobase_js::{EngineCounts, PoolSettings};
use support::{in_child, job_result, pool_with, run_child, shared_settings, spawn_job, tokio_runtime, wait_for};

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
            PoolSettings { counts: counts.clone(), ..shared_settings(1, 2) },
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
    let child = run_child(support::CHILD_CASE, NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["leak done", "second job waits for a place", "both jobs done", "kept_runtimes 1"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}
