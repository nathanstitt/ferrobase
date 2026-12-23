//! The test timer of the engine tests: `advance` moves the wall clock and the CPU clock of the runtime threads,
//! `advance_wall` only the wall clock, and `advance_cpu_of` only the CPU clock of the named threads.
use std::{sync::Arc, time::Duration};

use ferrobase_data::HookTimer;

use crate::support::{RUNTIME_THREAD, TestTimer};

/// The CPU clock of `timer` on a new thread with the name `name`.
fn cpu_on(timer: &Arc<TestTimer>, name: &str) -> Option<Duration> {
    let timer = timer.clone();
    ferrobase_log::thread(name).spawn(move || timer.thread_cpu()).unwrap().join().unwrap()
}

#[test]
fn the_test_timer_moves_the_cpu_clock_of_the_named_threads_only() {
    let timer = TestTimer::new();
    let start = timer.now();
    let ms = Duration::from_millis;
    timer.advance_wall(ms(7));
    assert_eq!(timer.now() - start, ms(7));
    assert_eq!(cpu_on(&timer, RUNTIME_THREAD), Some(Duration::ZERO), "a wall move is no CPU time");
    timer.advance(ms(5));
    assert_eq!(timer.now() - start, ms(12));
    assert_eq!(cpu_on(&timer, RUNTIME_THREAD), Some(ms(5)), "`advance` moves the runtime thread");
    assert_eq!(cpu_on(&timer, "serving"), Some(Duration::ZERO), "`advance` does not move a serving thread");
    timer.advance_cpu_of("serving", ms(3));
    assert_eq!(timer.now() - start, ms(12), "a CPU move is no wall time");
    assert_eq!(cpu_on(&timer, "serving-2"), Some(ms(3)), "the prefix names the threads");
    assert_eq!(cpu_on(&timer, RUNTIME_THREAD), Some(ms(5)));
    assert_eq!(timer.thread_cpu(), Some(Duration::ZERO), "the test thread has a name of its own");
}
