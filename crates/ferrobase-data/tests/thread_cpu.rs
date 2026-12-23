//! The CPU clock of `HookTimer`: the real clock of `SystemTimer` counts only the time that the calling thread runs, and
//! the test timer moves the CPU clock of the named threads only.
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, mpsc},
    time::Duration,
};

use ferrobase_data::{HookTimer, SystemTimer};

use crate::timer::TestTimer;

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a limit of the code.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The rounds of the hash that the working thread does: enough CPU time to tell it from the few syscalls of a wait.
const ROUNDS: u64 = 2_000_000;

/// The CPU time that the calling thread uses for `ROUNDS` rounds of a hash, on the clock of `SystemTimer`.
fn work() -> (Option<Duration>, Option<Duration>) {
    let before = SystemTimer.thread_cpu();
    let mut value = 0_u64;
    for round in 0..ROUNDS {
        let mut hasher = DefaultHasher::new();
        (value, round).hash(&mut hasher);
        value = std::hint::black_box(hasher.finish());
    }
    (before, SystemTimer.thread_cpu())
}

#[test]
fn the_cpu_clock_of_a_blocked_thread_does_not_move_while_another_thread_works() {
    let (read, was_read) = mpsc::channel();
    let (wake, woken) = mpsc::channel::<()>();
    let blocked = ferrobase_spawn::spawn_thread(move || {
        let before = SystemTimer.thread_cpu();
        read.send(()).unwrap();
        woken.recv_timeout(HANG_GUARD).expect("the test wakes the thread");
        (before, SystemTimer.thread_cpu())
    });
    was_read.recv_timeout(HANG_GUARD).expect("the blocked thread reads its clock");
    let (worker_before, worker_after) = work();
    wake.send(()).unwrap();
    let (blocked_before, blocked_after) = blocked.join().unwrap();
    for read in [worker_before, worker_after, blocked_before, blocked_after] {
        assert!(read.is_some(), "the CPU clock of the thread reads");
    }
    let worker = worker_after.unwrap_or_default().saturating_sub(worker_before.unwrap_or_default());
    let blocked = blocked_after.unwrap_or_default().saturating_sub(blocked_before.unwrap_or_default());
    assert!(worker > Duration::ZERO, "the work used CPU time");
    assert!(blocked < worker / 10, "blocked {blocked:?}, worker {worker:?}");
}

/// The CPU clock of `timer` on a new thread with the name `name`.
fn cpu_on(timer: &Arc<TestTimer>, name: &str) -> Option<Duration> {
    let timer = timer.clone();
    ferrobase_spawn::thread(name).spawn(move || timer.thread_cpu()).unwrap().join().unwrap()
}

#[test]
fn the_test_timer_moves_the_cpu_clock_of_the_named_threads_only() {
    let timer = Arc::new(TestTimer::default());
    let start = timer.now();
    let ms = Duration::from_millis;
    timer.advance_wall(ms(7));
    assert_eq!(timer.now() - start, ms(7));
    assert_eq!(cpu_on(&timer, "ferrobase-js"), Some(Duration::ZERO), "a wall move is no CPU time");
    timer.advance(ms(5));
    assert_eq!(timer.now() - start, ms(12));
    assert_eq!(cpu_on(&timer, "ferrobase-js"), Some(ms(5)), "`advance` moves the runtime thread");
    assert_eq!(cpu_on(&timer, "ferrobase-writer"), Some(Duration::ZERO), "`advance` does not move a serving thread");
    timer.advance_cpu_of("ferrobase-writer", ms(3));
    assert_eq!(timer.now() - start, ms(12), "a CPU move is no wall time");
    assert_eq!(cpu_on(&timer, "ferrobase-writer"), Some(ms(3)));
    assert_eq!(cpu_on(&timer, "ferrobase-js"), Some(ms(5)));
    assert_eq!(timer.thread_cpu(), Some(Duration::ZERO), "the test thread has a name of its own");
}
