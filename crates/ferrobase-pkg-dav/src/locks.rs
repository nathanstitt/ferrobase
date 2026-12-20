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

    /// The lock check of a write (spec 13.4): a write to each of `resources` (the `<entry>:<row id>` keys of the rows
    /// that it changes, removes or makes a member in) with the request `headers` (its `If` header). This is the one call
    /// site of the check for COPY and MOVE; Task 10 fills it (423 `DAV:lock-token-submitted`). This stage holds no lock,
    /// so each write passes.
    ///
    /// # Errors
    /// None in this stage.
    pub fn check_write(&self, headers: &axum::http::HeaderMap, resources: &[String]) -> Result<(), crate::DavError> {
        let _ = (headers, resources);
        Ok(())
    }
}
