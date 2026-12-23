//! A native loop on a shared thread (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.4, "A thread that does not
//! come back"; Task 12C): the watchdog of the pool abandons the thread and answers each of its calls.
//!
//! The case runs in a child process of this test binary: it abandons a thread that keeps one core busy until the
//! process ends. The child prints one line for each fact; the parent asserts the lines.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The child waits on the
//! results of its calls; its watchdog (`HANG_GUARD`) is a failure path only.
use crate::native_rows;
use crate::support;

use std::time::Duration;

use ferrobase_js::{CallError, PoolSettings};
use support::{CallUntil, collect_events, in_child, job_result, pool_timed, run_child, seen, shared_settings, spawn_job, tokio_runtime};

const NAME: &str = "a_native_loop_on_a_shared_thread_abandons_the_thread_and_answers_each_call";

#[test]
fn a_native_loop_on_a_shared_thread_abandons_the_thread_and_answers_each_call() {
    let row = native_rows::NOT_QUICK.iter().find(|(_, class)| *class == "abandoned").map(|(row, _)| *row);
    let Some(row) = row else { panic!("the table of native loops has no abandoned row") };
    if in_child(NAME) {
        let Some(loop_code) = native_rows::code_of(row) else { panic!("no code for the row {row}") };
        let events = collect_events();
        let runtime = tokio_runtime();
        let turn_limit = Duration::from_millis(30);
        let settings = PoolSettings { turn_limit, ..shared_settings(1, 4) };
        let (pool, timer) = pool_timed(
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
        // The turn of B began before its mark: the held timer moves past the end of that turn and the grace of the
        // watchdog, which then abandons the thread.
        seen(&pool, "mark:loop");
        timer.advance(turn_limit + ferrobase_js::THREAD_GRACE);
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
    let child = run_child(support::CHILD_CASE, module_path!(), NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["B abandoned", "A recreated thread_abandoned", "C done", "abandoned 1", "one runtime_thread_abandoned"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}

const RELOAD: &str = "a_native_loop_in_the_reload_of_a_write_runtime_abandons_its_thread";

/// Task 12 fix round 1, finding 5: a write runtime that is made again loads the bundle, and `running()` shows that
/// load, so the watchdog sees a native loop in it. The bundle runs a native loop at its load while a flag of the test is
/// set; a hook that reaches the memory limit makes the runtime again, and that load is stuck.
///
/// The pool runs on a held timer. The hook ends by its memory limit; the test waits for the test event of the start of
/// the limits of the reload (they start with the entry module, and the end is set then), moves the timer past the wall
/// backstop of the load and the grace of the watchdog, and wakes it.
#[test]
fn a_native_loop_in_the_reload_of_a_write_runtime_abandons_its_thread() {
    let row = native_rows::NOT_QUICK.iter().find(|(_, class)| *class == "abandoned").map(|(row, _)| *row);
    let Some(row) = row else { panic!("the table of native loops has no abandoned row") };
    if in_child(RELOAD) {
        let Some(loop_code) = native_rows::code_of(row) else { panic!("no code for the row {row}") };
        let load_limit = Duration::from_millis(100);
        let settings = PoolSettings {
            runtime: ferrobase_js::RuntimeSettings { load_limit, memory_bytes: 16 * 1024 * 1024 },
            ..support::pool_settings(1)
        };
        let (pool, timer) = pool_timed(
            &format!(
                "if (__test.flag('reload-native-loop')) {{\n{loop_code}\n}}\n\
                 hooks.guard('notes/notes', 'create', () => {{}})\n\
                 hooks.guard('notes/notes', 'update', () => {{ const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) }})\n"
            ),
            settings,
        );
        pool.set_flag_for_tests("reload-native-loop", true);
        let mut lease = pool.lease().unwrap_or_else(|_| panic!("no write runtime"));
        let mut update = support::guard_at(1, support::note("n", "x"));
        update.operation = Some(ferrobase_data::Operation::Update);
        let filled = lease.call_until(update, &mut support::MemoryTx::default(), support::far());
        if filled == Err(ferrobase_data::HookError::OutOfMemory) {
            println!("hook out of memory");
        }
        pool.wait_for_write_reloads_for_tests(0, 1);
        // The end that the watchdog reads is the wall backstop of the load: two times the load limit.
        timer.advance(2 * load_limit + ferrobase_js::THREAD_GRACE);
        pool.wake_limits_for_tests();
        support::wait_for(&pool, |counts| counts.abandoned == 1);
        println!("abandoned {}", pool.counts().abandoned);
        pool.set_flag_for_tests("reload-native-loop", false);
        drop(lease);
        let mut next = pool.lease().unwrap_or_else(|_| panic!("no write runtime after the abandonment"));
        let guard = support::guard_at(0, support::note("n", "x"));
        if next.call_until(guard, &mut support::MemoryTx::default(), support::far()) == Ok(ferrobase_data::HookReply::Done) {
            println!("next lease done");
        }
        return;
    }
    let child = run_child(support::CHILD_CASE, module_path!(), RELOAD);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in ["hook out of memory", "abandoned 1", "next lease done"] {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
}
