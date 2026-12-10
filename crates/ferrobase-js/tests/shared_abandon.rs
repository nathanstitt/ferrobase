//! A native loop on a shared thread (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.4, "A thread that does not
//! come back"; Task 12C): the watchdog of the pool abandons the thread and answers each of its calls.
//!
//! The case runs in a child process of this test binary: it abandons a thread that keeps one core busy until the
//! process ends. The child prints one line for each fact; the parent asserts the lines.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The child waits on the
//! results of its calls; its watchdog (`HANG_GUARD`) is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "support/native_rows.rs"]
#[allow(dead_code, reason = "this binary looks up one row by its name")]
mod native_rows;

use std::time::Duration;

use ferrobase_js::{CallError, PoolSettings};
use support::{collect_events, in_child, job_result, pool_with, run_child, seen, shared_settings, spawn_job, tokio_runtime};

const NAME: &str = "a_native_loop_on_a_shared_thread_abandons_the_thread_and_answers_each_call";

#[test]
fn a_native_loop_on_a_shared_thread_abandons_the_thread_and_answers_each_call() {
    let row = native_rows::NOT_QUICK.iter().find(|(_, class)| *class == "abandoned").map(|(row, _)| *row);
    let Some(row) = row else { panic!("the table of native loops has no abandoned row") };
    if in_child(NAME) {
        let Some(loop_code) = native_rows::code_of(row) else { panic!("no code for the row {row}") };
        let events = collect_events();
        let runtime = tokio_runtime();
        let settings = PoolSettings { turn_limit: Duration::from_millis(30), ..shared_settings(1, 4) };
        let pool = pool_with(
            &format!(
                "jobs.define('a', async () => {{ await __test.wait('a'); return 'a' }})\n\
                 jobs.define('b', () => {{ __test.mark('loop')\n{loop_code}}})\n\
                 jobs.define('c', () => 'c')\n"
            ),
            settings,
        );
        let hour = Duration::from_secs(3600);
        let a = spawn_job(&runtime, &pool, "a", hour);
        seen(&pool, "wait:a");
        let b = spawn_job(&runtime, &pool, "b", hour);
        if job_result(&b, "B") == Err(CallError::Abandoned) {
            println!("B abandoned");
        }
        if job_result(&a, "A") == Err(CallError::Recreated("thread_abandoned")) {
            println!("A recreated thread_abandoned");
        }
        let c = spawn_job(&runtime, &pool, "c", hour);
        if job_result(&c, "C") == Ok("\"c\"".to_string()) {
            println!("C done");
        }
        println!("abandoned {}", pool.counts().abandoned);
        let logged = events.named("runtime_thread_abandoned");
        if logged.len() == 1 && logged[0].level == tracing::Level::ERROR {
            println!("one runtime_thread_abandoned");
        }
        return;
    }
    println!("the row: {row}");
    let child = run_child(support::CHILD_CASE, NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["B abandoned", "A recreated thread_abandoned", "C done", "abandoned 1", "one runtime_thread_abandoned"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}
