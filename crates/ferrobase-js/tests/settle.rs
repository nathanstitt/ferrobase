//! A write slot takes a new session only when its runtime is settled (G92; docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 7.4 and 7.5): the engine has no call and holds a loaded write runtime. A write runtime that is made again
//! takes no write until its new load ends. The wait is in the queue, before the writer and outside each hook limit.
//!
//! Test rules: no sleep and no bound of time except `HANG_GUARD`. A new load waits at a gate of its write thread
//! (`__test.block` in the entry module, behind a flag of that thread), and the hook limits come from a held timer. On a
//! held timer the wall end of a lease comes at the mark `lease-wall-end` of the hook (a seam of the feature
//! `test-support`). One test waits for the real wait of a take for a load; see its comment.
use crate::support;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ferrobase_data::{HookDeadline, HookError, HookReply, HookSession, HookTimer, TimeoutKind};
use ferrobase_js::{Lease, Pool, PoolSettings};
use support::{
    CallUntil, MemoryTx, TestTimer, before_at, far, note, on_thread, pool_settings, pool_timed, seen, wait_for, wait_for_write_reloads,
    within_guard,
};

/// The bundle of the tests. With the flag `settle-slow` of a write thread, its loads wait at the gate `load`; with
/// `settle-fail`, they fail.
const BODY: &str = "if (__test.flag('settle-slow')) __test.block('load')
if (__test.flag('settle-fail')) throw new Error('the new load fails')
hooks.before('notes/notes', 'create', () => { __test.mark('spin'); for (;;) {} })
hooks.before('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', () => { __test.mark('lease-wall-end'); __test.block('hook'); for (;;) {} })
";

/// The `before` hook that spins until its limit ends it.
const SPIN: usize = 0;
/// The `before` hook that ends at once.
const QUICK: usize = 1;
/// The `before` hook that ends the wait of its lease (the mark `lease-wall-end`), waits at the gate `hook`, then spins.
const HELD: usize = 2;

/// The wall end of the spinning hook, on the held timer.
const WALL: Duration = Duration::from_millis(100);

fn lease(pool: &Arc<Pool>) -> Lease {
    pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"))
}

/// Runs the spinning hook on `lease` and moves the held timer past its wall end: the engine ends the call, and makes
/// its runtime again. Gives the lease back.
fn time_out(pool: &Arc<Pool>, timer: &TestTimer, lease: Lease) -> Lease {
    let running = support::call_on_thread(lease, before_at(SPIN, note("n", "x")), MemoryTx::default(), timer.now() + WALL);
    seen(pool, "mark:spin");
    timer.advance(2 * WALL);
    let (reply, lease, _) = within_guard(&running, "the end of the spinning hook");
    assert!(matches!(reply, Err(HookError::Timeout(_))), "the spinning hook did not time out: {reply:?}");
    lease
}

/// Asserts that the quick hook ended with its result: the record that it got.
#[track_caller]
fn ended_with_its_result(reply: &Result<HookReply, HookError>) {
    assert!(matches!(reply, Ok(HookReply::Record(_))), "the quick hook did not end with its result: {reply:?}");
}

/// Takes a lease on a new thread: the receiver gets it when the queue grants it.
fn take_on_thread(pool: &Arc<Pool>) -> std::sync::mpsc::Receiver<Option<Lease>> {
    let taker = pool.clone();
    on_thread(move || taker.lease().ok())
}

/// Blocks until one client session waits in the queue and one free slot settles.
fn waits_for_the_settling_slot(pool: &Arc<Pool>) {
    let watched = pool.clone();
    wait_for(pool, move |counts| counts.waiting_sessions == 1 && watched.settling_write_for_tests() == 1);
}

#[test]
fn a_slot_whose_runtime_loads_again_takes_no_new_session() {
    let (pool, timer) = pool_timed(BODY, pool_settings(2));
    pool.set_write_flag_for_tests(0, "settle-slow", true);
    let load = pool.write_gate_for_tests(0, "load");
    let first = lease(&pool);
    assert_eq!(first.slot_for_tests(), 0, "the first session takes the lowest slot");
    let first = time_out(&pool, &timer, first);
    wait_for_write_reloads(&pool, 0, 1);
    drop(first);
    // The new load of slot 0 waits at its gate: the next session takes slot 1, and its hook does not wait for that load.
    let mut next = lease(&pool);
    assert_eq!(next.slot_for_tests(), 1, "the session took the slot whose runtime still loads");
    let reply = next.call_until(before_at(QUICK, note("n", "x")), &mut MemoryTx::default(), far());
    ended_with_its_result(&reply);
    drop(next);
    assert!(load.send(()).is_ok(), "the new load of slot 0 did not wait at its gate");
}

#[test]
fn a_session_waits_in_the_queue_for_the_new_load() {
    let (pool, timer) = pool_timed(BODY, pool_settings(1));
    pool.set_write_flag_for_tests(0, "settle-slow", true);
    let load = pool.write_gate_for_tests(0, "load");
    let first = time_out(&pool, &timer, lease(&pool));
    wait_for_write_reloads(&pool, 0, 1);
    drop(first);
    let next = take_on_thread(&pool);
    waits_for_the_settling_slot(&pool);
    assert!(next.try_recv().is_err(), "the session got the slot while its runtime loads");
    assert!(load.send(()).is_ok(), "the new load did not wait at its gate");
    let Some(mut next) = within_guard(&next, "the grant after the new load") else { panic!("the session got no slot") };
    assert_eq!(next.slot_for_tests(), 0);
    // The hook gets its full limits: the load ended before the session got the slot.
    let deadline = HookDeadline { cpu: Some(WALL), wall: timer.now() + WALL };
    let outcome = next.call(before_at(QUICK, note("n", "x")), &mut MemoryTx::default(), deadline);
    ended_with_its_result(&outcome.reply);
}

/// A free slot that settles is room that comes soon: a client waits for it also with a queue limit of 0, as it would
/// have taken the slot at once before the slot had to settle.
#[test]
fn a_settling_slot_is_room_beyond_the_queue_limit() {
    let (pool, timer) = pool_timed(BODY, PoolSettings { queue_limit: 0, ..pool_settings(1) });
    pool.set_write_flag_for_tests(0, "settle-slow", true);
    let load = pool.write_gate_for_tests(0, "load");
    let first = time_out(&pool, &timer, lease(&pool));
    wait_for_write_reloads(&pool, 0, 1);
    drop(first);
    let next = take_on_thread(&pool);
    waits_for_the_settling_slot(&pool);
    assert!(load.send(()).is_ok(), "the new load did not wait at its gate");
    let Some(next) = within_guard(&next, "the grant after the new load") else { panic!("the session got server_busy") };
    assert_eq!(next.slot_for_tests(), 0);
}

#[test]
fn a_failed_new_load_runs_again_before_the_lease_is_given() {
    let (pool, timer) = pool_timed(BODY, pool_settings(1));
    pool.set_write_flag_for_tests(0, "settle-fail", true);
    let first = time_out(&pool, &timer, lease(&pool));
    drop(first);
    // The new load at the end of the call fails: the slot settles with no runtime.
    let watched = pool.clone();
    wait_for(&pool, move |counts| counts.free_write == 1 && watched.settling_write_for_tests() == 0);
    assert_eq!(pool.write_loads_for_tests(0), 2, "the first load and the failed new load");
    pool.set_write_flag_for_tests(0, "settle-fail", false);
    let mut next = lease(&pool);
    // The take loaded the runtime before it gave the lease: no load is left for the hook call, inside the writer.
    assert_eq!(pool.write_loads_for_tests(0), 3, "the take did not load the runtime before it gave the lease");
    let reply = next.call_until(before_at(QUICK, note("n", "x")), &mut MemoryTx::default(), far());
    ended_with_its_result(&reply);
    assert_eq!(pool.write_loads_for_tests(0), 3, "the hook call loaded the runtime again");
}

/// The take of a slot whose last load failed stops its wait for the new load at the wall backstop of the load while
/// that load still runs: the slot that it gives back settles, and no other session takes it before the load ends.
///
/// The wait of the take is on the held timer: the test moves the timer to the backstop (two times the load limit).
/// The watchdog takes a thread out only a `THREAD_GRACE` later, so it does not act here.
#[test]
fn a_take_that_stops_its_wait_for_a_new_load_leaves_the_slot_settling() {
    let load_limit = Duration::from_millis(100);
    let runtime = ferrobase_js::RuntimeSettings { load_limit, ..ferrobase_js::RuntimeSettings::default() };
    let (pool, timer) = pool_timed(BODY, PoolSettings { runtime, ..pool_settings(1) });
    pool.set_write_flag_for_tests(0, "settle-fail", true);
    let first = time_out(&pool, &timer, lease(&pool));
    drop(first);
    let watched = pool.clone();
    wait_for(&pool, move |counts| counts.free_write == 1 && watched.settling_write_for_tests() == 0);
    pool.set_write_flag_for_tests(0, "settle-fail", false);
    pool.set_write_flag_for_tests(0, "settle-slow", true);
    let load = pool.write_gate_for_tests(0, "load");
    let take = take_on_thread(&pool);
    // The load of the take waits at its gate (the take read the end of its wait before the load started). A move of the
    // timer before the gate would let the load end itself at its backstop.
    pool.wait_for_write_gate_taken_for_tests(0, "load");
    timer.advance_wall(2 * load_limit);
    pool.wake_limits_for_tests();
    assert!(within_guard(&take, "the end of the wait of the take").is_none(), "the take got the slot while its load runs");
    assert_eq!(pool.settling_write_for_tests(), 1, "the slot whose new load still runs reads as settled");
    assert!(!pool.wait_idle(Duration::ZERO, &AtomicBool::new(false)), "the pool reads as idle while a new load runs");
    pool.set_write_flag_for_tests(0, "settle-slow", false);
    let next = take_on_thread(&pool);
    waits_for_the_settling_slot(&pool);
    assert!(next.try_recv().is_err(), "the session got the slot while its runtime loads");
    // The load is past its backstop when its gate opens, so it fails: the next take loads the runtime again.
    assert!(load.send(()).is_ok(), "the new load did not wait at its gate");
    let Some(mut next) = within_guard(&next, "the grant after the new load") else { panic!("the session got no slot") };
    assert_eq!(pool.write_loads_for_tests(0), 4, "not one load for each take: the first, the failed new load and two takes");
    let reply = next.call_until(before_at(QUICK, note("n", "x")), &mut MemoryTx::default(), far());
    ended_with_its_result(&reply);
}

#[test]
fn a_lease_cut_at_its_wall_end_frees_a_slot_that_waits_for_the_engine() {
    let (pool, _timer) = pool_timed(BODY, pool_settings(1));
    let hook = pool.write_gate_for_tests(0, "hook");
    let first = lease(&pool);
    // The mark `lease-wall-end` ends the wait of the lease as its wall end does, and the lease cuts the call. The hook
    // waits at its gate after the mark, so the engine has not ended the call then.
    let running = support::call_on_thread(first, before_at(HELD, note("n", "x")), MemoryTx::default(), far());
    let (reply, first, _) = within_guard(&running, "the end of the lease at its wall end");
    assert_eq!(reply, Err(HookError::Timeout(TimeoutKind::Wall)));
    drop(first);
    let next = take_on_thread(&pool);
    waits_for_the_settling_slot(&pool);
    assert!(next.try_recv().is_err(), "the session got the slot while the engine still runs the cut call");
    assert!(hook.send(()).is_ok(), "the hook did not wait at its gate");
    let Some(mut next) = within_guard(&next, "the grant after the end of the cut call") else { panic!("the session got no slot") };
    assert_eq!(next.slot_for_tests(), 0);
    assert_eq!(pool.write_loads_for_tests(0), 2, "the engine did not load the runtime again before the grant");
    let reply = next.call_until(before_at(QUICK, note("n", "x")), &mut MemoryTx::default(), far());
    ended_with_its_result(&reply);
}
