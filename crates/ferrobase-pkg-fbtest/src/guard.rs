//! The write guard of `fbtest` (plan dav-4, Task 3c): it refuses a user's create or update whose `title` or `name` is
//! [`GUARD_TITLE`], so that a test of the binary sees the guard of a Rust package run with the JS guards. It covers each
//! collection; the core calls it only for the collections of a package that `fbtest` may address (its own and the ones
//! that a `fbtest.labels` value names), never for a core collection such as `users` (which has a `name`).
use ferrobase_data::{Operation, Value};
use ferrobase_packages::package_data::PackageData;
use ferrobase_packages::package_guard::{GuardInput, GuardRefusal, RustGuard};

/// The title (or name) that the guard of `fbtest` refuses.
pub const GUARD_TITLE: &str = "fbtest-no";

/// The reason of the refusal of the guard of `fbtest`.
pub const GUARD_REASON: &str = "fbtest_no";

/// The guard of `fbtest`.
pub(crate) struct TitleGuard;

impl RustGuard for TitleGuard {
    fn covers(&self, _collection: &str, operation: Operation) -> bool {
        operation != Operation::Delete
    }

    fn check(&self, _data: &PackageData, input: &GuardInput<'_>) -> Result<(), GuardRefusal> {
        let refused = Value::Text(GUARD_TITLE.to_string());
        for field in ["title", "name"] {
            if input.values.and_then(|values| values.get(field)) == Some(&refused) {
                return Err(GuardRefusal::Rejected {
                    reason: GUARD_REASON.to_string(),
                    message: "The guard of fbtest refuses this value".to_string(),
                    field: Some(field.to_string()),
                });
            }
        }
        Ok(())
    }
}
