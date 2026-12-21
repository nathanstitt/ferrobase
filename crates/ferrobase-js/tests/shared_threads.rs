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
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::time::Duration;

use ferrobase_js::{Class, PoolSettings};
use support::{CALL_MEMORY, in_child, job_call, job_result, pool_with, run_child, spawn_job, tokio_runtime, wait_for};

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
            shared_thread_memory_bytes: 128 * CALL_MEMORY,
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
    let child = run_child(support::CHILD_CASE, NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    assert!(child.printed("first call done"), "{report}");
    let base = printed_number(&child.stdout, "threads base");
    let waiting = printed_number(&child.stdout, "threads with 512 waiting calls");
    assert_eq!(waiting, base, "512 waiting calls changed the OS threads of the process: {report}");
    assert!(child.printed("ended ok 512"), "{report}");
}
