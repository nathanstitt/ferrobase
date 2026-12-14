//! A deadline on the clock of the database.
use std::future::Future;
use std::time::Duration;

use ferrobase_data::Clock;

/// The deadline of one device request (ruling 12): the APNs request, or the FCM grant and send together.
pub const DEVICE_LIMIT: Duration = Duration::from_secs(10);

/// The milliseconds of `duration`, at most `i64::MAX`.
#[must_use]
pub fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// `future`, or `None` when `limit` passes first on `clock`.
pub async fn before<T>(clock: &dyn Clock, limit: Duration, future: impl Future<Output = T>) -> Option<T> {
    let end = clock.now_ms().saturating_add(millis(limit));
    tokio::select! {
        biased;
        value = future => Some(value),
        () = clock.sleep_until(end) => None,
    }
}
