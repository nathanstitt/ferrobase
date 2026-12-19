//! The lock table of the package (spec 13.4). This stage holds only its limits: a later task adds the locks and their
//! checks.

use std::time::Duration;

/// The locks of one package instance (spec 7.4: a field of the state, not a process-wide value).
#[derive(Debug)]
pub struct LockTable {
    max: usize,
    max_duration: Duration,
}

impl LockTable {
    /// An empty table that holds at most `max` locks, each for at most `max_duration`.
    #[must_use]
    pub fn new(max: usize, max_duration: Duration) -> LockTable {
        LockTable { max, max_duration }
    }

    /// The most locks at one time (`pkg.dav.maxLocks`).
    #[must_use]
    pub fn max(&self) -> usize {
        self.max
    }

    /// The longest lock timeout (`pkg.dav.lockMaxDuration`).
    #[must_use]
    pub fn max_duration(&self) -> Duration {
        self.max_duration
    }
}
