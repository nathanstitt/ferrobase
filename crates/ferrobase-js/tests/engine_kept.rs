//! The runtimes that the call engine keeps aside at their drop (docs/specs/2026-12-06-js-runtime-3-design.md, section
//! 7.4; Task 12B). A runtime with a JS value left is never dropped: its drop would abort the process.
//!
//! Each case runs in a child process of this test binary (the variable `FERROBASE_ENGINE_KEPT_CASE`): a kept runtime is
//! never freed, and a case that goes wrong aborts its process. A case reads the kept runtimes in the `EngineCounts` that
//! it gives its threads. The child prints one line for each fact; the parent asserts the lines and the way the child
//! ended.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on the
//! events of a call, on a gate, or on the lines of a child process. `HANG_GUARD` is a failure path only.
use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ferrobase_data::{HookKind, SystemTimer};
use ferrobase_js::{CallEnd, CallEvent, CallTarget, EngineCounts, MAX_KEPT_RUNTIMES, PoolSettings, RuntimeKind, TimeoutOf};
use support::{
    Child, Driver, Gate, HANG_GUARD, TestTimer, collect_events, done, in_child_of, job, job_result, pool_with, run_child, shared,
    shared_settings, spawn_job, start, start_counted, tokio_runtime,
};

/// The variable that names the case of a child process.
const KEPT_CASE: &str = "FERROBASE_ENGINE_KEPT_CASE";

const IMPORT: &str = "import { jobs, hooks } from 'ferrobase:server'\n";

fn code(body: &str) -> String {
    format!("{IMPORT}{body}")
}

/// Runs the case `name` in a child process and asserts that it ended with success and printed each of `lines`.
fn assert_child(name: &str, lines: &[&str]) -> Child {
    let child = run_child(KEPT_CASE, module_path!(), name);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert!(child.status.success(), "{report}");
    for line in lines {
        assert!(child.printed(line), "no line {line:?}: {report}");
    }
    child
}

#[test]
fn a_call_that_leaves_a_value_keeps_its_runtime_and_the_process_goes_on() {
    const NAME: &str = "a_call_that_leaves_a_value_keeps_its_runtime_and_the_process_goes_on";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code(
            "jobs.define('leak', () => { __test.leak(); return 'a' })\njobs.define('b', () => 'b')\n\
             jobs.define('w', async () => { await __test.wait('w'); return 'w' })\n",
        );
        let events = collect_events();
        let RuntimeKind::Shared { call_memory_bytes, turn_limit, idle_runtimes, .. } = shared() else { unreachable!() };
        let kind = RuntimeKind::Shared { calls: 2, call_memory_bytes, turn_limit, idle_runtimes };
        let timer = TestTimer::new();
        let counts = EngineCounts::new();
        let thread = start_counted(&body, kind, timer.clone(), counts.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        assert_eq!(driver.run(1), done("\"a\""));
        println!("kept_runtimes {}", counts.kept());
        println!("kept {}", thread.kept());
        let kept = events.named("runtime_kept");
        let objects: i64 = kept.first().and_then(|event| event.field("obj_count")).and_then(|count| count.parse().ok()).unwrap_or(0);
        if kept.len() == 1 && kept[0].level == tracing::Level::ERROR && kept[0].field("kind") == Some("shared") && objects > 0 {
            println!("runtime_kept shared");
        }
        driver.begin(&thread, 2, job(1));
        if driver.run(2) == done("\"b\"") {
            println!("B done");
        }
        // C takes the one place that the kept runtime leaves.
        driver.begin(&thread, 3, job(2));
        driver.started(3);
        let (request, _) = driver.request(3);
        driver.begin(&thread, 4, job(1));
        driver.begin(&thread, 5, job(1));
        thread.cut(5).unwrap();
        let e_ended = driver.next(5) == Some(CallEvent::Ended(CallEnd::Timeout(TimeoutOf::Call)));
        let d_waits = driver.try_next(4).is_none();
        thread.answer(3, request, "null".to_string()).unwrap();
        let c_done = driver.ended(3) == done("\"w\"");
        if e_ended && d_waits && c_done && driver.run(4) == done("\"b\"") {
            println!("D waits for C");
        }
        return;
    }
    assert_child(NAME, &["kept_runtimes 1", "kept 1", "runtime_kept shared", "B done", "D waits for C"]);
}

#[test]
fn a_recreation_of_a_write_runtime_keeps_a_runtime_that_has_a_value_left() {
    const NAME: &str = "a_recreation_of_a_write_runtime_keeps_a_runtime_that_has_a_value_left";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code("hooks.before('notes/notes', 'create', () => { __test.leak(); for (;;) {} })\njobs.define('b', () => 'b')\n");
        let events = collect_events();
        let timer = Arc::new(SystemTimer);
        let counts = EngineCounts::new();
        let thread = start_counted(&body, RuntimeKind::Write, timer.clone(), counts.clone());
        let mut driver = Driver::new(timer);
        let deadline = driver.after(Duration::from_millis(30));
        driver.begin_with(&thread, 1, None, CallTarget::Hook { kind: HookKind::Before, index: 0 }, "{\"record\":{}}", deadline);
        if driver.run(1) == CallEnd::Timeout(TimeoutOf::Call) {
            println!("timeout");
        }
        println!("recreations {}", thread.recreations());
        println!("kept_runtimes {}", counts.kept());
        driver.begin(&thread, 2, job(1));
        if driver.run(2) == done("\"b\"") {
            println!("next done");
        }
        let kept = events.named("runtime_kept");
        if kept.len() == 1 && kept[0].field("kind") == Some("write") {
            println!("runtime_kept write");
        }
        return;
    }
    assert_child(NAME, &["timeout", "recreations 1", "kept_runtimes 1", "next done", "runtime_kept write"]);
}

#[test]
fn a_stopped_call_with_jobs_left_drops_its_runtime() {
    const NAME: &str = "a_stopped_call_with_jobs_left_drops_its_runtime";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code(
            "jobs.define('a', () => { Promise.resolve().then(() => __test.mark('late')); (async () => { for (;;) await null })(); \
             __test.block('g'); for (;;) {} })\n\
             jobs.define('b', () => 'b')\n",
        );
        let RuntimeKind::Shared { calls, call_memory_bytes, idle_runtimes, .. } = shared() else { unreachable!() };
        let kind = RuntimeKind::Shared { calls, call_memory_bytes, turn_limit: Duration::from_secs(1), idle_runtimes };
        let timer = TestTimer::new();
        let counts = EngineCounts::new();
        let thread = start_counted(&body, kind, timer.clone(), counts.clone());
        let gate = Gate::new(&thread, "g");
        let mut driver = Driver::new(timer.clone());
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        driver.request(1);
        timer.advance(Duration::from_secs(2));
        gate.open();
        if driver.ended(1) == CallEnd::Timeout(TimeoutOf::Turn) {
            println!("turn");
        }
        println!("kept_runtimes {}", counts.kept());
        driver.begin(&thread, 2, job(1));
        if driver.run(2) == done("\"b\"") {
            println!("next done");
        }
        return;
    }
    assert_child(NAME, &["turn", "kept_runtimes 0", "next done"]);
}

#[test]
fn beyond_the_bound_the_engine_wakes_kept_runtimes_full_and_keeps_the_runtime() {
    const NAME: &str = "beyond_the_bound_the_engine_wakes_kept_runtimes_full_and_keeps_the_runtime";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code("jobs.define('leak', () => { __test.leak() })\n");
        let events = collect_events();
        let RuntimeKind::Shared { call_memory_bytes, turn_limit, idle_runtimes, .. } = shared() else { unreachable!() };
        let kind = RuntimeKind::Shared { calls: 16, call_memory_bytes, turn_limit, idle_runtimes };
        let timer = TestTimer::new();
        let counts = EngineCounts::new();
        let thread = start_counted(&body, kind, timer.clone(), counts.clone());
        let mut driver = Driver::new(timer);
        let tokio = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().unwrap();
        let woken = Arc::new(AtomicBool::new(false));
        let task = {
            let (woken, counts) = (woken.clone(), counts.clone());
            ferrobase_log::spawn_on(tokio.handle(), async move {
                counts.full().await;
                woken.store(true, Ordering::SeqCst);
                println!("full");
            })
        };
        for call in 1..=9_u64 {
            driver.begin(&thread, call, job(0));
            assert_eq!(driver.run(call), done("null"));
            if call == 8 && !woken.load(Ordering::SeqCst) {
                println!("not ready after 8");
            }
        }
        let joined = tokio.block_on(async { tokio::time::timeout(HANG_GUARD, task).await });
        assert!(matches!(joined, Ok(Ok(()))), "{joined:?}");
        println!("kept_runtimes {}", counts.kept());
        let full = events.named("kept_runtimes_full");
        if full.len() == 1 && full[0].level == tracing::Level::ERROR {
            println!("kept_runtimes_full once");
        }
        let again = tokio.block_on(async { tokio::time::timeout(HANG_GUARD, counts.clone().full()).await });
        if again.is_ok() {
            println!("a later future resolves");
        }
        return;
    }
    assert_eq!(MAX_KEPT_RUNTIMES, 8);
    assert_child(NAME, &["not ready after 8", "full", "kept_runtimes 9", "kept_runtimes_full once", "a later future resolves"]);
}

#[test]
fn the_drop_of_a_thread_keeps_a_runtime_with_a_value_left() {
    const NAME: &str = "the_drop_of_a_thread_keeps_a_runtime_with_a_value_left";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code("jobs.define('leak', () => { __test.leak() })\n");
        let timer = TestTimer::new();
        let counts = EngineCounts::new();
        let thread = start_counted(&body, RuntimeKind::Write, timer.clone(), counts.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        assert_eq!(driver.run(1), done("null"));
        println!("kept_runtimes before the drop {}", counts.kept());
        let ended = thread.ended_for_tests().unwrap();
        drop(thread);
        assert_eq!(ended.recv_timeout(HANG_GUARD), Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
        println!("kept_runtimes {}", counts.kept());
        return;
    }
    assert_child(NAME, &["kept_runtimes before the drop 0", "kept_runtimes 1"]);
}

/// g14 Task 5 fix round: the rule of the drop removes each JS value that the state of a runtime holds, also the saved
/// `Object.getOwnPropertyDescriptor` that `requestBytes` with an array of views reads each part through. A value that is
/// left keeps the runtime at the drop of its thread (the twin above leaves one with `__test.leak()`).
#[test]
fn the_drop_of_a_thread_after_a_request_of_parts_keeps_no_runtime() {
    const NAME: &str = "the_drop_of_a_thread_after_a_request_of_parts_keeps_no_runtime";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code(
            "jobs.define('parts', async () => {
    const [text] = await __test.echoBytes([new Uint8Array([1, 2]), new DataView(new Uint8Array([3, 4]).buffer)])
    return text
})\n",
        );
        let timer = TestTimer::new();
        let counts = EngineCounts::new();
        let thread = start_counted(&body, RuntimeKind::Write, timer.clone(), counts.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        let (request, text) = driver.request(1);
        if text.contains("\"op\":\"test.echo\"") {
            println!("request of parts");
        }
        thread.answer_bytes(1, request, "{}".to_string(), None).unwrap();
        if driver.ended(1) == done("\"{}\"") {
            println!("parts done");
        }
        let ended = thread.ended_for_tests().unwrap();
        drop(thread);
        assert_eq!(ended.recv_timeout(HANG_GUARD), Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
        println!("kept_runtimes {}", counts.kept());
        return;
    }
    assert_child(NAME, &["request of parts", "parts done", "kept_runtimes 0"]);
}

/// Task 12B fix round 1, finding 4: a call whose job threw leaves its runtime with an object count above 0 (`rquickjs`
/// keeps the exception of the job, and the exception holds the context: facts J10). The engine drops that runtime with
/// no read of the count, so it is not kept; else each such call would keep a runtime and the server would stop after
/// eight of them.
#[test]
fn a_call_whose_job_threw_does_not_keep_its_runtime() {
    const NAME: &str = "a_call_whose_job_threw_does_not_keep_its_runtime";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code("jobs.define('micro', () => { queueMicrotask(() => { throw new Error('micro') }); return 1 })\n");
        let timer = TestTimer::new();
        let counts = EngineCounts::new();
        let thread = start_counted(&body, shared(), timer.clone(), counts.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        if matches!(driver.run(1), CallEnd::Thrown { ref message, .. } if message == "micro") {
            println!("thrown micro");
        }
        println!("kept {}", thread.kept());
        println!("kept_runtimes {}", counts.kept());
        return;
    }
    assert_child(NAME, &["thrown micro", "kept 0", "kept_runtimes 0"]);
}

/// K2 of plan 9-0 (ruling 6, fact B1): the pools of one start share one `EngineCounts` through `PoolSettings::counts`.
/// A runtime kept in each of two pools of the value counts 2 in it; a pool with another value counts its own runtime
/// only.
#[test]
fn a_pool_of_the_start_shares_its_counts() {
    const NAME: &str = "a_pool_of_the_start_shares_its_counts";
    if in_child_of(KEPT_CASE, NAME) {
        let runtime = tokio_runtime();
        let (of_start, other) = (EngineCounts::new(), EngineCounts::new());
        let leak = "jobs.define('leak', () => { __test.leak(); return 'leak' })\n";
        // No idle runtime: the runtime of each leak is dropped at the end of its call, so it is kept aside and counted
        // then, not kept idle.
        let settings = |counts: &Arc<EngineCounts>| PoolSettings { counts: counts.clone(), idle_runtimes: 0, ..shared_settings(1, 2) };
        let pools = [pool_with(leak, settings(&of_start)), pool_with(leak, settings(&of_start)), pool_with(leak, settings(&other))];
        for (index, pool) in pools.iter().enumerate() {
            let result = job_result(&spawn_job(&runtime, pool, "leak", Duration::from_secs(3600)), "the leak");
            if result == Ok("\"leak\"".to_string()) {
                println!("leak {index} done");
            }
        }
        println!("start {}", of_start.kept());
        println!("other {}", other.kept());
        return;
    }
    assert_child(NAME, &["leak 0 done", "leak 1 done", "leak 2 done", "start 2", "other 1"]);
}

/// Task 12B fix round 1, finding 4, as plan 2's Task 2 left it: a load of a call runtime runs inside its call, but a
/// request at a load is refused before it makes a promise (a primitive does not work while the entry module loads, spec
/// 7.2), so no resolve or reject function of it is left in the state of the runtime. The load fails; the next call works;
/// nothing is kept. (Before Task 2 the request was made, and only the rule of the drop removed its functions.)
#[test]
fn a_load_that_fails_after_a_request_leaves_no_value() {
    const NAME: &str = "a_load_that_fails_after_a_request_leaves_no_value";
    if in_child_of(KEPT_CASE, NAME) {
        // The mark goes out at once and names the refusal of the request.
        let body = code(
            "if (__test.loads() === 2) { let seen = 'made'; try { __test.wait('at the load') } catch { seen = 'refused' } __test.mark(seen); throw new Error('second load') }\njobs.define('j', () => 'j')\n",
        );
        let timer = TestTimer::new();
        let thread = start(&body, shared(), timer.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        driver.started(1);
        if driver.request(1).1 == "mark:refused" {
            println!("request at the load refused");
        }
        if matches!(driver.ended(1), CallEnd::LoadFailed(_)) {
            println!("load failed");
        }
        driver.begin(&thread, 2, job(0));
        if driver.run(2) == done("\"j\"") {
            println!("next call done");
        }
        println!("kept {}", thread.kept());
        return;
    }
    assert_child(NAME, &["request at the load refused", "load failed", "next call done", "kept 0"]);
}

/// Task 12B fix round 1, finding 5: the invariant of the rule of the drop. A runtime with a failed job is dropped with
/// no read of the object count, so the engine must leave no Rust-held value in it: a value that is left (here by the
/// test-only `__test.leak()`) aborts the process at the drop. This test pins that edge: the child ends by `SIGABRT`.
#[test]
fn a_value_left_beside_a_failed_job_aborts_the_process() {
    const NAME: &str = "a_value_left_beside_a_failed_job_aborts_the_process";
    if in_child_of(KEPT_CASE, NAME) {
        let body = code("jobs.define('p', () => { queueMicrotask(() => { throw new Error('m') }); __test.leak(); return 1 })\n");
        let timer = TestTimer::new();
        let thread = start(&body, shared(), timer.clone());
        let mut driver = Driver::new(timer);
        driver.begin(&thread, 1, job(0));
        let end = driver.run(1);
        println!("survived {end:?}");
        return;
    }
    let child = run_child(KEPT_CASE, module_path!(), NAME);
    let report = format!("status {:?}\n{}\n{}", child.status, child.stdout, child.stderr);
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&child.status), Some(6), "{report}");
    assert!(child.stderr.contains("list_empty(&rt->gc_obj_list)"), "{report}");
    assert!(!child.stdout.contains("survived"), "{report}");
}
