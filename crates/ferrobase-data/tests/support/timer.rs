//! A hook timer that only a test moves: no real time passes, so a result does not depend on the speed of the machine.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use ferrobase_data::HookTimer;

/// The time is the time of its creation plus what the test added with `advance`.
pub struct TestTimer {
    base: Instant,
    offset: Mutex<Duration>,
}

impl Default for TestTimer {
    fn default() -> Self {
        TestTimer { base: Instant::now(), offset: Mutex::new(Duration::ZERO) }
    }
}

impl TestTimer {
    /// Moves the time forward by `by`.
    pub fn advance(&self, by: Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

impl HookTimer for TestTimer {
    fn now(&self) -> Instant {
        self.base + *self.offset.lock().unwrap()
    }
}
