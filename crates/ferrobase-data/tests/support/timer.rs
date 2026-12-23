//! A hook timer that only a test moves: no real time passes, so a result does not depend on the speed of the machine.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use ferrobase_data::HookTimer;

/// The name of each runtime thread (`ferrobase_log::thread` in `ferrobase-js`): `advance` moves its CPU clock.
const RUNTIME_THREAD: &str = "ferrobase-js";

/// The name of the writer thread (`ferrobase_spawn::thread` in `database.rs`): a hook of a scripted session runs on it.
const WRITER_THREAD: &str = "ferrobase-writer";

/// The time is the time of its creation plus what the test added with `advance` or `advance_wall`. The CPU clock of a
/// thread is zero plus what the test added for the name of the thread with `advance` or `advance_cpu_of`.
pub struct TestTimer {
    base: Instant,
    clocks: Mutex<Clocks>,
}

#[derive(Default)]
struct Clocks {
    wall: Duration,
    /// Each move of a CPU clock: the prefix of the names of the threads that it moves, and the time.
    cpu: Vec<(String, Duration)>,
}

impl Default for TestTimer {
    fn default() -> Self {
        TestTimer { base: Instant::now(), clocks: Mutex::default() }
    }
}

impl TestTimer {
    /// Moves the wall clock and the CPU clock of the runtime threads (named `ferrobase-js`) forward by `by`: the time
    /// of a hook that runs on the CPU. The CPU clock of a serving thread does not move, so a move counts once.
    pub fn advance(&self, by: Duration) {
        let mut clocks = self.clocks.lock().unwrap();
        clocks.wall += by;
        clocks.cpu.push((RUNTIME_THREAD.to_owned(), by));
    }

    /// Moves the wall clock and the CPU clock of the writer thread forward by `by`: the time of a hook of a scripted
    /// session (`Scripted::timed`), which runs on the writer thread, on the CPU.
    pub fn advance_writer(&self, by: Duration) {
        self.advance_wall(by);
        self.advance_cpu_of(WRITER_THREAD, by);
    }

    /// Moves only the wall clock forward by `by`: the time of a hook that waits off the CPU.
    pub fn advance_wall(&self, by: Duration) {
        self.clocks.lock().unwrap().wall += by;
    }

    /// Moves only the CPU clock of the threads whose name starts with `prefix` forward by `by`. Only for serving
    /// threads: the engine assumes that the CPU clock of a runtime thread does not pass its wall clock.
    pub fn advance_cpu_of(&self, prefix: &str, by: Duration) {
        self.clocks.lock().unwrap().cpu.push((prefix.to_owned(), by));
    }
}

impl HookTimer for TestTimer {
    fn now(&self) -> Instant {
        self.base + self.clocks.lock().unwrap().wall
    }

    fn thread_cpu(&self) -> Option<Duration> {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or_default();
        let clocks = self.clocks.lock().unwrap();
        Some(clocks.cpu.iter().filter(|(prefix, _)| name.starts_with(prefix.as_str())).map(|(_, by)| *by).sum())
    }
}
