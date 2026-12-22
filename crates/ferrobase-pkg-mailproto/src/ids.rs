//! The ids of the rows that the package makes. A run of the seed takes its ids from the seed source, so that each run makes
//! the same ids (ruling 34 of the core seed, as the core writers do with `SeedSource::writer_id`); each other caller takes a
//! ULID of the package clock (the database clock, ruling 13) and random bytes.

use std::sync::Arc;

use ferrobase_data::{Clock, new_ulid};
use ferrobase_packages::package_data::DataError;
use ferrobase_packages::rust_package::SeedContext;

/// A source of new row ids.
pub trait RowIds {
    /// A new row id (a ULID).
    ///
    /// # Errors
    /// `Storage` when the system gives no random bytes.
    fn new_id(&self) -> Result<String, DataError>;
}

/// The ids of each caller but the seed: the time of the package clock and 10 random bytes.
#[derive(Clone)]
pub struct ClockIds {
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ClockIds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClockIds").finish_non_exhaustive()
    }
}

impl ClockIds {
    /// The ids of `clock` (`PackageContext::clock()`).
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> ClockIds {
        ClockIds { clock }
    }
}

impl RowIds for ClockIds {
    fn new_id(&self) -> Result<String, DataError> {
        let mut random = [0_u8; 10];
        getrandom::fill(&mut random).map_err(|_| DataError::Storage("the system gave no random bytes for a row id".to_string()))?;
        Ok(new_ulid(u64::try_from(self.clock.now_ms()).unwrap_or(0), random))
    }
}

/// The ids of a seed run: from the seed source of the package, the same at each run.
impl RowIds for SeedContext {
    fn new_id(&self) -> Result<String, DataError> {
        Ok(SeedContext::new_id(self))
    }
}
